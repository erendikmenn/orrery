//! The HTTP server: connections served with time limits, at most a fixed
//! number at once, and a bounded graceful shutdown
//! (`docs/architecture.md` section 4).
//!
//! - A client must send a request's headers within
//!   [`ServeLimits::header_read_timeout`] of starting it, or its
//!   connection is closed: a connection that sends half a request and
//!   then nothing would otherwise stay open (and count against the file
//!   descriptor limit) forever. Bodies have their own limits in ingest
//!   (an idle timeout per chunk and a total deadline).
//! - At most [`ServeLimits::max_connections`] connections are served at
//!   once; further ones wait in the listener's backlog.
//! - On shutdown the listener closes and the requests in flight get
//!   [`ServeLimits::drain`] to finish; connections still open then are
//!   dropped (their clients retry), so a slow or stuck client cannot keep
//!   the process from flushing its buffers and exiting within the
//!   orchestrator's grace period.
//! - An answer given before the request's body was read to its end says
//!   `Connection: close`. orrery refuses a request on its headers alone, and
//!   most HTTP clients send the body in a later write; hyper cannot take
//!   another request until that body is gone, drops it only if it has
//!   arrived, and closes otherwise, after an answer that promised nothing
//!   of the kind. A pooled client would lose its next request to that.
//! - An HTTP/1 connection that stays open waits for the next request under
//!   the same header deadline, so an idle connection closes at it. The answer
//!   says so: `Keep-Alive: timeout=<seconds>`, a second below the deadline.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderName, HeaderValue, Version, header};
use axum::middleware::{self, Next};
use axum::response::Response;
use bytes::Bytes;
use hyper::body::{Body as HttpBody, Frame, SizeHint};
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use hyper_util::server::conn::auto;
use hyper_util::server::graceful::GracefulShutdown;
use hyper_util::service::TowerToHyperService;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;

/// The limits of [`serve`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ServeLimits {
    /// How long a client may take to send a request's headers.
    pub header_read_timeout: Duration,
    /// Connections served at once.
    pub max_connections: usize,
    /// How long the requests in flight get to finish on shutdown.
    pub drain: Duration,
}

impl Default for ServeLimits {
    fn default() -> Self {
        Self {
            header_read_timeout: Duration::from_secs(10),
            max_connections: 16_384,
            drain: Duration::from_secs(10),
        }
    }
}

/// `Keep-Alive`, which `http` has no constant for.
const KEEP_ALIVE: HeaderName = HeaderName::from_static("keep-alive");

/// A request body that records when it has been read to its end.
struct WatchedBody {
    inner: Body,
    ended: Arc<AtomicBool>,
}

impl HttpBody for WatchedBody {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        let frame = ready!(Pin::new(&mut self.inner).poll_frame(cx));
        if frame.is_none() || self.inner.is_end_stream() {
            self.ended.store(true, Ordering::Relaxed);
        }
        Poll::Ready(frame)
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

/// Answers `Connection: close` when the handler did not read the request's
/// body to its end. HTTP/2 needs nothing: it resets the stream, not the
/// connection, and has no such header.
async fn announce_close(request: Request, next: Next) -> Response {
    if request.version() > Version::HTTP_11 || request.body().is_end_stream() {
        return next.run(request).await;
    }
    let ended = Arc::new(AtomicBool::new(false));
    let watched = Arc::clone(&ended);
    let request = request.map(|inner| {
        Body::new(WatchedBody {
            inner,
            ended: watched,
        })
    });
    let mut response = next.run(request).await;
    if !ended.load(Ordering::Relaxed) {
        response
            .headers_mut()
            .insert(header::CONNECTION, HeaderValue::from_static("close"));
    }
    response
}

/// Whether `request` may leave its connection open on HTTP/1, by what
/// it declared: 1.1 unless it says `close`, 1.0 only if it says `keep-alive`.
fn stays_open(request: &Request) -> bool {
    let says = |token: &str| {
        request
            .headers()
            .get_all(header::CONNECTION)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(','))
            .any(|part| part.trim().eq_ignore_ascii_case(token))
    };
    match request.version() {
        Version::HTTP_11 => !says("close"),
        Version::HTTP_10 => says("keep-alive"),
        _ => false,
    }
}

/// The `Keep-Alive` value of `limit`: a second below it, so a client that
/// honours the hint never sends a request onto a connection the server is
/// closing. Zero under a second: the client is not to reuse the connection.
fn keep_alive_hint(limit: Duration) -> HeaderValue {
    let seconds = limit.as_secs().saturating_sub(1);
    HeaderValue::from_str(&format!("timeout={seconds}"))
        .unwrap_or(HeaderValue::from_static("timeout=0"))
}

/// Answers `Keep-Alive: timeout=<seconds>` on an HTTP/1 connection that
/// stays open, so the connection's idle close is announced. HTTP/2 has no
/// such header, and closing an answer says `Connection: close` instead.
async fn announce_keep_alive(hint: HeaderValue, request: Request, next: Next) -> Response {
    let open = stays_open(&request);
    let mut response = next.run(request).await;
    if open
        && !response.status().is_informational()
        && !response.headers().contains_key(header::CONNECTION)
    {
        response.headers_mut().insert(KEEP_ALIVE, hint);
    }
    response
}

/// Serves `router` on `listener` until `shutdown` resolves, then lets the
/// requests in flight finish for at most `limits.drain`.
pub async fn serve<F>(
    listener: TcpListener,
    router: Router,
    shutdown: F,
    limits: ServeLimits,
) -> std::io::Result<()>
where
    F: Future<Output = ()> + Send + 'static,
{
    let hint = keep_alive_hint(limits.header_read_timeout);
    let router = router
        .layer(middleware::from_fn(announce_close))
        .layer(middleware::from_fn(move |request, next| {
            announce_keep_alive(hint.clone(), request, next)
        }));
    let mut builder = auto::Builder::new(TokioExecutor::new());
    builder
        .http1()
        .timer(TokioTimer::new())
        .header_read_timeout(limits.header_read_timeout);
    builder.http2().timer(TokioTimer::new());
    let graceful = GracefulShutdown::new();
    let slots = Arc::new(Semaphore::new(limits.max_connections.max(1)));
    tokio::pin!(shutdown);
    loop {
        let slot = tokio::select! {
            slot = Arc::clone(&slots).acquire_owned() => match slot {
                Ok(slot) => slot,
                Err(_) => break,
            },
            () = &mut shutdown => break,
        };
        let stream = tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => stream,
                Err(err) => {
                    // Out of file descriptors, most likely: let some close.
                    tracing::warn!(error = %err, "accepting a connection failed");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            },
            () = &mut shutdown => break,
        };
        let _ = stream.set_nodelay(true);
        let service = TowerToHyperService::new(router.clone());
        let connection = builder
            .serve_connection_with_upgrades(TokioIo::new(stream), service)
            .into_owned();
        let connection = graceful.watch(connection);
        tokio::spawn(async move {
            let _slot = slot;
            if let Err(err) = connection.await {
                tracing::debug!(error = %err, "an HTTP connection ended with an error");
            }
        });
    }
    drop(listener);
    if tokio::time::timeout(limits.drain, graceful.shutdown())
        .await
        .is_err()
    {
        tracing::warn!(
            drain_ms = limits.drain.as_millis(),
            "requests still in flight at the shutdown deadline are cut off"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use axum::http::StatusCode;
    use axum::routing::{get, post};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    use super::*;

    async fn server(
        limits: ServeLimits,
    ) -> (
        std::net::SocketAddr,
        tokio::sync::oneshot::Sender<()>,
        tokio::task::JoinHandle<std::io::Result<()>>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = Router::new()
            .route("/ok", get(|| async { "ok" }))
            .route("/stuck", get(std::future::pending::<&'static str>))
            .route("/refused", post(|| async { StatusCode::UNAUTHORIZED }))
            .route(
                "/read",
                post(|body: Bytes| async move { body.len().to_string() }),
            );
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn(serve(
            listener,
            router,
            async {
                let _ = stopped.await;
            },
            limits,
        ));
        (addr, stop, task)
    }

    const QUICK: ServeLimits = ServeLimits {
        header_read_timeout: Duration::from_millis(300),
        max_connections: 16,
        drain: Duration::from_millis(300),
    };

    // Not visible on the wire: hyper strips the header from an HTTP/2 answer,
    // with a warning each time, so only the layer itself can show this.
    #[tokio::test]
    async fn an_unread_body_is_announced_on_http_1_only() {
        use tower::ServiceExt as _;

        let router = Router::new()
            .route("/refused", post(|| async { StatusCode::UNAUTHORIZED }))
            .layer(middleware::from_fn(announce_close));
        for (version, expected) in [(Version::HTTP_11, Some("close")), (Version::HTTP_2, None)] {
            let request = axum::http::Request::post("/refused")
                .version(version)
                .body(Body::from("late"))
                .unwrap();
            let answer = router.clone().oneshot(request).await.unwrap();
            let connection = answer.headers().get(header::CONNECTION);
            let connection = connection.map(|value| value.to_str().unwrap());
            assert_eq!(connection, expected, "{version:?}");
        }
    }

    // `Keep-Alive` is a connection header: hyper strips it from an HTTP/2
    // answer with a warning each time, so only the layer shows it is absent.
    #[tokio::test]
    async fn keep_alive_is_announced_on_an_http_1_connection_that_stays_open() {
        use tower::ServiceExt as _;

        let hint = HeaderValue::from_static("timeout=9");
        let router = Router::new()
            .route("/ok", get(|| async { "ok" }))
            .route("/refused", post(|| async { StatusCode::UNAUTHORIZED }))
            .layer(middleware::from_fn(announce_close))
            .layer(middleware::from_fn(move |request, next| {
                announce_keep_alive(hint.clone(), request, next)
            }));
        // version, method, path, the request's Connection, body sent, expected.
        for (version, connection, body, expected) in [
            (Version::HTTP_11, None, false, Some("timeout=9")),
            (Version::HTTP_11, Some("close"), false, None),
            (Version::HTTP_11, Some("Keep-Alive, CLOSE"), false, None),
            (Version::HTTP_2, None, false, None),
            (Version::HTTP_10, None, false, None),
            (
                Version::HTTP_10,
                Some("keep-alive"),
                false,
                Some("timeout=9"),
            ),
            // An unread body says `Connection: close` instead.
            (Version::HTTP_11, None, true, None),
        ] {
            let method = if body { "POST" } else { "GET" };
            let path = if body { "/refused" } else { "/ok" };
            let mut request = axum::http::Request::builder()
                .method(method)
                .uri(path)
                .version(version);
            if let Some(connection) = connection {
                request = request.header(header::CONNECTION, connection);
            }
            let body = if body {
                Body::from("late")
            } else {
                Body::empty()
            };
            let answer = router
                .clone()
                .oneshot(request.body(body).unwrap())
                .await
                .unwrap();
            let hint = answer.headers().get(KEEP_ALIVE);
            let hint = hint.map(|value| value.to_str().unwrap());
            assert_eq!(hint, expected, "{version:?} {connection:?}");
        }
    }

    #[test]
    fn the_keep_alive_hint_is_a_whole_second_below_the_timeout() {
        for (limit, expected) in [
            (Duration::from_secs(10), "timeout=9"),
            (Duration::from_millis(10_500), "timeout=9"),
            (Duration::from_secs(1), "timeout=0"),
            (Duration::from_millis(300), "timeout=0"),
        ] {
            assert_eq!(keep_alive_hint(limit), expected, "{limit:?}");
        }
    }

    #[tokio::test]
    async fn an_idle_http_1_connection_closes_at_the_hint_it_was_given() {
        let limit = Duration::from_secs(3);
        let (addr, stop, task) = server(ServeLimits {
            header_read_timeout: limit,
            ..QUICK
        })
        .await;
        let mut socket = tokio::net::TcpStream::connect(addr).await.unwrap();
        socket
            .write_all(b"GET /ok HTTP/1.1\r\nHost: x\r\n\r\n")
            .await
            .unwrap();
        let head = answer(&mut socket).await;
        assert!(head.starts_with("http/1.1 200"), "{head}");
        let line = head.lines().find(|line| line.starts_with("keep-alive:"));
        assert_eq!(line.map(str::trim), Some("keep-alive: timeout=2"), "{head}");
        let answered = Instant::now();
        let mut rest = Vec::new();
        tokio::time::timeout(Duration::from_secs(10), socket.read_to_end(&mut rest))
            .await
            .expect("the idle connection closes")
            .unwrap();
        // The announced time holds, and the close comes at the real limit.
        let idle = answered.elapsed();
        assert!(idle >= Duration::from_secs(2), "closed after {idle:?}");
        assert!(
            idle < limit + Duration::from_secs(1),
            "closed after {idle:?}"
        );
        let _ = stop.send(());
        task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn a_client_that_never_finishes_its_headers_is_disconnected() {
        let (addr, stop, task) = server(QUICK).await;
        let mut socket = tokio::net::TcpStream::connect(addr).await.unwrap();
        socket
            .write_all(b"GET /ok HTTP/1.1\r\nHost: x\r\n")
            .await
            .unwrap();
        let started = Instant::now();
        let mut buffer = Vec::new();
        let read =
            tokio::time::timeout(Duration::from_secs(5), socket.read_to_end(&mut buffer)).await;
        assert!(read.is_ok(), "the connection stayed open");
        assert!(started.elapsed() < Duration::from_secs(3));
        // A complete request is served.
        let mut socket = tokio::net::TcpStream::connect(addr).await.unwrap();
        socket
            .write_all(b"GET /ok HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut answer = String::new();
        socket.read_to_string(&mut answer).await.unwrap();
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
        let _ = stop.send(());
        task.await.unwrap().unwrap();
    }

    /// Reads one answer of at most a few bytes of body: its head, in lower case.
    async fn answer(socket: &mut tokio::net::TcpStream) -> String {
        let mut buffer = vec![0; 4096];
        let read = socket.read(&mut buffer);
        let read = tokio::time::timeout(Duration::from_secs(5), read).await;
        let length = read.expect("an answer").unwrap();
        String::from_utf8_lossy(&buffer[..length]).to_lowercase()
    }

    async fn assert_closed(socket: &mut tokio::net::TcpStream) {
        let mut rest = Vec::new();
        let read = socket.read_to_end(&mut rest);
        tokio::time::timeout(Duration::from_secs(5), read)
            .await
            .expect("the connection closes")
            .unwrap();
    }

    #[tokio::test]
    async fn an_answer_before_a_late_body_announces_the_close() {
        let (addr, stop, task) = server(QUICK).await;
        let mut socket = tokio::net::TcpStream::connect(addr).await.unwrap();
        socket
            .write_all(b"POST /refused HTTP/1.1\r\nHost: x\r\nContent-Length: 4\r\n\r\n")
            .await
            .unwrap();
        let head = answer(&mut socket).await;
        assert!(head.starts_with("http/1.1 401"), "{head}");
        assert!(head.contains("connection: close"), "{head}");
        // A closing answer promises no idle time: `serve` layers the two
        // announcements so the keep-alive one sees the close.
        assert!(!head.contains("keep-alive"), "{head}");
        // The body comes after the answer, in a write of its own.
        let _ = socket.write_all(b"late").await;
        assert_closed(&mut socket).await;
        let _ = stop.send(());
        task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn a_route_that_does_not_exist_announces_the_close_too() {
        let (addr, stop, task) = server(QUICK).await;
        let mut socket = tokio::net::TcpStream::connect(addr).await.unwrap();
        socket
            .write_all(b"POST /nowhere HTTP/1.1\r\nHost: x\r\nContent-Length: 4\r\n\r\n")
            .await
            .unwrap();
        let head = answer(&mut socket).await;
        assert!(head.starts_with("http/1.1 404"), "{head}");
        assert!(head.contains("connection: close"), "{head}");
        let _ = stop.send(());
        task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn a_body_that_was_read_keeps_the_connection_open() {
        let (addr, stop, task) = server(QUICK).await;
        let mut socket = tokio::net::TcpStream::connect(addr).await.unwrap();
        for request in [
            &b"POST /read HTTP/1.1\r\nHost: x\r\nContent-Length: 4\r\n\r\n"[..],
            b"POST /read HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n",
        ] {
            socket.write_all(request).await.unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
            let body: &[u8] = if request.ends_with(b"chunked\r\n\r\n") {
                b"4\r\nlate\r\n0\r\n\r\n"
            } else {
                b"late"
            };
            socket.write_all(body).await.unwrap();
            let head = answer(&mut socket).await;
            assert!(head.starts_with("http/1.1 200"), "{head}");
            assert!(!head.contains("connection: close"), "{head}");
        }
        socket
            .write_all(b"GET /ok HTTP/1.1\r\nHost: x\r\n\r\n")
            .await
            .unwrap();
        assert!(answer(&mut socket).await.starts_with("http/1.1 200"));
        let _ = stop.send(());
        task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn a_request_without_a_body_keeps_the_connection_open() {
        let (addr, stop, task) = server(QUICK).await;
        let mut socket = tokio::net::TcpStream::connect(addr).await.unwrap();
        for _ in 0..2 {
            socket
                .write_all(b"GET /ok HTTP/1.1\r\nHost: x\r\n\r\n")
                .await
                .unwrap();
            let head = answer(&mut socket).await;
            assert!(head.starts_with("http/1.1 200"), "{head}");
            assert!(!head.contains("connection: close"), "{head}");
        }
        let _ = stop.send(());
        task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn shutdown_does_not_wait_for_a_stuck_request_past_the_drain() {
        let (addr, stop, task) = server(QUICK).await;
        let mut socket = tokio::net::TcpStream::connect(addr).await.unwrap();
        socket
            .write_all(b"GET /stuck HTTP/1.1\r\nHost: x\r\n\r\n")
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        let started = Instant::now();
        let _ = stop.send(());
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("serve returned")
            .unwrap()
            .unwrap();
        assert!(started.elapsed() < Duration::from_secs(2));
    }
}
