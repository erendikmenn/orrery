use clap::Parser;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Logs go to stderr, so command output on stdout (`orrery admin`) stays
    // machine-readable.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            // sqlx reports every "already exists" NOTICE of an idempotent
            // migration at info level.
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,sqlx::postgres::notice=warn".into()),
        )
        .init();

    orrery_server::run(orrery_server::Cli::parse()).await
}
