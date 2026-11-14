//! Configuration (`docs/architecture.md` section 4, "Configuration").
//!
//! Every setting is a command-line flag with an `ORRERY_*` environment
//! variable (the flag wins). [`Settings`] is what clap parses;
//! [`Settings::resolve`] validates it into a [`Config`] at startup and
//! reports every problem at once. Secrets are held in
//! [`orrery_core::secret::Secret`], are hidden from `--help`, and appear in
//! neither `Debug` output nor error messages.

use std::fmt;
use std::net::SocketAddr;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use clap::{Args, ValueEnum};
use orrery_core::api_key::ApiKey;
use orrery_core::secret::{SecretBytes, SecretString};
use orrery_ingest::IngestConfig;
use orrery_ingest::body::BodyLimits;
use orrery_meta::PostgresConfig;
use orrery_storage::{ClickHouseConfig, ReadLimits, WriterConfig};
use url::Url;

use crate::Role;

/// How requests are authenticated.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum AuthMode {
    /// Requests without a key act in the default workspace; loopback
    /// listeners only.
    Local,
    /// Every request needs an API key.
    ApiKey,
}

impl AuthMode {
    /// The name used on the command line.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::ApiKey => "api-key",
        }
    }
}

/// The format of log lines on stderr.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum LogFormat {
    /// Human-readable lines (coloured only on a terminal).
    #[default]
    Text,
    /// One JSON object per line, with the fields of every enclosing span
    /// (the request id among them).
    Json,
}

// clap's value parsers return a Result.
#[allow(clippy::unnecessary_wraps)]
fn secret(value: &str) -> Result<SecretString, std::convert::Infallible> {
    Ok(SecretString::new(value.to_owned()))
}

/// The settings as given on the command line and in the environment.
#[derive(Debug, Args)]
pub struct Settings {
    /// Server role this process runs.
    #[arg(long, value_enum, default_value_t = Role::All, env = "ORRERY_ROLE", global = true)]
    pub role: Role,

    /// Address the HTTP server listens on.
    #[arg(
        long,
        default_value = "127.0.0.1:8484",
        env = "ORRERY_LISTEN",
        global = true
    )]
    pub listen: SocketAddr,

    /// ClickHouse HTTP endpoint.
    #[arg(
        long,
        default_value = "http://127.0.0.1:18123",
        env = "ORRERY_CLICKHOUSE_URL",
        global = true
    )]
    pub clickhouse_url: String,

    /// ClickHouse user.
    #[arg(
        long,
        default_value = "orrery",
        env = "ORRERY_CLICKHOUSE_USER",
        global = true
    )]
    pub clickhouse_user: String,

    /// ClickHouse password (prefer the environment variable).
    #[arg(
        long,
        default_value = "orrery-dev",
        hide_default_value = true,
        env = "ORRERY_CLICKHOUSE_PASSWORD",
        hide_env_values = true,
        value_parser = secret,
        global = true
    )]
    pub clickhouse_password: SecretString,

    /// ClickHouse database holding orrery's tables.
    #[arg(
        long,
        default_value = "orrery",
        env = "ORRERY_CLICKHOUSE_DATABASE",
        global = true
    )]
    pub clickhouse_database: String,

    /// Server-side time limit of one ClickHouse query, in milliseconds.
    #[arg(
        long,
        default_value_t = 30_000,
        env = "ORRERY_CLICKHOUSE_QUERY_TIMEOUT_MS",
        global = true
    )]
    pub clickhouse_query_timeout_ms: u64,

    /// Client deadline for each trace-store read, including capacity waits.
    #[arg(
        long,
        default_value_t = 3_000,
        env = "ORRERY_TRACE_READ_TIMEOUT_MS",
        global = true
    )]
    pub trace_read_timeout_ms: u64,

    /// Client deadline for each aggregate over a range (statistics, totals,
    /// experiment aggregates), including capacity waits.
    #[arg(
        long,
        default_value_t = 36_000,
        env = "ORRERY_TRACE_HEAVY_READ_TIMEOUT_MS",
        global = true
    )]
    pub trace_heavy_read_timeout_ms: u64,

    /// The most memory one ClickHouse query of orrery may use, in bytes
    /// (`max_memory_usage`; grouping spills to disk past half of it).
    #[arg(
        long,
        default_value_t = 4 * 1024 * 1024 * 1024,
        env = "ORRERY_CLICKHOUSE_MAX_QUERY_MEMORY_BYTES",
        global = true
    )]
    pub clickhouse_max_query_memory_bytes: u64,

    /// Heavy ClickHouse reads (run queries, changed runs, statistics,
    /// totals, threads, experiment reads) one process runs at once.
    #[arg(
        long,
        default_value_t = 4,
        env = "ORRERY_CLICKHOUSE_HEAVY_READS",
        global = true
    )]
    pub clickhouse_heavy_reads: usize,

    /// Heavy ClickHouse reads that may wait for a turn; one more is
    /// answered 503 with `Retry-After` at once.
    #[arg(
        long,
        default_value_t = 64,
        env = "ORRERY_CLICKHOUSE_HEAVY_READ_QUEUE",
        global = true
    )]
    pub clickhouse_heavy_read_queue: usize,

    /// ClickHouse threads one heavy read may use (`max_threads`); 0 sizes
    /// them from the server: a process's heavy reads take half its cores
    /// together, with fewer turns where half cannot cover them.
    #[arg(
        long,
        default_value_t = 0,
        env = "ORRERY_CLICKHOUSE_HEAVY_READ_THREADS",
        global = true
    )]
    pub clickhouse_heavy_read_threads: u64,

    /// The ClickHouse `priority` of heavy reads; above 1, every other query
    /// of the process runs at priority 1 and ClickHouse pauses a heavy read
    /// while one runs. 0 or 1 sets none.
    #[arg(
        long,
        default_value_t = 8,
        env = "ORRERY_CLICKHOUSE_HEAVY_READ_PRIORITY",
        global = true
    )]
    pub clickhouse_heavy_read_priority: u64,

    /// Seconds a rootless trace must receive nothing before a root-only
    /// run listing lists its runs whose parent never arrived (ADR 0041).
    #[arg(
        long,
        default_value_t = 120,
        env = "ORRERY_PARENT_SETTLE_SECONDS",
        global = true
    )]
    pub parent_settle_seconds: u64,

    /// Postgres connection URL (prefer the environment variable; it may
    /// hold the password).
    #[arg(
        long,
        default_value = "postgres://orrery:orrery-dev@127.0.0.1:15432/orrery",
        hide_default_value = true,
        env = "ORRERY_DATABASE_URL",
        hide_env_values = true,
        value_parser = secret,
        global = true
    )]
    pub database_url: SecretString,

    /// Postgres connection pool size.
    #[arg(
        long,
        default_value_t = 10,
        env = "ORRERY_DATABASE_MAX_CONNECTIONS",
        global = true
    )]
    pub database_max_connections: u32,

    /// Postgres connections feedback writers hold their locks on, apart
    /// from the pool: how many feedback writes run at once.
    #[arg(
        long,
        default_value_t = orrery_meta::DEFAULT_FEEDBACK_LOCK_CONNECTIONS,
        env = "ORRERY_DATABASE_FEEDBACK_LOCK_CONNECTIONS",
        global = true
    )]
    pub database_feedback_lock_connections: u32,

    /// Blob store root (`file://` or `s3://`).
    #[arg(
        long,
        default_value = "file://./.orrery/blobs",
        env = "ORRERY_BLOB_URL",
        global = true
    )]
    pub blob_url: String,

    /// OTLP gRPC listener (the `all` and `ingest` roles).
    #[arg(
        long,
        default_value = "127.0.0.1:4317",
        env = "ORRERY_OTLP_GRPC_LISTEN",
        global = true
    )]
    pub otlp_grpc_listen: SocketAddr,

    /// A listener of its own for `GET /metrics` (Prometheus); without it,
    /// `/metrics` is served on the HTTP listener.
    #[arg(long, env = "ORRERY_METRICS_LISTEN", global = true)]
    pub metrics_listen: Option<SocketAddr>,

    /// Format of the log lines on stderr.
    #[arg(
        long,
        value_enum,
        default_value_t = LogFormat::Text,
        env = "ORRERY_LOG_FORMAT",
        global = true
    )]
    pub log_format: LogFormat,

    /// Base64 256-bit master key for BYOK envelope encryption.
    #[arg(long, env = "ORRERY_MASTER_KEY", hide_env_values = true, value_parser = secret, global = true)]
    pub master_key: Option<SecretString>,

    /// Earlier master keys (base64, comma-separated), to read data keys
    /// they wrapped while `orrery admin rotate-master-key` rewraps them.
    #[arg(long, env = "ORRERY_PREVIOUS_MASTER_KEYS", hide_env_values = true, value_parser = secret, global = true)]
    pub previous_master_keys: Option<SecretString>,

    /// Authentication mode; `local` only on loopback (default there),
    /// `api-key` otherwise.
    #[arg(long, value_enum, env = "ORRERY_AUTH", global = true)]
    pub auth: Option<AuthMode>,

    /// An `orr_...` key registered at first start when no organization
    /// exists.
    #[arg(long, env = "ORRERY_BOOTSTRAP_API_KEY", hide_env_values = true, value_parser = secret, global = true)]
    pub bootstrap_api_key: Option<SecretString>,

    /// Additional browser origins admitted by local HTTP listeners.
    #[arg(
        long,
        env = "ORRERY_HTTP_ALLOWED_ORIGINS",
        value_delimiter = ',',
        global = true
    )]
    pub http_allowed_origins: Vec<String>,

    /// External base URL for links orrery returns.
    #[arg(long, env = "ORRERY_PUBLIC_URL", global = true)]
    pub public_url: Option<String>,

    /// Base64 256-bit HMAC key for attachment URLs (generated per process
    /// in the `all` role).
    #[arg(long, env = "ORRERY_URL_SIGNING_KEY", hide_env_values = true, value_parser = secret, global = true)]
    pub url_signing_key: Option<SecretString>,

    /// Apply pending migrations at startup (default: on in the `all`
    /// role, off otherwise).
    #[arg(long, env = "ORRERY_MIGRATE", global = true)]
    pub migrate: Option<bool>,

    /// Days after which a record's redacted values are scrubbed from the
    /// archive (1-30). ADR 0034.
    #[arg(long, env = "ORRERY_ARCHIVE_SCRUB_AFTER_DAYS", default_value_t = 7,
        value_parser = clap::value_parser!(u32).range(1..=30), global = true)]
    pub archive_scrub_after_days: u32,

    /// Terminal-job detail retention; receipts remain until workspace erasure.
    #[arg(long, env = "ORRERY_JOB_RETENTION_DAYS", default_value_t = 30,
        value_parser = clap::value_parser!(u32).range(1..=36500), global = true)]
    pub job_retention_days: u32,

    /// Compact terminal-job detail past the retention period. Off until the
    /// gates of ADR 0033 pass; the first run starts at boot and its
    /// deletions are final. False holds compaction in this process.
    #[arg(long, env = "ORRERY_JOB_COMPACTION_ENABLED", default_value_t = false,
        action = clap::ArgAction::Set, global = true)]
    pub job_compaction_enabled: bool,

    /// Storage writer: flush when the collected rows reach this count.
    #[arg(
        long,
        default_value_t = 100_000,
        env = "ORRERY_WRITER_MAX_BATCH_ROWS",
        global = true
    )]
    pub writer_max_batch_rows: usize,

    /// Storage writer: flush when the collected writes reach this many
    /// bytes.
    #[arg(
        long,
        default_value_t = 8 * 1024 * 1024,
        env = "ORRERY_WRITER_MAX_BATCH_BYTES",
        global = true
    )]
    pub writer_max_batch_bytes: usize,

    /// Storage writer: flush at the latest this many milliseconds after the
    /// first collected write.
    #[arg(
        long,
        default_value_t = 250,
        env = "ORRERY_WRITER_FLUSH_INTERVAL_MS",
        global = true
    )]
    pub writer_flush_interval_ms: u64,

    /// Storage writer: bytes of queued and in-flight writes before writers
    /// wait (or get 429/503).
    #[arg(
        long,
        default_value_t = 256 * 1024 * 1024,
        env = "ORRERY_WRITER_BUFFER_BYTES",
        global = true
    )]
    pub writer_buffer_bytes: usize,

    /// Storage writer: inserts running at once.
    #[arg(
        long,
        default_value_t = 8,
        env = "ORRERY_WRITER_CONCURRENCY",
        global = true
    )]
    pub writer_concurrency: usize,

    /// Ingest: the largest request body as sent (compressed or not).
    #[arg(
        long,
        default_value_t = 64 * 1024 * 1024,
        env = "ORRERY_INGEST_MAX_BODY_BYTES",
        global = true
    )]
    pub ingest_max_body_bytes: usize,

    /// Ingest: the most bytes a request body may decompress to.
    #[arg(
        long,
        default_value_t = 256 * 1024 * 1024,
        env = "ORRERY_INGEST_MAX_DECODED_BYTES",
        global = true
    )]
    pub ingest_max_decoded_bytes: usize,

    /// Ingest: bytes the requests in flight may hold together (raw
    /// bodies, decoded bodies and what they decode into).
    #[arg(
        long,
        default_value_t = 1024 * 1024 * 1024,
        env = "ORRERY_INGEST_BUFFER_BYTES",
        global = true
    )]
    pub ingest_buffer_bytes: usize,

    /// Ingest: the most operations (LangSmith runs and feedback entries,
    /// OTLP spans) one request may hold; a multipart request may also
    /// hold 8 parts per operation.
    #[arg(
        long,
        default_value_t = 100_000,
        env = "ORRERY_INGEST_MAX_OPERATIONS",
        global = true
    )]
    pub ingest_max_operations: usize,

    /// Ingest: milliseconds a request waits for buffer space before it is
    /// answered 429.
    #[arg(
        long,
        default_value_t = 5_000,
        env = "ORRERY_INGEST_BUFFER_WAIT_MS",
        global = true
    )]
    pub ingest_buffer_wait_ms: u64,

    /// Ingest: the oldest run start time accepted, in days before the
    /// receive time.
    #[arg(
        long,
        default_value_t = 400,
        env = "ORRERY_INGEST_MAX_START_AGE_DAYS",
        global = true
    )]
    pub ingest_max_start_age_days: u64,

    /// Ingest: the latest run start time accepted, in hours after the
    /// receive time.
    #[arg(
        long,
        default_value_t = 24,
        env = "ORRERY_INGEST_MAX_START_AHEAD_HOURS",
        global = true
    )]
    pub ingest_max_start_ahead_hours: u64,

    /// Memory the API's reads in flight may hold together for run
    /// payloads (offloaded payloads fetched and the JSON they become);
    /// a read that finds no room within 5 s is answered 429.
    #[arg(
        long,
        default_value_t = 1024 * 1024 * 1024,
        env = "ORRERY_API_READ_BUFFER_BYTES",
        global = true
    )]
    pub api_read_buffer_bytes: usize,

    /// Milliseconds a graceful shutdown may take: the requests in flight
    /// get half of it to finish, the buffers the rest to be stored.
    #[arg(
        long,
        default_value_t = 25_000,
        env = "ORRERY_SHUTDOWN_TIMEOUT_MS",
        global = true
    )]
    pub shutdown_timeout_ms: u64,

    /// Hosts and networks the LLM proxy may reach although they resolve
    /// to private or reserved addresses (comma-separated host names, IP
    /// addresses or CIDR networks); in local mode, also reachable over
    /// http://.
    #[arg(
        long,
        env = "ORRERY_LLM_ALLOWED_HOSTS",
        value_delimiter = ',',
        global = true
    )]
    pub llm_allowed_hosts: Vec<String>,

    /// LLM proxy: milliseconds a provider connection may take to open.
    #[arg(
        long,
        default_value_t = 10_000,
        env = "ORRERY_LLM_CONNECT_TIMEOUT_MS",
        global = true
    )]
    pub llm_connect_timeout_ms: u64,

    /// LLM proxy: milliseconds a whole provider call may take.
    #[arg(
        long,
        default_value_t = 120_000,
        env = "ORRERY_LLM_TIMEOUT_MS",
        global = true
    )]
    pub llm_timeout_ms: u64,

    /// LLM proxy: the largest provider response read, in bytes.
    #[arg(
        long,
        default_value_t = 8 * 1024 * 1024,
        env = "ORRERY_LLM_MAX_RESPONSE_BYTES",
        global = true
    )]
    pub llm_max_response_bytes: usize,

    /// A shell command that runs an eval worker, which the `all` role
    /// supervises (`docs/adr/0015-local-mode-supervises-the-python-worker.md`).
    #[arg(long, env = "ORRERY_WORKER_COMMAND", global = true)]
    pub worker_command: Option<String>,

    /// Ingest: runs whose identity is cached per process.
    #[arg(
        long,
        default_value_t = 262_144,
        env = "ORRERY_INGEST_IDENTITY_CACHE_RUNS",
        global = true
    )]
    pub ingest_identity_cache_runs: usize,
}

/// A validated configuration.
#[derive(Clone, Debug)]
pub struct Config {
    /// The role this process runs.
    pub role: Role,
    /// HTTP listener.
    pub listen: SocketAddr,
    /// Trace storage.
    pub clickhouse: ClickHouseConfig,
    /// Metadata store.
    pub postgres: PostgresConfig,
    /// Postgres connections feedback writers hold their locks on.
    pub feedback_lock_connections: u32,
    /// Blob store root.
    pub blob_url: Url,
    /// OTLP gRPC listener (the `all` and `ingest` roles).
    pub otlp_grpc_listen: SocketAddr,
    /// The listener of `GET /metrics`, when not the HTTP listener.
    pub metrics_listen: Option<SocketAddr>,
    /// BYOK master key (32 bytes), if configured.
    pub master_key: Option<SecretBytes>,
    /// Earlier master keys, still accepted to unwrap data keys.
    pub previous_master_keys: Vec<SecretBytes>,
    /// Authentication mode.
    pub auth: AuthMode,
    /// Key to register at first start.
    pub bootstrap_api_key: Option<SecretString>,
    /// Additional normalized browser origins admitted in local mode.
    pub http_allowed_origins: Vec<String>,
    /// External base URL (no trailing slash).
    pub public_url: Option<Url>,
    /// Attachment URL signing key (32 bytes); set in the `all` and `api`
    /// roles.
    pub url_signing_key: Option<SecretBytes>,
    /// Apply migrations at startup.
    pub migrate_on_startup: bool,
    /// LangSmith ingest (used by the `all` and `ingest` roles).
    pub ingest: IngestConfig,
    /// How long a graceful shutdown may take.
    pub shutdown_timeout: Duration,
    /// Memory of the API's payload reads (`ORRERY_API_READ_BUFFER_BYTES`).
    pub api_read_buffer_bytes: usize,
    /// Retention of terminal-job detail.
    pub job_retention: Duration,
    /// When a record's redacted values are scrubbed from the archive.
    pub archive_scrub_after: Duration,
    /// Whether this process compacts job detail (ADR 0033: off until its
    /// gates pass; false is an operator hold).
    pub job_compaction_enabled: bool,
    /// The LLM proxy's egress allowlist.
    pub llm_allowed_hosts: Vec<String>,
    /// The LLM proxy's limits.
    pub llm: orrery_llm::LlmConfig,
    /// The command of the supervised worker (the `all` role).
    pub worker_command: Option<String>,
}

/// Every problem found in the settings. Messages name the setting, never
/// its value.
#[derive(Debug, PartialEq, Eq)]
pub struct ConfigError {
    /// One message per problem.
    pub problems: Vec<String>,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid configuration:")?;
        for problem in &self.problems {
            write!(f, "\n  - {problem}")?;
        }
        Ok(())
    }
}

impl std::error::Error for ConfigError {}

/// Collects problems while validating.
#[derive(Default)]
struct Problems(Vec<String>);

impl Problems {
    fn add(&mut self, message: impl Into<String>) {
        self.0.push(message.into());
    }

    fn check<T, E>(&mut self, result: Result<T, E>, message: &str) -> Option<T> {
        result.map_err(|_| self.add(message)).ok()
    }
}

/// Decodes a base64 (standard or URL-safe) 256-bit key.
fn decode_key(text: &str) -> Option<SecretBytes> {
    let text = text.trim();
    let bytes = STANDARD
        .decode(text)
        .or_else(|_| URL_SAFE_NO_PAD.decode(text))
        .ok()?;
    (bytes.len() == 32).then(|| SecretBytes::new(bytes))
}

/// 32 random bytes from the operating system.
fn random_key() -> Result<SecretBytes, String> {
    let mut bytes = vec![0_u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|_| "the system random number generator failed".to_owned())?;
    Ok(SecretBytes::new(bytes))
}

impl Settings {
    /// Validates the settings into a [`Config`].
    #[allow(clippy::too_many_lines)] // Collect every configuration problem before returning.
    pub fn resolve(self) -> Result<Config, ConfigError> {
        let mut problems = Problems::default();

        let clickhouse_url = problems.check(
            parse_http_url(&self.clickhouse_url),
            "ORRERY_CLICKHOUSE_URL must be an http:// or https:// URL without credentials, query or fragment",
        );
        if orrery_storage::migrations::validate_database_name(&self.clickhouse_database).is_err() {
            problems.add(
                "ORRERY_CLICKHOUSE_DATABASE must be ASCII letters, digits and underscores, not starting with a digit",
            );
        }
        let reads = self.read_limits(&mut problems);
        if self.clickhouse_query_timeout_ms < 1_000 {
            problems.add("ORRERY_CLICKHOUSE_QUERY_TIMEOUT_MS must be at least 1000");
        }
        let postgres_ok = Url::parse(self.database_url.expose()).is_ok_and(|url| {
            matches!(url.scheme(), "postgres" | "postgresql") && url.host_str().is_some()
        });
        if !postgres_ok {
            problems.add("ORRERY_DATABASE_URL must be a postgres:// or postgresql:// URL");
        }
        if !(1..=1_000).contains(&self.database_max_connections) {
            problems.add("ORRERY_DATABASE_MAX_CONNECTIONS must be between 1 and 1000");
        }
        if !(1..=1_000).contains(&self.database_feedback_lock_connections) {
            problems.add("ORRERY_DATABASE_FEEDBACK_LOCK_CONNECTIONS must be between 1 and 1000");
        }
        let writer = self.writer_config(&mut problems);
        let ingest = self.ingest_config(&mut problems);
        self.check_process_limits(&mut problems);
        let blob_url = problems.check(
            parse_blob_url(&self.blob_url),
            "ORRERY_BLOB_URL must be file://<path> or s3://<bucket>[/<prefix>]",
        );
        let (master_key, previous_master_keys) = self.master_keys(&mut problems);
        let worker_command = self.worker_command(&mut problems);
        let llm = self.llm_config(&mut problems);

        let auth = self.auth_mode(&mut problems);
        let url_signing_key = self.resolve_url_signing_key(&mut problems);
        if let Some(key) = &self.bootstrap_api_key
            && ApiKey::parse(key).is_err()
        {
            problems.add("ORRERY_BOOTSTRAP_API_KEY must be an orr_<12 base32 characters>_<base64url secret> key");
        }
        let public_url = match &self.public_url {
            Some(url) => problems.check(
                parse_http_url(url).map(|mut url| {
                    let path = url.path().trim_end_matches('/').to_owned();
                    url.set_path(&path);
                    url
                }),
                "ORRERY_PUBLIC_URL must be an http:// or https:// URL without credentials, query or fragment",
            ),
            None => None,
        };

        let http_allowed_origins = self.http_allowed_origins.iter().filter_map(|value| {
            problems.check(crate::admission::origin(value).ok_or(()),
                "ORRERY_HTTP_ALLOWED_ORIGINS must contain HTTP(S) origins without credentials, paths, queries or fragments")
        }).collect();

        if !problems.0.is_empty() {
            return Err(ConfigError {
                problems: problems.0,
            });
        }
        // Every value below was checked above.
        let (Some(clickhouse_url), Some(blob_url)) = (clickhouse_url, blob_url) else {
            return Err(ConfigError {
                problems: vec!["internal error while validating the configuration".to_owned()],
            });
        };
        Ok(Config {
            role: self.role,
            listen: self.listen,
            clickhouse: ClickHouseConfig {
                url: clickhouse_url.as_str().trim_end_matches('/').to_owned(),
                user: self.clickhouse_user,
                password: self.clickhouse_password,
                database: self.clickhouse_database,
                query_timeout: Duration::from_millis(self.clickhouse_query_timeout_ms),
                reads,
                writer,
            },
            postgres: PostgresConfig {
                url: self.database_url,
                max_connections: self.database_max_connections,
                acquire_timeout: Duration::from_secs(10),
            },
            feedback_lock_connections: self.database_feedback_lock_connections,
            blob_url,
            otlp_grpc_listen: self.otlp_grpc_listen,
            metrics_listen: self.metrics_listen,
            master_key,
            previous_master_keys,
            auth,
            bootstrap_api_key: self.bootstrap_api_key,
            public_url,
            http_allowed_origins,
            url_signing_key,
            migrate_on_startup: self.migrate.unwrap_or(self.role == Role::All),
            ingest,
            shutdown_timeout: Duration::from_millis(self.shutdown_timeout_ms),
            api_read_buffer_bytes: self.api_read_buffer_bytes,
            job_retention: Duration::from_secs(u64::from(self.job_retention_days) * 86400),
            archive_scrub_after: Duration::from_secs(
                u64::from(self.archive_scrub_after_days) * 86400,
            ),
            job_compaction_enabled: self.job_compaction_enabled,
            llm_allowed_hosts: self.llm_allowed_hosts,
            llm,
            worker_command,
        })
    }
}

impl Settings {
    /// The command of the worker the `all` role supervises (none when
    /// blank); split roles never start workers.
    fn worker_command(&self, problems: &mut Problems) -> Option<String> {
        let command = self
            .worker_command
            .clone()
            .filter(|command| !command.trim().is_empty())?;
        if self.role != Role::All {
            problems.add(
                "ORRERY_WORKER_COMMAND is only used in the all role (split roles never start workers)",
            );
        }
        Some(command)
    }

    /// The LLM proxy's allowlist and limits.
    fn llm_config(&self, problems: &mut Problems) -> orrery_llm::LlmConfig {
        if orrery_llm::EgressPolicy::new(&self.llm_allowed_hosts, false).is_err() {
            problems.add(
                "ORRERY_LLM_ALLOWED_HOSTS must be host names, IP addresses or CIDR networks, separated by commas",
            );
        }
        if !(100..=60_000).contains(&self.llm_connect_timeout_ms) {
            problems.add("ORRERY_LLM_CONNECT_TIMEOUT_MS must be between 100 and 60000");
        }
        if !(1_000..=600_000).contains(&self.llm_timeout_ms) {
            problems.add("ORRERY_LLM_TIMEOUT_MS must be between 1000 and 600000");
        }
        if !(64 * 1024..=64 * 1024 * 1024).contains(&self.llm_max_response_bytes) {
            problems.add("ORRERY_LLM_MAX_RESPONSE_BYTES must be between 65536 and 67108864");
        }
        orrery_llm::LlmConfig {
            connect_timeout: Duration::from_millis(self.llm_connect_timeout_ms),
            timeout: Duration::from_millis(self.llm_timeout_ms),
            max_response_bytes: self.llm_max_response_bytes,
        }
    }

    /// The master key and the earlier ones.
    fn master_keys(&self, problems: &mut Problems) -> (Option<SecretBytes>, Vec<SecretBytes>) {
        let master_key = match &self.master_key {
            Some(key) => problems.check(
                decode_key(key.expose()).ok_or(()),
                "ORRERY_MASTER_KEY must be 32 bytes in base64",
            ),
            None => None,
        };
        let previous = self.previous_master_keys(problems);
        if !previous.is_empty() && self.master_key.is_none() {
            problems.add("ORRERY_PREVIOUS_MASTER_KEYS needs ORRERY_MASTER_KEY");
        }
        (master_key, previous)
    }

    /// The earlier master keys: comma-separated base64 256-bit keys.
    fn previous_master_keys(&self, problems: &mut Problems) -> Vec<SecretBytes> {
        let Some(keys) = &self.previous_master_keys else {
            return Vec::new();
        };
        let decoded: Option<Vec<SecretBytes>> = keys
            .expose()
            .split(',')
            .filter(|key| !key.trim().is_empty())
            .map(decode_key)
            .collect();
        problems
            .check(
                decoded.ok_or(()),
                "ORRERY_PREVIOUS_MASTER_KEYS must be 32-byte keys in base64, separated by commas",
            )
            .unwrap_or_default()
    }

    /// The limits of the process as a whole: its API reads' memory and
    /// its shutdown time.
    fn check_process_limits(&self, problems: &mut Problems) {
        if self.api_read_buffer_bytes < 64 * 1024 * 1024 {
            problems.add("ORRERY_API_READ_BUFFER_BYTES must be at least 67108864");
        }
        if !(1_000..=600_000).contains(&self.shutdown_timeout_ms) {
            problems.add("ORRERY_SHUTDOWN_TIMEOUT_MS must be between 1000 and 600000");
        }
    }

    /// The limits of ClickHouse reads.
    fn read_limits(&self, problems: &mut Problems) -> ReadLimits {
        if !(1..=300_000).contains(&self.trace_read_timeout_ms) {
            problems.add("ORRERY_TRACE_READ_TIMEOUT_MS must be between 1 and 300000");
        }
        if !(1..=300_000).contains(&self.trace_heavy_read_timeout_ms) {
            problems.add("ORRERY_TRACE_HEAVY_READ_TIMEOUT_MS must be between 1 and 300000");
        }
        if self.clickhouse_max_query_memory_bytes < 64 * 1024 * 1024 {
            problems.add("ORRERY_CLICKHOUSE_MAX_QUERY_MEMORY_BYTES must be at least 67108864");
        }
        if !(1..=256).contains(&self.clickhouse_heavy_reads) {
            problems.add("ORRERY_CLICKHOUSE_HEAVY_READS must be between 1 and 256");
        }
        if self.clickhouse_heavy_read_queue > 4096 {
            problems.add("ORRERY_CLICKHOUSE_HEAVY_READ_QUEUE must be between 0 and 4096");
        }
        if self.clickhouse_heavy_read_priority > 1000 {
            problems.add("ORRERY_CLICKHOUSE_HEAVY_READ_PRIORITY must be between 0 and 1000");
        }
        if self.parent_settle_seconds > 86_400 {
            problems.add("ORRERY_PARENT_SETTLE_SECONDS must be between 0 and 86400");
        }
        if self.clickhouse_heavy_read_threads > 1024 {
            problems.add("ORRERY_CLICKHOUSE_HEAVY_READ_THREADS must be between 0 and 1024");
        }
        ReadLimits {
            deadline: Duration::from_millis(self.trace_read_timeout_ms),
            aggregate_deadline: Duration::from_millis(self.trace_heavy_read_timeout_ms),
            max_query_memory: self.clickhouse_max_query_memory_bytes,
            heavy_concurrency: self.clickhouse_heavy_reads,
            heavy_queue: self.clickhouse_heavy_read_queue,
            heavy_threads: self.clickhouse_heavy_read_threads,
            heavy_priority: self.clickhouse_heavy_read_priority,
            parent_settle: Duration::from_secs(self.parent_settle_seconds),
            ..ReadLimits::default()
        }
    }

    /// The storage writer's tuning.
    fn writer_config(&self, problems: &mut Problems) -> WriterConfig {
        if self.writer_max_batch_rows == 0 {
            problems.add("ORRERY_WRITER_MAX_BATCH_ROWS must be at least 1");
        }
        if self.writer_max_batch_bytes < 1024 {
            problems.add("ORRERY_WRITER_MAX_BATCH_BYTES must be at least 1024");
        }
        if !(1..=60_000).contains(&self.writer_flush_interval_ms) {
            problems.add("ORRERY_WRITER_FLUSH_INTERVAL_MS must be between 1 and 60000");
        }
        if self.writer_buffer_bytes < self.writer_max_batch_bytes {
            problems
                .add("ORRERY_WRITER_BUFFER_BYTES must be at least ORRERY_WRITER_MAX_BATCH_BYTES");
        }
        if !(1..=64).contains(&self.writer_concurrency) {
            problems.add("ORRERY_WRITER_CONCURRENCY must be between 1 and 64");
        }
        WriterConfig {
            max_batch_rows: self.writer_max_batch_rows,
            max_batch_bytes: self.writer_max_batch_bytes,
            flush_interval: Duration::from_millis(self.writer_flush_interval_ms),
            buffer_bytes: self.writer_buffer_bytes,
            max_concurrent_inserts: self.writer_concurrency,
            ..WriterConfig::default()
        }
    }

    /// LangSmith ingest's limits and caches.
    fn ingest_config(&self, problems: &mut Problems) -> IngestConfig {
        const MIB: usize = 1024 * 1024;
        if !(MIB..=1024 * MIB).contains(&self.ingest_max_body_bytes) {
            problems.add("ORRERY_INGEST_MAX_BODY_BYTES must be between 1 MiB and 1 GiB");
        }
        if self.ingest_max_decoded_bytes < self.ingest_max_body_bytes
            || self.ingest_max_decoded_bytes > 4096 * MIB
        {
            problems.add(
                "ORRERY_INGEST_MAX_DECODED_BYTES must be at least ORRERY_INGEST_MAX_BODY_BYTES and at most 4 GiB",
            );
        }
        if !(1..=10_000_000).contains(&self.ingest_max_operations) {
            problems.add("ORRERY_INGEST_MAX_OPERATIONS must be between 1 and 10000000");
        }
        // A request holds its raw body, its decoded body and what that
        // decodes into: as much again, and its operations.
        let largest = self
            .ingest_max_body_bytes
            .saturating_add(self.ingest_max_decoded_bytes.saturating_mul(2))
            .saturating_add(
                self.ingest_max_operations
                    .saturating_mul(orrery_ingest::shape::OPERATION_BYTES),
            );
        if self.ingest_buffer_bytes < largest {
            problems.add(
                "ORRERY_INGEST_BUFFER_BYTES must be at least ORRERY_INGEST_MAX_BODY_BYTES plus twice ORRERY_INGEST_MAX_DECODED_BYTES plus 3 KiB per operation of ORRERY_INGEST_MAX_OPERATIONS",
            );
        }
        if self.ingest_buffer_wait_ms > 60_000 {
            problems.add("ORRERY_INGEST_BUFFER_WAIT_MS must be at most 60000");
        }
        if !(1..=36_500).contains(&self.ingest_max_start_age_days) {
            problems.add("ORRERY_INGEST_MAX_START_AGE_DAYS must be between 1 and 36500");
        }
        if !(1..=8_760).contains(&self.ingest_max_start_ahead_hours) {
            problems.add("ORRERY_INGEST_MAX_START_AHEAD_HOURS must be between 1 and 8760");
        }
        if self.ingest_identity_cache_runs < 1_024 {
            problems.add("ORRERY_INGEST_IDENTITY_CACHE_RUNS must be at least 1024");
        }
        IngestConfig {
            body: BodyLimits {
                max_body_bytes: self.ingest_max_body_bytes,
                max_decoded_bytes: self.ingest_max_decoded_bytes,
                ..BodyLimits::default()
            },
            buffer_bytes: self.ingest_buffer_bytes,
            buffer_wait: Duration::from_millis(self.ingest_buffer_wait_ms),
            max_operations: self.ingest_max_operations,
            max_start_age: Duration::from_secs(self.ingest_max_start_age_days * 24 * 3600),
            max_start_ahead: Duration::from_secs(self.ingest_max_start_ahead_hours * 3600),
            identity_cache_runs: self.ingest_identity_cache_runs,
            ..IngestConfig::default()
        }
    }

    /// `local` by default on loopback listeners, `api-key` otherwise;
    /// `local` is refused on other listeners: the HTTP listener, and the
    /// OTLP gRPC listener in the roles that serve it.
    fn auth_mode(&self, problems: &mut Problems) -> AuthMode {
        let serves_grpc = matches!(self.role, Role::All | Role::Ingest);
        let loopback = self.listen.ip().is_loopback()
            && (!serves_grpc || self.otlp_grpc_listen.ip().is_loopback())
            && self
                .metrics_listen
                .is_none_or(|addr| addr.ip().is_loopback());
        match self.auth {
            Some(AuthMode::Local) if !loopback => {
                problems.add(
                    "ORRERY_AUTH=local is only allowed when ORRERY_LISTEN (and \
                     ORRERY_OTLP_GRPC_LISTEN in the all and ingest roles) are loopback addresses",
                );
                AuthMode::Local
            }
            Some(mode) => mode,
            None if loopback => AuthMode::Local,
            None => AuthMode::ApiKey,
        }
    }

    /// The attachment URL signing key: as given, generated in the `all`
    /// role, required in the `api` role.
    fn resolve_url_signing_key(&self, problems: &mut Problems) -> Option<SecretBytes> {
        match &self.url_signing_key {
            Some(key) => problems.check(
                decode_key(key.expose()).ok_or(()),
                "ORRERY_URL_SIGNING_KEY must be 32 bytes in base64",
            ),
            None if self.role == Role::All => random_key().map_err(|e| problems.add(e)).ok(),
            None if self.role == Role::Api => {
                problems.add(
                    "ORRERY_URL_SIGNING_KEY is required in the api role (the same in every process)",
                );
                None
            }
            None => None,
        }
    }
}

fn parse_http_url(text: &str) -> Result<Url, ()> {
    let url = Url::parse(text).map_err(|_| ())?;
    let valid = matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none();
    if valid { Ok(url) } else { Err(()) }
}

fn parse_blob_url(text: &str) -> Result<Url, ()> {
    // `file://./x` is a relative path; url treats `.` as the host, so
    // normalize it to the absolute form against the working directory.
    if let Some(relative) = text.strip_prefix("file://./") {
        let base = std::env::current_dir().map_err(|_| ())?;
        return Url::from_directory_path(base.join(relative));
    }
    let url = Url::parse(text).map_err(|_| ())?;
    let valid = match url.scheme() {
        "file" => url.host_str().is_none_or(str::is_empty) && url.path().len() > 1,
        "s3" => url.host_str().is_some_and(|bucket| !bucket.is_empty()),
        _ => false,
    };
    if valid && url.query().is_none() && url.fragment().is_none() {
        Ok(url)
    } else {
        Err(())
    }
}

impl Config {
    /// The wrapper of workspace data keys: the master key, with the
    /// previous ones for unwrapping; `None` without a master key (storing
    /// or using provider credentials is then refused).
    pub fn key_wrapper(&self) -> Option<std::sync::Arc<dyn orrery_core::crypto::KeyWrapper>> {
        use orrery_core::crypto::{LocalKeyWrapper, MasterKey};
        let current = MasterKey::new(self.master_key.as_ref()?.expose()).ok()?;
        let previous = self
            .previous_master_keys
            .iter()
            .filter_map(|key| MasterKey::new(key.expose()).ok())
            .collect();
        Some(std::sync::Arc::new(LocalKeyWrapper::new(current, previous)))
    }

    /// A summary for the startup log line, with credentials removed.
    pub fn summary(&self) -> String {
        let postgres = Url::parse(self.postgres.url.expose()).map_or_else(
            |_| "<invalid>".to_owned(),
            |url| {
                format!(
                    "{}:{}{}",
                    url.host_str().unwrap_or(""),
                    url.port().unwrap_or(5432),
                    url.path()
                )
            },
        );
        format!(
            "role={} listen={} clickhouse={}/{} postgres={} blob={} auth={} migrate={}",
            self.role,
            self.listen,
            self.clickhouse.url,
            self.clickhouse.database,
            postgres,
            self.blob_url,
            self.auth.as_str(),
            self.migrate_on_startup
        )
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;
    use crate::Cli;

    fn settings(args: &[&str]) -> Settings {
        let mut command_line = vec!["orrery"];
        command_line.extend_from_slice(args);
        Cli::try_parse_from(command_line).unwrap().settings
    }

    fn resolve(args: &[&str]) -> Result<Config, ConfigError> {
        settings(args).resolve()
    }

    fn key(byte: u8) -> String {
        STANDARD.encode([byte; 32])
    }

    #[test]
    fn local_http_origins_are_validated_and_normalized() {
        let config = resolve(&[
            "--http-allowed-origins",
            "http://localhost:4173,https://UI.example",
        ])
        .unwrap();
        assert_eq!(
            config.http_allowed_origins,
            ["http://localhost:4173", "https://ui.example"]
        );
        for invalid in [
            "null",
            "https://ui.example/path",
            "https://user@ui.example",
            "https://ui.example?x",
        ] {
            assert!(resolve(&["--http-allowed-origins", invalid]).is_err());
        }
        assert!(resolve(&["--auth", "local", "--metrics-listen", "0.0.0.0:41486"]).is_err());
    }

    #[test]
    fn trace_read_deadline_is_independent_and_bounded() {
        let config = resolve(&["--trace-read-timeout-ms", "125"]).unwrap();
        assert_eq!(config.clickhouse.reads.deadline, Duration::from_millis(125));
        assert_eq!(config.clickhouse.query_timeout, Duration::from_secs(30));
        assert_eq!(
            config.clickhouse.reads.aggregate_deadline,
            Duration::from_secs(36)
        );
        let config = resolve(&["--trace-heavy-read-timeout-ms", "60000"]).unwrap();
        assert_eq!(
            config.clickhouse.reads.aggregate_deadline,
            Duration::from_secs(60)
        );
        for invalid in ["0", "300001"] {
            assert!(resolve(&["--trace-read-timeout-ms", invalid]).is_err());
            assert!(resolve(&["--trace-heavy-read-timeout-ms", invalid]).is_err());
        }
    }

    #[test]
    fn local_defaults_resolve_in_the_all_role() {
        // Only meaningful when the environment does not override them.
        let config = resolve(&[]).unwrap();
        if std::env::var_os("ORRERY_CLICKHOUSE_URL").is_none() {
            assert_eq!(config.clickhouse.url, "http://127.0.0.1:18123");
        }
        if std::env::var_os("ORRERY_ROLE").is_none() {
            assert_eq!(config.role, Role::All);
            assert!(config.migrate_on_startup);
            // Generated per process in the all role.
            assert_eq!(config.url_signing_key.as_ref().unwrap().expose().len(), 32);
        }
        if std::env::var_os("ORRERY_AUTH").is_none() && std::env::var_os("ORRERY_LISTEN").is_none()
        {
            assert_eq!(config.auth, AuthMode::Local);
        }
        assert!(config.blob_url.as_str().starts_with("file:///"));
    }

    #[test]
    fn flags_override_and_parse() {
        let config = resolve(&[
            "--role",
            "ingest",
            "--clickhouse-url",
            "https://ch.internal:8443/",
            "--clickhouse-database",
            "traces",
            "--database-url",
            "postgresql://u:p@db:5432/meta",
            "--blob-url",
            "s3://bucket/prefix",
            "--master-key",
            &key(1),
            "--listen",
            "0.0.0.0:8484",
            "--public-url",
            "https://orrery.example.com/base/",
            "--migrate",
            "true",
        ])
        .unwrap();
        assert_eq!(config.role, Role::Ingest);
        assert_eq!(config.clickhouse.url, "https://ch.internal:8443");
        assert_eq!(config.clickhouse.database, "traces");
        assert_eq!(config.blob_url.as_str(), "s3://bucket/prefix");
        assert_eq!(config.master_key.as_ref().unwrap().expose().len(), 32);
        assert!(config.key_wrapper().is_some());
        assert!(config.previous_master_keys.is_empty());
        assert_eq!(config.auth, AuthMode::ApiKey);
        assert_eq!(config.url_signing_key, None);
        assert_eq!(
            config.public_url.unwrap().as_str(),
            "https://orrery.example.com/base"
        );
        assert!(config.migrate_on_startup);
        assert!(!resolve(&["--role", "worker"]).unwrap().migrate_on_startup);
        let tuned = resolve(&[
            "--writer-flush-interval-ms",
            "50",
            "--writer-concurrency",
            "8",
        ])
        .unwrap()
        .clickhouse
        .writer;
        assert_eq!(tuned.flush_interval, Duration::from_millis(50));
        assert_eq!(tuned.max_concurrent_inserts, 8);
        let ingest = resolve(&[
            "--ingest-max-body-bytes",
            "2097152",
            "--ingest-max-start-age-days",
            "30",
            "--ingest-buffer-wait-ms",
            "100",
        ])
        .unwrap()
        .ingest;
        assert_eq!(ingest.body.max_body_bytes, 2 * 1024 * 1024);
        assert_eq!(ingest.max_start_age, Duration::from_secs(30 * 86_400));
        assert_eq!(ingest.buffer_wait, Duration::from_millis(100));
    }

    #[test]
    fn job_retention_requires_explicit_rollout_activation_and_bounded_days() {
        let config = resolve(&[]).unwrap();
        assert_eq!(config.job_retention, Duration::from_secs(30 * 86400));
        assert!(!config.job_compaction_enabled);
        let config = resolve(&[
            "--job-retention-days",
            "90",
            "--job-compaction-enabled",
            "true",
        ])
        .unwrap();
        assert_eq!(config.job_retention, Duration::from_secs(90 * 86400));
        assert!(config.job_compaction_enabled);
        for days in ["0", "36501"] {
            assert!(Cli::try_parse_from(["orrery", "--job-retention-days", days]).is_err());
        }
    }

    #[test]
    fn logs_and_metrics_are_configurable() {
        if std::env::var_os("ORRERY_METRICS_LISTEN").is_none() {
            assert_eq!(resolve(&[]).unwrap().metrics_listen, None);
        }
        if std::env::var_os("ORRERY_LOG_FORMAT").is_none() {
            assert_eq!(settings(&[]).log_format, LogFormat::Text);
        }
        let config = resolve(&["--metrics-listen", "127.0.0.1:9464"]).unwrap();
        assert_eq!(
            config.metrics_listen,
            Some("127.0.0.1:9464".parse().unwrap())
        );
        assert_eq!(
            settings(&["--log-format", "json"]).log_format,
            LogFormat::Json
        );
        assert!(Cli::try_parse_from(["orrery", "--log-format", "logfmt"]).is_err());
    }

    #[test]
    fn local_mode_needs_loopback_listeners() {
        let open_grpc = ["--otlp-grpc-listen", "0.0.0.0:4317"];
        // A public gRPC listener turns the default to API keys...
        assert_eq!(resolve(&open_grpc).unwrap().auth, AuthMode::ApiKey);
        // ...and refuses local mode, except in roles without gRPC.
        let mut local = open_grpc.to_vec();
        local.extend(["--auth", "local"]);
        let err = resolve(&local).unwrap_err();
        assert!(err.to_string().contains("ORRERY_OTLP_GRPC_LISTEN"), "{err}");
        local.extend(["--role", "worker"]);
        assert_eq!(resolve(&local).unwrap().auth, AuthMode::Local);
    }

    #[test]
    fn ingest_limits_must_fit_the_buffer() {
        if std::env::vars().any(|(name, _)| name.starts_with("ORRERY_INGEST_")) {
            return;
        }
        let defaults = resolve(&[]).unwrap().ingest;
        assert_eq!(defaults, IngestConfig::default());
        let err = resolve(&[
            "--ingest-buffer-bytes",
            "1048576",
            "--ingest-max-decoded-bytes",
            "1024",
            "--ingest-max-start-ahead-hours",
            "0",
            "--ingest-identity-cache-runs",
            "1",
            "--ingest-max-operations",
            "0",
        ])
        .unwrap_err();
        let message = err.to_string();
        for setting in [
            "ORRERY_INGEST_BUFFER_BYTES",
            "ORRERY_INGEST_MAX_DECODED_BYTES",
            "ORRERY_INGEST_MAX_START_AHEAD_HOURS",
            "ORRERY_INGEST_IDENTITY_CACHE_RUNS",
            "ORRERY_INGEST_MAX_OPERATIONS",
        ] {
            assert!(
                message.contains(setting),
                "{setting} missing from {message}"
            );
        }
    }

    #[test]
    fn the_buffer_must_hold_the_largest_requests_operations() {
        if std::env::vars().any(|(name, _)| name.starts_with("ORRERY_INGEST_")) {
            return;
        }
        // The defaults fit: 64 MiB + 2 x 256 MiB + 100,000 x 3 KiB.
        assert_eq!(resolve(&[]).unwrap().ingest.max_operations, 100_000);
        let err = resolve(&["--ingest-max-operations", "1000000"]).unwrap_err();
        assert!(
            err.to_string().contains("ORRERY_INGEST_BUFFER_BYTES"),
            "{err}"
        );
    }

    #[test]
    fn every_problem_is_reported_without_values() {
        let err = resolve(&[
            "--clickhouse-url",
            "http://user:hunter2@ch:8123",
            "--clickhouse-database",
            "a-b",
            "--database-url",
            "mysql://u:hunter2@db/x",
            "--blob-url",
            "ftp://x",
            "--master-key",
            "hunter2",
            "--previous-master-keys",
            "hunter2,x",
            "--listen",
            "0.0.0.0:8484",
            "--auth",
            "local",
            "--bootstrap-api-key",
            "orr_hunter2",
            "--url-signing-key",
            "hunter2",
            "--public-url",
            "ftp://x",
            "--clickhouse-query-timeout-ms",
            "5",
            "--database-max-connections",
            "0",
            "--writer-flush-interval-ms",
            "0",
            "--writer-concurrency",
            "0",
        ])
        .unwrap_err();
        let message = err.to_string();
        assert_eq!(err.problems.len(), 14, "{message}");
        assert!(!message.contains("hunter2"), "{message}");
        for setting in [
            "ORRERY_CLICKHOUSE_URL",
            "ORRERY_CLICKHOUSE_DATABASE",
            "ORRERY_DATABASE_URL",
            "ORRERY_BLOB_URL",
            "ORRERY_MASTER_KEY",
            "ORRERY_PREVIOUS_MASTER_KEYS",
            "ORRERY_AUTH",
            "ORRERY_BOOTSTRAP_API_KEY",
            "ORRERY_URL_SIGNING_KEY",
            "ORRERY_PUBLIC_URL",
            "ORRERY_CLICKHOUSE_QUERY_TIMEOUT_MS",
            "ORRERY_DATABASE_MAX_CONNECTIONS",
            "ORRERY_WRITER_FLUSH_INTERVAL_MS",
            "ORRERY_WRITER_CONCURRENCY",
        ] {
            assert!(
                message.contains(setting),
                "{setting} missing from {message}"
            );
        }
    }

    #[test]
    fn only_the_all_role_runs_a_worker() {
        let config = resolve(&["--worker-command", "orrery-worker"]).unwrap();
        assert_eq!(config.worker_command.as_deref(), Some("orrery-worker"));
        assert_eq!(
            resolve(&["--worker-command", " "]).unwrap().worker_command,
            None
        );
        let err = resolve(&["--role", "worker", "--worker-command", "orrery-worker"]).unwrap_err();
        assert!(err.to_string().contains("ORRERY_WORKER_COMMAND"), "{err}");
    }

    #[test]
    fn the_api_role_needs_shared_secrets() {
        let err = resolve(&["--role", "api"]).unwrap_err();
        assert_eq!(err.problems.len(), 1, "{err}");
        let config = resolve(&[
            "--role",
            "api",
            "--url-signing-key",
            &URL_SAFE_NO_PAD.encode([2_u8; 32]),
        ])
        .unwrap();
        assert_eq!(config.url_signing_key.unwrap().expose(), &vec![2_u8; 32]);
    }

    #[test]
    fn secrets_never_appear_in_debug_output_or_the_summary() {
        let bootstrap = format!("orr_abcdefgh2345_{}", URL_SAFE_NO_PAD.encode([3_u8; 32]));
        let parsed = settings(&[
            "--clickhouse-password",
            "hunter2",
            "--database-url",
            "postgres://u:hunter2@db/x",
            "--bootstrap-api-key",
            &bootstrap,
        ]);
        assert!(!format!("{parsed:?}").contains("hunter2"));
        let config = parsed.resolve().unwrap();
        let debug = format!("{config:?}");
        assert!(!debug.contains("hunter2"), "{debug}");
        assert!(!debug.contains(&bootstrap), "{debug}");
        let summary = config.summary();
        assert!(summary.contains("postgres=db:5432/x"), "{summary}");
        assert!(!summary.contains("hunter2"), "{summary}");
    }

    #[test]
    fn previous_master_keys_need_a_current_one() {
        let rotating = resolve(&[
            "--master-key",
            &key(2),
            "--previous-master-keys",
            &format!("{},{}", key(1), key(3)),
        ])
        .unwrap();
        assert_eq!(rotating.previous_master_keys.len(), 2);
        let wrapper = rotating.key_wrapper().unwrap();
        let current = orrery_core::crypto::MasterKey::new(&[2; 32]).unwrap();
        assert_eq!(wrapper.current_key_id(), current.id());
        if std::env::var_os("ORRERY_MASTER_KEY").is_none() {
            let err = resolve(&["--previous-master-keys", &key(1)]).unwrap_err();
            assert!(err.to_string().contains("needs ORRERY_MASTER_KEY"), "{err}");
            assert!(resolve(&[]).unwrap().key_wrapper().is_none());
        }
    }

    #[test]
    fn the_llm_proxy_is_configurable() {
        if std::env::vars().any(|(name, _)| name.starts_with("ORRERY_LLM_")) {
            return;
        }
        let defaults = resolve(&[]).unwrap();
        assert_eq!(defaults.llm, orrery_llm::LlmConfig::default());
        assert!(defaults.llm_allowed_hosts.is_empty());
        let tuned = resolve(&[
            "--llm-allowed-hosts",
            "gateway.internal,10.0.0.0/8",
            "--llm-timeout-ms",
            "5000",
        ])
        .unwrap();
        assert_eq!(tuned.llm_allowed_hosts, ["gateway.internal", "10.0.0.0/8"]);
        assert_eq!(tuned.llm.timeout, Duration::from_secs(5));
        let err = resolve(&[
            "--llm-allowed-hosts",
            "bad host",
            "--llm-connect-timeout-ms",
            "1",
            "--llm-max-response-bytes",
            "1",
        ])
        .unwrap_err();
        assert_eq!(err.problems.len(), 3, "{err}");
    }

    #[test]
    fn help_hides_secret_defaults() {
        use clap::CommandFactory as _;
        let help = Cli::command().render_long_help().to_string();
        assert!(!help.contains("orrery-dev"), "{help}");
    }
}
