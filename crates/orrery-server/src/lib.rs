//! Process wiring for the `orrery` binary.
//!
//! A single binary runs every server role. `--role all` (the default) runs
//! everything in one process for local development; the other roles let a
//! deployment scale API, ingest and worker processes independently.

use std::fmt;
use std::net::SocketAddr;

use anyhow::Context as _;
use axum::Router;
use axum::routing::get;
use clap::{Parser, ValueEnum};
use tokio::net::TcpListener;

/// The server role a process runs, selected with `--role`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum Role {
    /// Every role in one process (local mode).
    #[default]
    All,
    /// Query and management HTTP API, plus the UI.
    Api,
    /// Trace ingestion (LangSmith-compatible HTTP and OTLP).
    Ingest,
    /// Background jobs such as online evaluation rules.
    Worker,
}

impl Role {
    /// The name used on the command line and in logs.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Api => "api",
            Self::Ingest => "ingest",
            Self::Worker => "worker",
        }
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Command-line interface of the `orrery` binary.
#[derive(Debug, Parser)]
#[command(
    name = "orrery",
    version,
    about = "Agent tracing and evaluation platform"
)]
pub struct Cli {
    /// Server role this process runs.
    #[arg(long, value_enum, default_value_t = Role::All, env = "ORRERY_ROLE")]
    pub role: Role,

    /// Address the HTTP server listens on.
    #[arg(long, default_value = "127.0.0.1:8484", env = "ORRERY_LISTEN")]
    pub listen: SocketAddr,
}

/// HTTP routes shared by every role.
pub fn router() -> Router {
    Router::new().route("/healthz", get(healthz))
}

async fn healthz() -> &'static str {
    "ok"
}

/// Serves the router on `listener` until `shutdown` resolves.
pub async fn serve<F>(listener: TcpListener, shutdown: F) -> std::io::Result<()>
where
    F: Future<Output = ()> + Send + 'static,
{
    axum::serve(listener, router())
        .with_graceful_shutdown(shutdown)
        .await
}

/// Runs the process for the role selected in `cli` until a shutdown signal.
pub async fn run(cli: Cli) -> anyhow::Result<()> {
    let listener = TcpListener::bind(cli.listen)
        .await
        .with_context(|| format!("failed to bind {}", cli.listen))?;
    let addr = listener.local_addr()?;

    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        role = %cli.role,
        %addr,
        "orrery starting"
    );
    serve(listener, shutdown_signal()).await?;
    tracing::info!("orrery stopped");
    Ok(())
}

/// Resolves on Ctrl-C, or on SIGTERM on Unix.
async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(err) = tokio::signal::ctrl_c().await {
            tracing::error!(%err, "failed to listen for Ctrl-C");
            std::future::pending::<()>().await;
        }
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(err) => {
                tracing::error!(%err, "failed to listen for SIGTERM");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {}
        () = terminate => {}
    }
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use clap::CommandFactory as _;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tower::ServiceExt as _;

    use super::*;

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn role_defaults_to_all() {
        let cli = Cli::try_parse_from(["orrery"]).unwrap();
        assert_eq!(cli.role, Role::All);
    }

    #[test]
    fn every_role_parses_from_its_name() {
        for role in [Role::All, Role::Api, Role::Ingest, Role::Worker] {
            let cli = Cli::try_parse_from(["orrery", "--role", role.as_str()]).unwrap();
            assert_eq!(cli.role, role);
            assert_eq!(role.to_string(), role.as_str());
        }
    }

    #[test]
    fn unknown_role_is_rejected() {
        assert!(Cli::try_parse_from(["orrery", "--role", "scheduler"]).is_err());
    }

    #[tokio::test]
    async fn healthz_returns_ok() {
        let response = router()
            .oneshot(Request::get("/healthz").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        assert_eq!(&body[..], b"ok");
    }

    #[tokio::test]
    async fn serve_answers_healthz_over_tcp() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(serve(listener, async {
            let _ = stop_rx.await;
        }));

        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        stream
            .write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).await.unwrap();
        assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
        assert!(response.ends_with("ok"), "{response}");

        stop_tx.send(()).unwrap();
        server.await.unwrap().unwrap();
    }
}
