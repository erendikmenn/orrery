use std::sync::atomic::AtomicU64;

use axum::{Router, body::Bytes, extract::State, routing::any};
use tokio::{net::TcpListener, sync::watch, time::timeout};

use super::*;
use crate::{Fault, serve_with_stats};

const BODY: usize = 1000;

struct Upstream {
    address: SocketAddr,
    requests: Arc<AtomicU64>,
}

async fn upstream() -> Upstream {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let requests = Arc::new(AtomicU64::new(0));
    let router = Router::new()
        .route(
            "/{*path}",
            any(
                |State(count): State<Arc<AtomicU64>>, body: Bytes| async move {
                    count.fetch_add(1, Ordering::Relaxed);
                    // GET answers BODY bytes; PUT echoes the length it received.
                    if body.is_empty() {
                        "x".repeat(BODY)
                    } else {
                        format!("received {}", body.len())
                    }
                },
            ),
        )
        .with_state(Arc::clone(&requests));
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    Upstream { address, requests }
}

async fn proxy(fault: HttpFault, upstream: SocketAddr) -> (SocketAddr, Arc<Stats>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (sender, faults) = watch::channel(Fault {
        http: Some(fault),
        ..Fault::default()
    });
    let (shutdown, stopped) = watch::channel(false);
    let stats = Arc::new(Stats::default());
    let counted = Arc::clone(&stats);
    tokio::spawn(async move {
        let _keep = (sender, shutdown);
        serve_with_stats(listener, upstream, faults, stopped, 16, counted).await
    });
    (address, stats)
}

/// Reads one response: status, lower-cased head and body (by content-length,
/// or to EOF). `None` for the body when the connection ends early.
async fn response(client: &mut TcpStream) -> (u16, String, Option<Vec<u8>>) {
    let mut peer = Peer::new(client.try_clone_for_test());
    let raw = timeout(Duration::from_secs(5), peer.head())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let head = Head::parse(&raw).unwrap();
    let length: usize = head.header("content-length").unwrap().parse().unwrap();
    let body = timeout(Duration::from_secs(5), peer.take(length))
        .await
        .unwrap()
        .ok();
    let text = String::from_utf8(raw).unwrap().to_ascii_lowercase();
    (head.status(), text, body)
}

trait CloneForTest {
    fn try_clone_for_test(&mut self) -> TcpStream;
}

impl CloneForTest for TcpStream {
    fn try_clone_for_test(&mut self) -> TcpStream {
        let std = std::net::TcpStream::from(socket2::SockRef::from(&*self).try_clone().unwrap());
        std.set_nonblocking(true).unwrap();
        TcpStream::from_std(std).unwrap()
    }
}

#[tokio::test]
async fn slowdown_answers_puts_without_reaching_the_upstream() {
    let upstream = upstream().await;
    let fault = HttpFault {
        slowdown_put_percent: 100,
        ..HttpFault::default()
    };
    let (address, counters) = proxy(fault, upstream.address).await;
    let mut client = TcpStream::connect(address).await.unwrap();
    client
        .write_all(b"PUT /b/k HTTP/1.1\r\nhost: x\r\ncontent-length: 5\r\n\r\nhello")
        .await
        .unwrap();
    let (status, _, body) = response(&mut client).await;
    assert_eq!(status, 503);
    assert!(
        String::from_utf8(body.unwrap())
            .unwrap()
            .contains("<Code>SlowDown</Code>")
    );
    // The same connection still relays a GET.
    client
        .write_all(b"GET /b/k HTTP/1.1\r\nhost: x\r\n\r\n")
        .await
        .unwrap();
    let (status, _, body) = response(&mut client).await;
    assert_eq!(status, 200);
    assert_eq!(body.unwrap().len(), BODY);
    assert_eq!(upstream.requests.load(Ordering::Relaxed), 1);
    assert_eq!(counters.view().slowdowns, 1);
}

#[tokio::test]
async fn chunked_put_reaches_the_upstream_whole() {
    let upstream = upstream().await;
    let (address, _) = proxy(HttpFault::default(), upstream.address).await;
    let mut client = TcpStream::connect(address).await.unwrap();
    client
        .write_all(
            b"PUT /b/k HTTP/1.1\r\nhost: x\r\ntransfer-encoding: chunked\r\n\r\n3\r\nabc\r\n4\r\ndefg\r\n0\r\n\r\n",
        )
        .await
        .unwrap();
    let (status, _, body) = response(&mut client).await;
    assert_eq!(status, 200);
    assert_eq!(body.unwrap(), b"received 7");
}

#[tokio::test]
async fn truncation_cuts_a_get_body_and_closes() {
    let upstream = upstream().await;
    let fault = HttpFault {
        truncate_get_percent: 100,
        ..HttpFault::default()
    };
    let (address, counters) = proxy(fault, upstream.address).await;
    let mut client = TcpStream::connect(address).await.unwrap();
    client
        .write_all(b"GET /b/k HTTP/1.1\r\nhost: x\r\n\r\n")
        .await
        .unwrap();
    let mut received = Vec::new();
    timeout(Duration::from_secs(5), client.read_to_end(&mut received))
        .await
        .unwrap()
        .unwrap();
    let split = find(&received, b"\r\n\r\n").unwrap() + 4;
    assert_eq!(received.len() - split, BODY / 2);
    assert_eq!(counters.view().truncations, 1);
}

#[tokio::test]
async fn close_after_response_announces_and_closes() {
    let upstream = upstream().await;
    let fault = HttpFault {
        close_after_response: true,
        ..HttpFault::default()
    };
    let (address, counters) = proxy(fault, upstream.address).await;
    let mut client = TcpStream::connect(address).await.unwrap();
    client
        .write_all(b"GET /b/k HTTP/1.1\r\nhost: x\r\n\r\n")
        .await
        .unwrap();
    let mut received = Vec::new();
    timeout(Duration::from_secs(5), client.read_to_end(&mut received))
        .await
        .unwrap()
        .unwrap();
    let text = String::from_utf8(received).unwrap();
    assert!(text.starts_with("HTTP/1.1 200"));
    assert!(text.contains("connection: close\r\n"));
    assert!(text.ends_with(&"x".repeat(BODY)));
    assert_eq!(counters.view().closes, 1);
}

#[test]
fn choices_repeat_with_the_seed_and_jitter_stays_in_bounds() {
    let mut first = Rng::new(7);
    let mut second = Rng::new(7);
    for _ in 0..1000 {
        assert_eq!(first.next_u64(), second.next_u64());
        let jitter = first.jitter(100);
        second.jitter(100);
        assert!((-100..=100).contains(&jitter));
    }
    let hits = (0..10_000).filter(|_| first.chance(30)).count();
    assert!((2_700..3_300).contains(&hits), "{hits}");
    assert!(!(0..1000).any(|_| first.chance(0)));
    assert!((0..1000).all(|_| first.chance(100)));
}
