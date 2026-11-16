//! Process wiring for the `orrery` binary.
//!
//! A single binary runs every server role. `--role all` (the default) runs
//! everything in one process for local development; the other roles let a
//! deployment scale API, ingest and worker processes independently.
//! `orrery migrate` applies the schema migrations and exits; `orrery admin`
//! creates organizations, workspaces and API keys.

pub mod admin;
mod admission;
mod app;
mod background;
pub mod config;
pub mod erase;
pub mod limits;
pub mod openrouter;
pub mod reconcile;
pub mod replay;
pub mod scrub;
pub mod serve;
pub mod supervisor;

use std::fmt;
use std::sync::Arc;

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

/// The version `--version` prints; a build with test-only crash points or a
/// test clock says so, so a release check can refuse it
/// (`orrery_core::failpoint`, `orrery_core::test_clock`).
#[cfg(all(feature = "failpoints", feature = "test-clock"))]
pub const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), "+failpoints+test-clock");
/// The version `--version` prints.
#[cfg(all(feature = "failpoints", not(feature = "test-clock")))]
pub const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), "+failpoints");
/// The version `--version` prints.
#[cfg(all(not(feature = "failpoints"), feature = "test-clock"))]
pub const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), "+test-clock");
/// The version `--version` prints.
#[cfg(not(any(feature = "failpoints", feature = "test-clock")))]
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Command-line interface of the `orrery` binary.
#[derive(Debug, Parser)]
#[command(
    name = "orrery",
    version = VERSION,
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
    /// Rebuild the trace store from the raw event archive: replay it into
    /// the ClickHouse database `--clickhouse-database` names (a fresh one).
    Replay {
        /// Replay only this workspace (repeatable); every workspace of the
        /// archive by default.
        #[arg(long = "workspace")]
        workspaces: Vec<orrery_core::ids::WorkspaceId>,
        /// Replay into a database that already holds events of a
        /// workspace (each replayed event is then stored twice).
        #[arg(long)]
        allow_existing: bool,
        /// Workspaces replayed at once.
        #[arg(long, default_value_t = replay::DEFAULT_PARALLEL_WORKSPACES,
              value_parser = clap::value_parser!(u16).range(1..=64))]
        parallel: u16,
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
        Some(Command::Replay {
            workspaces,
            allow_existing,
            parallel,
        }) => {
            let summary = replay::replay(
                &config,
                &replay::ReplayOptions {
                    workspaces,
                    allow_existing,
                    parallel: usize::from(parallel),
                },
            )
            .await?;
            let mut out = std::io::stdout().lock();
            serde_json::to_writer_pretty(&mut out, &summary)?;
            std::io::Write::write_all(&mut out, b"\n")?;
            Ok(())
        }
        None => run_server(config).await,
    }
}

/// Applies the ClickHouse and Postgres migrations.
pub async fn migrate(config: &Config) -> anyhow::Result<()> {
    migrate_stores(&config.clickhouse, &config.postgres).await
}

/// Applies the ClickHouse and Postgres migrations of one deployment, one
/// process at a time: processes that start together on empty stores wait for
/// the deployment's schema lock, and the later ones find the schema current.
pub async fn migrate_stores(
    clickhouse: &orrery_storage::ClickHouseConfig,
    postgres: &orrery_meta::PostgresConfig,
) -> anyhow::Result<()> {
    let lock = orrery_meta::lock_schema(postgres)
        .await
        .context("cannot connect to Postgres")?;
    let storage =
        ClickHouseStorage::new(clickhouse.clone()).context("invalid ClickHouse settings")?;
    let report = storage.migrate().await;
    storage.shutdown().await;
    let report = report.context("ClickHouse migration failed")?;
    tracing::info!(
        applied = ?report.applied,
        already_applied = report.already_applied.len(),
        database = %clickhouse.database,
        "ClickHouse schema is current"
    );

    let pool = orrery_meta::connect(postgres)
        .await
        .context("cannot connect to Postgres")?;
    let result = orrery_meta::migrate(&pool)
        .await
        .context("Postgres migration failed");
    pool.close().await;
    result?;
    tracing::info!("Postgres schema is current");
    lock.release(postgres.acquire_timeout)
        .await
        .context("cannot release the schema migration lock")?;
    Ok(())
}

async fn run_server(config: Config) -> anyhow::Result<()> {
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        config = %config.summary(),
        "orrery starting"
    );
    orrery_core::metrics::register_build_info(env!("CARGO_PKG_VERSION"), config.role.as_str());
    limits::raise_open_file_limit();
    if config.migrate_on_startup {
        migrate(&config).await?;
    }

    let worker = local_worker(&config)?;
    let listeners = bind_all(&config).await?;
    let listen = listeners.http.local_addr()?;
    let links = link_base(&config, listen)?;
    let app = App::start(&config, worker.as_ref().map(|worker| &worker.token), links).await?;
    // A supervised worker's stop comes first and takes a third of the
    // shutdown time; the servers share the rest as before.
    let worker_stop = match worker {
        Some(_) => config.shutdown_timeout / 3,
        None => std::time::Duration::ZERO,
    };
    let budget = config.shutdown_timeout.saturating_sub(worker_stop);
    // Started once the listener is bound, so its first lease connects.
    let worker_url = worker_url(listen);
    let supervisor = Arc::new(tokio::sync::Mutex::new(
        worker.map(|worker| worker.start(worker_url, worker_stop)),
    ));
    let on_shutdown = {
        let supervisor = Arc::clone(&supervisor);
        let queue = app.state().queue().clone();
        // The worker stops while the servers still serve its last
        // reports; then the queue's long polls end.
        async move {
            stop_worker(&supervisor).await;
            queue.close();
        }
    };
    let served = serve_all(
        listeners,
        app.state(),
        &config,
        drain_time(budget),
        on_shutdown,
    )
    .await;
    // A server that failed ends without the signal: stop the worker here.
    stop_worker(&supervisor).await;

    // Graceful shutdown: the servers have stopped taking requests; store
    // every buffered write before exiting, within the rest of the
    // shutdown time (the requests in flight had the first half).
    let flush = budget.saturating_sub(drain_time(budget));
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

/// Local mode's supervised worker (ADR 0015): its command and its
/// ephemeral token, which only this process accepts.
struct LocalWorker {
    command: String,
    token: orrery_core::worker_token::WorkerToken,
}

impl LocalWorker {
    /// Starts supervising the worker, which reaches orrery at `url`; a
    /// stop waits `stop_timeout` for it.
    fn start(self, url: String, stop_timeout: std::time::Duration) -> supervisor::Supervisor {
        supervisor::Supervisor::start(supervisor::SupervisorConfig::new(
            self.command,
            url,
            self.token.to_token_string(),
            stop_timeout,
        ))
    }
}

/// The worker the `all` role supervises, when `ORRERY_WORKER_COMMAND`
/// is set.
fn local_worker(config: &Config) -> anyhow::Result<Option<LocalWorker>> {
    let Some(command) = config.worker_command.clone() else {
        return Ok(None);
    };
    if config.role != Role::All {
        return Ok(None);
    }
    let token = orrery_core::worker_token::WorkerToken::generate()
        .map_err(|_| anyhow::anyhow!("the system random number generator failed"))?;
    Ok(Some(LocalWorker { command, token }))
}

/// Stops the supervised worker, if it still runs.
async fn stop_worker(supervisor: &tokio::sync::Mutex<Option<supervisor::Supervisor>>) {
    let running = supervisor.lock().await.take();
    if let Some(running) = running {
        running.stop().await;
    }
}

/// The base of the links this process returns (ADR 0029): the configured
/// public URL; else, outside local mode, the listener's own origin, since
/// nothing admits the authority of a request there. `None` in local mode,
/// where a link takes the admitted request's scheme and host.
fn link_base(config: &Config, listen: std::net::SocketAddr) -> anyhow::Result<Option<url::Url>> {
    if config.public_url.is_some() {
        return Ok(config.public_url.clone());
    }
    if config.auth == config::AuthMode::Local {
        return Ok(None);
    }
    if !listen.ip().is_loopback() {
        tracing::warn!(
            "ORRERY_PUBLIC_URL is not set: attachment URLs name this listener, which clients reaching orrery through another name cannot use"
        );
    }
    Ok(Some(url::Url::parse(&worker_url(listen))?))
}

/// The URL the supervised worker reaches this process at: the HTTP
/// listener, on loopback when it listens on every address.
fn worker_url(listen: std::net::SocketAddr) -> String {
    let ip = match listen.ip() {
        std::net::IpAddr::V4(v4) if v4.is_unspecified() => {
            std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
        }
        std::net::IpAddr::V6(v6) if v6.is_unspecified() => {
            std::net::IpAddr::V6(std::net::Ipv6Addr::LOCALHOST)
        }
        ip => ip,
    };
    format!("http://{}", std::net::SocketAddr::new(ip, listen.port()))
}

/// The part of the servers' shutdown time (`ORRERY_SHUTDOWN_TIMEOUT_MS`,
/// less a supervised worker's stop) the requests in flight get to
/// finish; the rest is for flushing the buffers.
fn drain_time(budget: std::time::Duration) -> std::time::Duration {
    budget / 2
}

/// Resolves once `stop` is set (or its sender is gone).
async fn stopped(mut stop: watch::Receiver<bool>) {
    let _ = stop.wait_for(|stop| *stop).await;
}

/// The listeners of a server process.
struct Listeners {
    http: TcpListener,
    /// OTLP/gRPC, in the roles that run ingest.
    grpc: Option<TcpListener>,
    /// `GET /metrics`, when it has a listener of its own.
    metrics: Option<TcpListener>,
}

/// Binds `addr`.
async fn bind(addr: std::net::SocketAddr) -> anyhow::Result<TcpListener> {
    TcpListener::bind(addr)
        .await
        .with_context(|| format!("failed to bind {addr}"))
}

/// Binds every listener of the process and logs their addresses.
async fn bind_all(config: &Config) -> anyhow::Result<Listeners> {
    let http = bind(config.listen).await?;
    let grpc = if matches!(config.role, Role::All | Role::Ingest) {
        Some(bind(config.otlp_grpc_listen).await?)
    } else {
        None
    };
    let metrics = match config.metrics_listen {
        Some(addr) => Some(bind(addr).await?),
        None => None,
    };
    let local = |listener: Option<&TcpListener>| listener.map(TcpListener::local_addr).transpose();
    tracing::info!(
        role = %config.role,
        addr = %http.local_addr()?,
        otlp_grpc = ?local(grpc.as_ref())?,
        metrics = ?local(metrics.as_ref())?,
        "orrery listening"
    );
    Ok(Listeners {
        http,
        grpc,
        metrics,
    })
}

/// Serves HTTP, and OTLP/gRPC in the roles that run ingest, until a
/// shutdown signal or until one server fails; either way both stop
/// taking requests and finish the ones in flight. `/metrics` is served
/// on its own listener when one is configured, else on the HTTP one.
async fn serve_all(
    listeners: Listeners,
    state: orrery_api::AppState,
    config: &Config,
    drain: std::time::Duration,
    on_shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> anyhow::Result<()> {
    let Listeners {
        http: listener,
        grpc: grpc_listener,
        metrics: metrics_listener,
    } = listeners;

    let (stop, stop_rx) = watch::channel(false);
    let on_signal = {
        let stop = stop.clone();
        tokio::spawn(async move {
            shutdown_signal().await;
            on_shutdown.await;
            let _ = stop.send(true);
        })
    };
    let (main_router, metrics_router) = split_metrics_routes(
        orrery_api::router(state.clone()),
        orrery_api::observe::metrics_router(state.clone()),
        metrics_listener.is_some(),
    );
    let metrics_router = metrics_listener.zip(metrics_router);
    let main_router = admission::protect(main_router, config, listener.local_addr()?);
    let metrics_router = metrics_router
        .map(|(listener, router)| {
            let router = admission::protect(router, config, listener.local_addr()?);
            Ok::<_, std::io::Error>((listener, router))
        })
        .transpose()?;
    let metrics = {
        let stop_rx = stop_rx.clone();
        async move {
            let Some((listener, router)) = metrics_router else {
                return Ok(());
            };
            let limits = ServeLimits {
                drain,
                ..ServeLimits::default()
            };
            serve(listener, router, stopped(stop_rx), limits)
                .await
                .context("the metrics server failed")
        }
    };
    let http = {
        let stop = stop.clone();
        let router = main_router;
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
    let (http, grpc, metrics) = tokio::join!(http, grpc, metrics);
    on_signal.abort();
    http.and(grpc).and(metrics)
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

/// The stack of the runtime's threads. Decoding and encoding JSON recurse once
/// per level, up to `orrery_core::json::MAX_DEPTH`, with a frame size that
/// depends on the build: an unoptimized one came close to, and once exceeded,
/// Tokio's default of 2 MiB, which aborts the whole process.
pub const THREAD_STACK_BYTES: usize = 8 * 1024 * 1024;

/// The runtime every role runs on.
///
/// # Errors
/// When the operating system refuses its threads or its I/O driver.
pub fn runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_stack_size(THREAD_STACK_BYTES)
        .build()
}

/// A dedicated metrics listener removes the route from the main listener.
fn split_metrics_routes(
    main: axum::Router,
    metrics: axum::Router,
    dedicated: bool,
) -> (axum::Router, Option<axum::Router>) {
    if dedicated {
        (main, Some(metrics))
    } else {
        (main.merge(metrics), None)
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
    fn the_version_names_a_failpoint_build() {
        // A release build has no crash points; a test build says it has them.
        assert_eq!(
            VERSION.contains("+failpoints"),
            orrery_core::failpoint::COMPILED
        );
        assert_eq!(
            VERSION.contains("+test-clock"),
            orrery_core::test_clock::COMPILED
        );
        assert!(VERSION.starts_with(env!("CARGO_PKG_VERSION")));
    }

    #[test]
    fn runtime_threads_have_room_beyond_the_default_stack() {
        /// Recurses until `target` bytes of stack below `top` are in use.
        #[inline(never)]
        fn descend(top: usize, target: usize) -> usize {
            let frame = std::hint::black_box([0_u8; 256]);
            let used = top.abs_diff(std::ptr::from_ref(&frame).addr());
            if used >= target {
                used
            } else {
                descend(top, target).max(usize::from(std::hint::black_box(frame)[0]))
            }
        }
        // Past Tokio's default of 2 MiB, which would abort this test.
        let target = 3 * 1024 * 1024;
        let runtime = runtime().unwrap();
        let used = runtime
            .block_on(runtime.spawn(async move {
                let top = 0_u8;
                descend(std::ptr::from_ref(&top).addr(), target)
            }))
            .unwrap();
        assert!(used >= target);
    }

    #[test]
    fn links_never_take_their_origin_from_a_request_outside_local_mode() {
        let listen = "0.0.0.0:41484".parse().unwrap();
        let config = |args: &[&str]| {
            let mut all = vec!["orrery"];
            all.extend_from_slice(args);
            Cli::try_parse_from(all)
                .unwrap()
                .settings
                .resolve()
                .unwrap()
        };
        let keys = config(&["--auth", "api-key"]);
        assert_eq!(
            link_base(&keys, listen).unwrap().unwrap().as_str(),
            "http://127.0.0.1:41484/"
        );
        let public = config(&[
            "--auth",
            "api-key",
            "--public-url",
            "https://orrery.example",
        ]);
        assert_eq!(
            link_base(&public, listen).unwrap().unwrap().as_str(),
            "https://orrery.example/"
        );
        assert_eq!(
            link_base(&config(&["--auth", "local"]), listen).unwrap(),
            None
        );
    }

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
        let cli = Cli::try_parse_from(["orrery", "replay", "--allow-existing"]).unwrap();
        assert_eq!(
            cli.command,
            Some(Command::Replay {
                workspaces: Vec::new(),
                allow_existing: true,
                parallel: replay::DEFAULT_PARALLEL_WORKSPACES,
            })
        );
        assert!(Cli::try_parse_from(["orrery", "replay", "--workspace", "x"]).is_err());
        let cli = Cli::try_parse_from(["orrery", "replay", "--parallel", "8"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Replay { parallel: 8, .. })
        ));
        assert!(Cli::try_parse_from(["orrery", "replay", "--parallel", "0"]).is_err());
    }

    #[test]
    fn the_worker_reaches_the_listener_on_loopback() {
        assert_eq!(
            worker_url("127.0.0.1:8484".parse().unwrap()),
            "http://127.0.0.1:8484"
        );
        assert_eq!(
            worker_url("0.0.0.0:9000".parse().unwrap()),
            "http://127.0.0.1:9000"
        );
        assert_eq!(
            worker_url("[::]:9000".parse().unwrap()),
            "http://[::1]:9000"
        );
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
    #[tokio::test]
    async fn metrics_routes_follow_the_selected_listener() {
        for dedicated in [false, true] {
            let (main, metrics) = split_metrics_routes(
                liveness(),
                Router::new().route("/metrics", axum::routing::get(|| async { "metrics" })),
                dedicated,
            );
            let response = main
                .oneshot(Request::get("/metrics").body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(
                response.status(),
                if dedicated {
                    StatusCode::NOT_FOUND
                } else {
                    StatusCode::OK
                }
            );
            assert_eq!(metrics.is_some(), dedicated);
            if let Some(metrics) = metrics {
                let response = metrics
                    .oneshot(Request::get("/metrics").body(Body::empty()).unwrap())
                    .await
                    .unwrap();
                assert_eq!(response.status(), StatusCode::OK);
            }
        }
    }
}
