use super::*;
use tokio::{
    task::JoinHandle,
    time::{Instant, timeout},
};

struct Fixture {
    address: SocketAddr,
    fault: watch::Sender<Fault>,
    shutdown: watch::Sender<bool>,
    proxy: JoinHandle<io::Result<()>>,
    echo: JoinHandle<()>,
}

impl Fixture {
    async fn new() -> Self {
        let echo_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream = echo_listener.local_addr().unwrap();
        let echo = tokio::spawn(async move {
            let mut clients = JoinSet::new();
            loop {
                tokio::select! {
                    result = echo_listener.accept() => {
                        let Ok((mut socket, _)) = result else { return; };
                        clients.spawn(async move {
                            let (mut read, mut write) = socket.split();
                            let _ = tokio::io::copy(&mut read, &mut write).await;
                        });
                    }
                    Some(_) = clients.join_next(), if !clients.is_empty() => {}
                }
            }
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (fault, faults) = watch::channel(Fault::default());
        let (shutdown, stopped) = watch::channel(false);
        let proxy = tokio::spawn(serve(listener, upstream, faults, stopped, 16));
        Self {
            address,
            fault,
            shutdown,
            proxy,
            echo,
        }
    }

    async fn client(&self) -> TcpStream {
        TcpStream::connect(self.address).await.unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.shutdown.send_replace(true);
        self.proxy.abort();
        self.echo.abort();
    }
}

async fn roundtrip(client: &mut TcpStream, payload: &[u8]) {
    client.write_all(payload).await.unwrap();
    let mut response = vec![0; payload.len()];
    timeout(Duration::from_secs(3), client.read_exact(&mut response))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(response, payload);
}

/// Answers each eight-byte request in two writes, like a peer that sends headers and
/// body separately.
async fn two_write_server(listener: TcpListener) {
    let (mut socket, _) = listener.accept().await.unwrap();
    socket.set_nodelay(true).unwrap();
    let mut request = [0; 8];
    while socket.read_exact(&mut request).await.is_ok() {
        socket.write_all(b"head").await.unwrap();
        tokio::time::sleep(Duration::from_millis(1)).await;
        socket.write_all(b"body").await.unwrap();
    }
}

#[tokio::test]
async fn small_writes_do_not_wait_for_a_delayed_ack() {
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let server = tokio::spawn(two_write_server(upstream));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (_fault, faults) = watch::channel(Fault::default());
    let (_shutdown, stopped) = watch::channel(false);
    let proxy = tokio::spawn(serve(listener, upstream_address, faults, stopped, 16));
    let mut client = TcpStream::connect(address).await.unwrap();
    client.set_nodelay(true).unwrap();
    let mut rounds = Vec::new();
    for _ in 0..41 {
        let started = Instant::now();
        client.write_all(b"head").await.unwrap();
        tokio::time::sleep(Duration::from_millis(1)).await;
        client.write_all(b"body").await.unwrap();
        let mut reply = [0; 8];
        timeout(Duration::from_secs(3), client.read_exact(&mut reply))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&reply, b"headbody");
        rounds.push(started.elapsed());
    }
    proxy.abort();
    server.abort();
    rounds.sort();
    // Nagle's algorithm holds the second write about 40 ms for the peer's delayed ACK,
    // in each direction. The median keeps a busy host's scheduling out of the bound.
    let median = rounds[rounds.len() / 2];
    assert!(median < Duration::from_millis(20), "median {median:?}");
}

#[test]
fn config_rejects_invalid_and_unknown_fields() {
    assert!(
        Fault {
            latency_ms: 3_600_001,
            ..Fault::default()
        }
        .validate()
        .is_err()
    );
    assert!(
        Fault {
            bytes_per_second: Some(0),
            ..Fault::default()
        }
        .validate()
        .is_err()
    );
    assert!(serde_json::from_str::<Fault>(r#"{"bandwidth":5}"#).is_err());
    assert_eq!(
        Fault {
            latency_ms: 10,
            bytes_per_second: Some(1024),
            ..Fault::default()
        }
        .delay(1024, &mut crate::Rng::new(0)),
        Duration::from_millis(1010)
    );
}

#[tokio::test]
async fn relays_both_directions_and_preserves_half_close() {
    let fixture = Fixture::new().await;
    let mut client = fixture.client().await;
    // Several chunks exercise cancellation-safe partial transfer and ordering.
    let payload = vec![b'x'; 4097];
    client.write_all(&payload).await.unwrap();
    client.shutdown().await.unwrap();
    let mut output = Vec::new();
    timeout(Duration::from_secs(3), client.read_to_end(&mut output))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(output, payload);
}

#[tokio::test]
async fn cut_stalls_active_connection_then_resumes_without_data_loss() {
    let fixture = Fixture::new().await;
    let mut client = fixture.client().await;
    roundtrip(&mut client, b"established").await;
    fixture.fault.send_replace(Fault {
        mode: Mode::Cut,
        ..Fault::default()
    });
    // Let the watch notification interrupt the proxy's outstanding read.
    tokio::time::sleep(Duration::from_millis(20)).await;
    client.write_all(b"during-cut").await.unwrap();
    let mut output = [0; 10];
    assert!(
        timeout(Duration::from_millis(80), client.read_exact(&mut output))
            .await
            .is_err()
    );
    fixture.fault.send_replace(Fault::default());
    timeout(Duration::from_secs(3), client.read_exact(&mut output))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&output, b"during-cut");
    roundtrip(&mut client, b"after-cut").await;
}

#[tokio::test]
async fn cut_stalls_new_connection_until_restored() {
    let fixture = Fixture::new().await;
    fixture.fault.send_replace(Fault {
        mode: Mode::Cut,
        ..Fault::default()
    });
    let mut client = fixture.client().await;
    client.write_all(b"new").await.unwrap();
    let mut response = [0; 3];
    assert!(
        timeout(Duration::from_millis(80), client.read_exact(&mut response))
            .await
            .is_err()
    );
    fixture.fault.send_replace(Fault::default());
    timeout(Duration::from_secs(3), client.read_exact(&mut response))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&response, b"new");
}

#[tokio::test]
async fn drop_closes_existing_and_new_connections() {
    let fixture = Fixture::new().await;
    let mut client = fixture.client().await;
    roundtrip(&mut client, b"open").await;
    fixture.fault.send_replace(Fault {
        mode: Mode::Drop,
        ..Fault::default()
    });
    let mut byte = [0];
    assert_eq!(
        timeout(Duration::from_secs(3), client.read(&mut byte))
            .await
            .unwrap()
            .unwrap(),
        0
    );
    let mut newcomer = fixture.client().await;
    assert_eq!(
        timeout(Duration::from_secs(3), newcomer.read(&mut byte))
            .await
            .unwrap()
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn reset_aborts_existing_and_new_connections() {
    let fixture = Fixture::new().await;
    let mut client = fixture.client().await;
    roundtrip(&mut client, b"open").await;
    fixture.fault.send_replace(Fault {
        mode: Mode::Reset,
        ..Fault::default()
    });
    let mut byte = [0];
    let error = timeout(Duration::from_secs(3), client.read(&mut byte))
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::ConnectionReset);
    let mut newcomer = fixture.client().await;
    let error = timeout(Duration::from_secs(3), newcomer.read(&mut byte))
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::ConnectionReset);
}

#[tokio::test]
async fn latency_and_bandwidth_apply_to_existing_connection() {
    let fixture = Fixture::new().await;
    let mut client = fixture.client().await;
    roundtrip(&mut client, b"baseline").await;
    fixture.fault.send_replace(Fault {
        latency_ms: 40,
        bytes_per_second: Some(1000),
        ..Fault::default()
    });
    let start = Instant::now();
    roundtrip(&mut client, &[b'b'; 100]).await;
    // Each direction owes 40 ms latency plus 100 ms of bandwidth delay.
    assert!(start.elapsed() >= Duration::from_millis(280));
}

#[tokio::test]
async fn reset_interrupts_pending_latency() {
    let fixture = Fixture::new().await;
    let mut client = fixture.client().await;
    roundtrip(&mut client, b"baseline").await;
    fixture.fault.send_replace(Fault {
        latency_ms: 60_000,
        ..Fault::default()
    });
    client.write_all(b"delayed").await.unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    fixture.fault.send_replace(Fault {
        mode: Mode::Reset,
        ..Fault::default()
    });
    let mut byte = [0];
    let error = timeout(Duration::from_secs(1), client.read(&mut byte))
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::ConnectionReset);
}

#[tokio::test]
async fn shutdown_closes_active_connections_and_releases_listener() {
    let fixture = Fixture::new().await;
    let mut client = fixture.client().await;
    roundtrip(&mut client, b"open").await;
    fixture.shutdown.send_replace(true);
    let mut byte = [0];
    assert_eq!(
        timeout(Duration::from_secs(3), client.read(&mut byte))
            .await
            .unwrap()
            .unwrap(),
        0
    );
    assert!(TcpStream::connect(fixture.address).await.is_err());
}

async fn control_request(address: SocketAddr, method: &str, body: &str) -> String {
    let mut socket = TcpStream::connect(address).await.unwrap();
    let request = format!(
        "{method} /fault HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    socket.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    timeout(Duration::from_secs(3), socket.read_to_string(&mut response))
        .await
        .unwrap()
        .unwrap();
    response
}

#[tokio::test]
async fn http_control_validates_and_replaces_configuration() {
    let fixture = Fixture::new().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = control_router(fixture.fault.clone());
    let api = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    assert!(
        control_request(address, "PUT", r#"{"mode":"cut","latency_ms":5}"#)
            .await
            .starts_with("HTTP/1.1 200")
    );
    assert_eq!(fixture.fault.borrow().mode, Mode::Cut);
    assert!(
        control_request(address, "PUT", r#"{"bytes_per_second":0}"#)
            .await
            .starts_with("HTTP/1.1 400")
    );
    assert_eq!(fixture.fault.borrow().mode, Mode::Cut);
    assert!(
        control_request(address, "GET", "")
            .await
            .contains(r#""latency_ms":5"#)
    );
    assert!(
        control_request(address, "PUT", "{}")
            .await
            .starts_with("HTTP/1.1 200")
    );
    assert_eq!(*fixture.fault.borrow(), Fault::default());
    api.abort();
    let _ = api.await;
}
