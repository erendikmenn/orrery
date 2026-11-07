//! A ClickHouse in memory, for the tests of what a read does when the store
//! answers late, refuses or says nothing.
//!
//! Its connections are Tokio duplex streams, not sockets. Tokio's paused
//! clock jumps as soon as every task waits, which a socket gives no way to
//! rule out while bytes are on their way; here a byte in flight is a task
//! that can run, so the clock moves only when the client really waits.

use std::future::{Ready, ready};
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use clickhouse::Client;
use hyper::Uri;
use hyper::rt::{Read, ReadBufCursor, Write};
use hyper_util::client::legacy::connect::{Connected, Connection};
use hyper_util::rt::{TokioExecutor, TokioIo};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, DuplexStream};

/// The end of a liveness check's request: its whole body.
const CHECK: &[u8] = b"\r\n\r\nSELECT 1";

/// What the store says to a liveness check. Every other query hangs.
#[derive(Clone, Debug)]
pub(super) enum Check {
    /// Takes it and says nothing.
    Silence,
    /// Sends these bytes, a whole HTTP response.
    Reply(Vec<u8>),
}

/// An HTTP response with these headers, whose length it adds.
pub(super) fn response(status: &str, headers: &str, body: &[u8]) -> Vec<u8> {
    let length = body.len();
    let head = format!("HTTP/1.1 {status}\r\n{headers}Content-Length: {length}\r\n\r\n");
    [head.as_bytes(), body].concat()
}

/// A client whose every connection goes to a store that treats a liveness
/// check as `check`.
pub(super) fn client(check: Check) -> Client {
    Client::with_http_client(
        hyper_util::client::legacy::Client::builder(TokioExecutor::new())
            .build(Connector { check }),
    )
    .with_url("http://clickhouse.invalid")
}

#[derive(Clone)]
struct Connector {
    check: Check,
}

impl tower_service::Service<Uri> for Connector {
    type Response = Wire;
    type Error = io::Error;
    type Future = Ready<io::Result<Wire>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, _: Uri) -> Self::Future {
        let (near, far) = tokio::io::duplex(64 * 1024);
        tokio::spawn(serve(far, self.check.clone()));
        ready(Ok(Wire(TokioIo::new(near))))
    }
}

async fn serve(mut wire: DuplexStream, check: Check) {
    let mut asked: Vec<u8> = Vec::new();
    let mut chunk = [0; 4096];
    while let Ok(read @ 1..) = wire.read(&mut chunk).await {
        asked.extend(chunk.iter().take(read));
        if !asked.ends_with(CHECK) {
            continue;
        }
        asked.clear();
        if let Check::Reply(bytes) = &check
            && wire.write_all(bytes).await.is_err()
        {
            return;
        }
    }
}

/// The client's end of a connection.
struct Wire(TokioIo<DuplexStream>);

impl Connection for Wire {
    fn connected(&self) -> Connected {
        Connected::new()
    }
}

impl Read for Wire {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: ReadBufCursor<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().0).poll_read(cx, buf)
    }
}

impl Write for Wire {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().0).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().0).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().0).poll_shutdown(cx)
    }
}
