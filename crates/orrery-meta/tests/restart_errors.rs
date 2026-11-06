//! What a client of Postgres sees while the server restarts, from a listener
//! that answers the wire protocol's bytes as a restarting server does. These
//! must read as unavailable, so API callers get a retryable status.

// Test code: failures panic.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use orrery_core::error::{ErrorCode, HasErrorCode as _};
use orrery_meta::MetaError;
use sqlx::Connection as _;
use sqlx::postgres::{PgConnectOptions, PgConnection, PgSslMode};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;

/// The error of connecting to a server that answers `answer` once it read
/// what the client sends first (`ssl_mode` decides whether that is an
/// `SSLRequest` or the startup message).
async fn connect_error(ssl_mode: PgSslMode, answer: Vec<u8>) -> MetaError {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = [0; 512];
        let _ = socket.read(&mut request).await.unwrap();
        socket.write_all(&answer).await.unwrap();
        socket.shutdown().await.unwrap();
    });
    let options = PgConnectOptions::new()
        .host("127.0.0.1")
        .port(port)
        .username("orrery")
        .ssl_mode(ssl_mode);
    let error = PgConnection::connect_with(&options)
        .await
        .expect_err("the connection must fail");
    server.await.unwrap();
    MetaError::from(error)
}

/// A FATAL `ErrorResponse` with `sqlstate`.
fn fatal(sqlstate: &str) -> Vec<u8> {
    let fields = format!("SFATAL\0VFATAL\0C{sqlstate}\0Mrestarting\0\0");
    let mut message = vec![b'E'];
    message.extend_from_slice(&(u32::try_from(fields.len()).unwrap() + 4).to_be_bytes());
    message.extend_from_slice(fields.as_bytes());
    message
}

#[tokio::test]
async fn a_garbled_ssl_handshake_is_unavailable() {
    // Observed in C-PG-01: "unexpected response from SSLRequest".
    let error = connect_error(PgSslMode::Prefer, b"E".to_vec()).await;
    assert_eq!(error.error_code(), ErrorCode::Unavailable, "{error}");
}

#[tokio::test]
async fn a_server_that_is_starting_or_stopping_is_unavailable() {
    for sqlstate in [
        "57P01", // admin_shutdown
        "57P02", // crash_shutdown
        "57P03", // cannot_connect_now
        "08006", // connection_failure
        "53300", // too_many_connections
    ] {
        let error = connect_error(PgSslMode::Disable, fatal(sqlstate)).await;
        assert_eq!(
            error.error_code(),
            ErrorCode::Unavailable,
            "{sqlstate}: {error}"
        );
    }
}

#[tokio::test]
async fn other_server_errors_stay_internal() {
    // A refused login is a configuration fault, which retrying cannot fix.
    let error = connect_error(PgSslMode::Disable, fatal("28P01")).await;
    assert_eq!(error.error_code(), ErrorCode::Internal, "{error}");
}
