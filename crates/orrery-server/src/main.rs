use std::io::IsTerminal as _;

use clap::Parser;
use orrery_server::config::LogFormat;
use tracing_subscriber::EnvFilter;

fn main() -> anyhow::Result<()> {
    let cli = orrery_server::Cli::parse();
    init_logging(cli.settings.log_format);
    orrery_server::runtime()?.block_on(Box::pin(orrery_server::run(cli)))
}

/// Logs go to stderr, so command output on stdout (`orrery admin`) stays
/// machine-readable: human-readable lines (coloured only when stderr is a
/// terminal) or one JSON object per line (`ORRERY_LOG_FORMAT=json`).
fn init_logging(format: LogFormat) {
    // sqlx reports every "already exists" NOTICE of an idempotent
    // migration at info level.
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| "info,sqlx::postgres::notice=warn".into());
    let builder = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(filter);
    match format {
        LogFormat::Text => builder.with_ansi(std::io::stderr().is_terminal()).init(),
        LogFormat::Json => builder.json().with_ansi(false).init(),
    }
}
