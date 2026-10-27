//! Process wiring for the `orrery` binary.
//!
//! A single binary runs every server role. `--role all` (the default) runs
//! everything in one process for local development; the other roles let a
//! deployment scale API, ingest and worker processes independently.
//! `orrery migrate` applies the schema migrations and exits.

pub mod config;

use std::fmt;

use anyhow::Context as _;
use axum::Router;
use axum::routing::get;
use clap::{Parser, Subcommand, ValueEnum};
use orrery_storage::{ClickHouseStorage, Storage as _};
use tokio::net::TcpListener;

use crate::config::{Config, Settings};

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
    /// What to do; without a command, run the server.
    #[command(subcommand)]
    pub command: Option<Command>,

    /// Settings shared by the server and every command.
    #[command(flatten)]
    pub settings: Settings,
}

/// A one-off command instead of the server.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Subcommand)]
pub enum Command {
    /// Apply pending ClickHouse and Postgres schema migrations, then exit.
    Migrate,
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

/// Runs the command selected in `cli`, or the server until a shutdown
/// signal.
pub async fn run(cli: Cli) -> anyhow::Result<()> {
    let config = cli.settings.resolve()?;
    match cli.command {
        Some(Command::Migrate) => migrate(&config).await,
        None => run_server(config).await,
    }
}

/// Applies the ClickHouse and Postgres migrations.
pub async fn migrate(config: &Config) -> anyhow::Result<()> {
    let storage =
        ClickHouseStorage::new(config.clickhouse.clone()).context("invalid ClickHouse settings")?;
    let report = storage.migrate().await;
    storage.shutdown().await;
    let report = report.context("ClickHouse migration failed")?;
    tracing::info!(
        applied = ?report.applied,
        already_applied = report.already_applied.len(),
        database = %config.clickhouse.database,
        "ClickHouse schema is current"
    );

    let pool = orrery_meta::connect(&config.postgres)
        .await
        .context("cannot connect to Postgres")?;
    let result = orrery_meta::migrate(&pool)
        .await
        .context("Postgres migration failed");
    pool.close().await;
    result?;
    tracing::info!("Postgres schema is current");
    Ok(())
}

async fn run_server(config: Config) -> anyhow::Result<()> {
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        config = %config.summary(),
        "orrery starting"
    );
    if config.migrate_on_startup {
        migrate(&config).await?;
    }

    // Every role reads or writes traces. The handle opens connections
    // lazily; its writer must be flushed before the process exits.
    let storage =
        ClickHouseStorage::new(config.clickhouse.clone()).context("invalid ClickHouse settings")?;

    let served = async {
        let listener = TcpListener::bind(config.listen)
            .await
            .with_context(|| format!("failed to bind {}", config.listen))?;
        let addr = listener.local_addr()?;
        tracing::info!(role = %config.role, %addr, "orrery listening");
        serve(listener, shutdown_signal()).await?;
        anyhow::Ok(())
    }
    .await;

    // Graceful shutdown: the HTTP server has stopped taking requests;
    // store every buffered write before exiting.
    storage.shutdown().await;
    tracing::info!("storage flushed; orrery stopped");
    served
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
        if std::env::var_os("ORRERY_ROLE").is_none() {
            assert_eq!(cli.settings.role, Role::All);
        }
        assert_eq!(cli.command, None);
    }

    #[test]
    fn every_role_parses_from_its_name() {
        for role in [Role::All, Role::Api, Role::Ingest, Role::Worker] {
            let cli = Cli::try_parse_from(["orrery", "--role", role.as_str()]).unwrap();
            assert_eq!(cli.settings.role, role);
            assert_eq!(role.to_string(), role.as_str());
        }
    }

    #[test]
    fn migrate_takes_settings_before_and_after_it() {
        let cli = Cli::try_parse_from(["orrery", "--role", "api", "migrate"]).unwrap();
        assert_eq!(cli.command, Some(Command::Migrate));
        assert_eq!(cli.settings.role, Role::Api);
        let cli =
            Cli::try_parse_from(["orrery", "migrate", "--clickhouse-database", "other"]).unwrap();
        assert_eq!(cli.command, Some(Command::Migrate));
        assert_eq!(cli.settings.clickhouse_database, "other");
        assert!(Cli::try_parse_from(["orrery", "replay"]).is_err());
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
