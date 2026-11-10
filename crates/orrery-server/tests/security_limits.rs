//! LIM-046/049 exercise the production server and supervisor without product edits.
#![allow(
    clippy::unwrap_used,
    clippy::panic,
    clippy::indexing_slicing,
    dead_code
)]
use axum::{Router, routing::get};
use orrery_server::{serve, supervisor};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

async fn connection_boundary(capacity: usize) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(serve::serve(
        listener,
        Router::new().route("/ok", get(|| async { "ok" })),
        async {
            let _ = stopped.await;
        },
        serve::ServeLimits {
            max_connections: capacity,
            header_read_timeout: Duration::from_secs(120),
            drain: Duration::from_millis(50),
        },
    ));
    let mut sockets = Vec::new();
    for _ in 0..capacity {
        let mut stream = TcpStream::connect(address).await.unwrap();
        stream
            .write_all(b"GET /ok HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .await
            .unwrap();
        let mut buf = [0; 512];
        let n = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert!(buf[..n].starts_with(b"HTTP/1.1 200"));
        sockets.push(stream);
    }
    let mut extra = TcpStream::connect(address).await.unwrap();
    extra
        .write_all(b"GET /ok HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .await
        .unwrap();
    let mut buf = [0; 512];
    assert!(
        tokio::time::timeout(Duration::from_millis(100), extra.read(&mut buf))
            .await
            .is_err()
    );
    drop(sockets.pop());
    let n = tokio::time::timeout(Duration::from_secs(5), extra.read(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert!(
        buf[..n].starts_with(b"HTTP/1.1 200"),
        "capacity recovers after a connection closes"
    );
    drop(sockets);
    drop(extra);
    stop.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn lim046_lowered_connection_boundary() {
    connection_boundary(4).await;
}

#[tokio::test]
#[cfg(target_os = "linux")] // macOS has only 16,384 ephemeral ports shared with other clients.
#[ignore = "needs ulimit -n 40000 and isolated port: just security limits"]
async fn lim046_default_16384_and_16385_connections() {
    connection_boundary(16384).await;
}

#[tokio::test]
#[ignore = "ten-second wall clock: just security limits"]
async fn lim046_default_header_deadline() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(serve::serve(
        listener,
        Router::new(),
        async {
            let _ = stopped.await;
        },
        serve::ServeLimits::default(),
    ));
    let mut socket = TcpStream::connect(address).await.unwrap();
    socket.write_all(b"GET / HTTP/1.1\r\nHost: ").await.unwrap();
    let start = Instant::now();
    let mut buf = Vec::new();
    tokio::time::timeout(Duration::from_secs(15), socket.read_to_end(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert!(start.elapsed() >= Duration::from_secs(10));
    stop.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[test]
fn lim046_049_documented_defaults() {
    let server = serve::ServeLimits::default();
    assert_eq!(server.max_connections, 16384);
    assert_eq!(server.header_read_timeout, Duration::from_secs(10));
    let mut worker = supervisor::SupervisorConfig::new(
        "exit 0".into(),
        "http://127.0.0.1:44484".into(),
        orrery_core::secret::SecretString::new("fake-fixture-token".into()),
        Duration::from_secs(8),
    );
    worker.base_env.clear();
    assert_eq!(worker.initial_backoff, Duration::from_secs(1));
    assert_eq!(worker.max_backoff, Duration::from_secs(60));
    assert_eq!(worker.reset_after, Duration::from_secs(60));
}

async fn restart_boundaries(initial: Duration, cap: Duration, reset: Duration) {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("worker.py");
    let times = dir.path().join("starts");
    std::fs::write(&script, format!("import pathlib,time\np=pathlib.Path({:?})\na=p.read_text().splitlines() if p.exists() else []\np.write_text('\\n'.join(a+[str(time.monotonic())])+'\\n')\nif len(a)==7: time.sleep({})\n", times.to_str().unwrap(), reset.as_secs_f64() + 0.01)).unwrap();
    let mut config = supervisor::SupervisorConfig::new(
        format!("python3 '{}'", script.display()),
        "http://127.0.0.1:44484".into(),
        orrery_core::secret::SecretString::new("fake-fixture-token".into()),
        Duration::from_millis(200),
    );
    config.base_env = vec![("PATH".into(), std::env::var_os("PATH").unwrap_or_default())];
    config.initial_backoff = initial;
    config.max_backoff = cap;
    config.reset_after = reset;
    let worker = supervisor::Supervisor::start(config);
    let deadline = Instant::now() + cap * 8 + reset + Duration::from_secs(15);
    let observed = loop {
        let text = std::fs::read_to_string(&times).unwrap_or_default();
        let values: Vec<f64> = text.lines().map(|line| line.parse().unwrap()).collect();
        if values.len() >= 9 {
            break values;
        }
        if Instant::now() > deadline {
            worker.stop().await;
            panic!("supervisor did not restart nine times");
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    worker.stop().await;
    let mut expected = initial;
    for (i, pair) in observed.windows(2).take(8).enumerate() {
        let lower = if i == 7 { reset + initial } else { expected };
        let elapsed = pair[1] - pair[0];
        assert!(
            elapsed >= lower.as_secs_f64(),
            "restart {i}: {elapsed} < {lower:?}"
        );
        assert!(
            elapsed < lower.as_secs_f64() + 2.0,
            "restart {i}: {elapsed} > {lower:?} plus scheduler tolerance"
        );
        expected = (expected * 2).min(cap);
    }
}

#[tokio::test]
async fn lim049_lowered_restart_doubling_cap_and_reset() {
    restart_boundaries(
        Duration::from_millis(100),
        Duration::from_millis(400),
        Duration::from_millis(600),
    )
    .await;
}

#[tokio::test]
#[ignore = "three-minute supervisor clock: just security limits"]
async fn lim049_default_restart_doubling_cap_and_reset() {
    restart_boundaries(
        Duration::from_secs(1),
        Duration::from_secs(60),
        Duration::from_secs(60),
    )
    .await;
}
