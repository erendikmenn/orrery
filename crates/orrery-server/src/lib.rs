//! Process wiring for the `orrery` binary.
//!
//! A single binary runs every server role. `--role all` (the default) runs
//! everything in one process for local development; the other roles let a
//! deployment scale API, ingest and worker processes independently.
//! `orrery migrate` applies the schema migrations and exits; `orrery admin`
//! creates organizations, workspaces and API keys.

pub mod admin;
mod app;
pub mod config;
pub mod serve;

use std::fmt;

use anyhow::Context as _;
use clap::{Parser, Subcommand, ValueEnum};
use orrery_storage::{ClickHouseStorage, Storage as _};
use tokio::net::TcpListener;
use tokio::sync::watch;

use crate::app::App;
use crate::config::{Config, Settings};
pub use crate::serve::{ServeLimits, serve};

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
#[derive(Clone, Debug, PartialEq, Eq, Subcommand)]
pub enum Command {
    /// Apply pending ClickHouse and Postgres schema migrations, then exit.
    Migrate,
    /// Create organizations, workspaces and API keys in Postgres.
    Admin {
        /// The admin command.
        #[command(subcommand)]
        command: admin::AdminCommand,
    },
}

/// Runs the command selected in `cli`, or the server until a shutdown
/// signal.
pub async fn run(cli: Cli) -> anyhow::Result<()> {
    let config = cli.settings.resolve()?;
    match cli.command {
        Some(Command::Migrate) => migrate(&config).await,
        Some(Command::Admin { command }) => {
            admin::run(&config, command, &mut std::io::stdout().lock()).await
        }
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

    let app = App::start(&config).await?;
    let served = serve_all(&config, app.state()).await;

    // Graceful shutdown: the servers have stopped taking requests; store
    // every buffered write before exiting, within the rest of the
    // shutdown time (the requests in flight had the first half).
    let flush = config.shutdown_timeout.saturating_sub(drain_time(&config));
    match tokio::time::timeout(flush, app.shutdown()).await {
        Ok(0) => tracing::info!("buffers flushed; orrery stopped"),
        Ok(lost) => tracing::error!(
            lost,
            "orrery stopped; buffered writes could not be stored (their requests were answered with an error)"
        ),
        Err(_) => tracing::error!(
            flush_ms = flush.as_millis(),
            "orrery stopped at the shutdown deadline; writes still buffered were not stored (their requests were not acknowledged)"
        ),
    }
    served
}

/// The part of `ORRERY_SHUTDOWN_TIMEOUT_MS` the requests in flight get to
/// finish; the rest is for flushing the buffers.
fn drain_time(config: &Config) -> std::time::Duration {
    config.shutdown_timeout / 2
}

/// Resolves once `stop` is set (or its sender is gone).
async fn stopped(mut stop: watch::Receiver<bool>) {
    let _ = stop.wait_for(|stop| *stop).await;
}

/// Serves HTTP, and OTLP/gRPC in the roles that run ingest, until a
/// shutdown signal or until one server fails; either way both stop
/// taking requests and finish the ones in flight.
async fn serve_all(config: &Config, state: orrery_api::AppState) -> anyhow::Result<()> {
    let listener = TcpListener::bind(config.listen)
        .await
        .with_context(|| format!("failed to bind {}", config.listen))?;
    let grpc_listener = if matches!(config.role, Role::All | Role::Ingest) {
        Some(
            TcpListener::bind(config.otlp_grpc_listen)
                .await
                .with_context(|| format!("failed to bind {}", config.otlp_grpc_listen))?,
        )
    } else {
        None
    };
    let addr = listener.local_addr()?;
    let grpc_addr = grpc_listener
        .as_ref()
        .map(TcpListener::local_addr)
        .transpose()?;
    tracing::info!(role = %config.role, %addr, otlp_grpc = ?grpc_addr, "orrery listening");

    let (stop, stop_rx) = watch::channel(false);
    let on_signal = {
        let stop = stop.clone();
        tokio::spawn(async move {
            shutdown_signal().await;
            let _ = stop.send(true);
        })
    };
    let drain = drain_time(config);
    let http = {
        let stop = stop.clone();
        let router = orrery_api::router(state.clone());
        let stop_rx = stop_rx.clone();
        let limits = ServeLimits {
            drain,
            ..ServeLimits::default()
        };
        async move {
            let result = serve(listener, router, stopped(stop_rx), limits)
                .await
                .context("the HTTP server failed");
            let _ = stop.send(true);
            result
        }
    };
    let grpc = async move {
        let Some(listener) = grpc_listener else {
            return Ok(());
        };
        let serving = orrery_api::otlp::grpc::serve(listener, state, stopped(stop_rx.clone()));
        // tonic waits for the calls in flight without a limit: stop
        // waiting `drain` after the shutdown signal.
        let deadline = async {
            stopped(stop_rx).await;
            tokio::time::sleep(drain).await;
        };
        let result = tokio::select! {
            result = serving => result.context("the OTLP gRPC server failed"),
            () = deadline => {
                tracing::warn!("OTLP gRPC calls still in flight at the shutdown deadline are cut off");
                Ok(())
            }
        };
        let _ = stop.send(true);
        result
    };
    let (http, grpc) = tokio::join!(http, grpc);
    on_signal.abort();
    http.and(grpc)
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
    use axum::Router;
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

    fn liveness() -> Router {
        Router::new().route("/healthz", axum::routing::get(orrery_api::health::healthz))
    }

    #[tokio::test]
    async fn healthz_returns_ok() {
        let response = liveness()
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
        let server = tokio::spawn(serve(
            listener,
            liveness(),
            async {
                let _ = stop_rx.await;
            },
            ServeLimits::default(),
        ));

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
