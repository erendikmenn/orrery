//! Metadata store.
//!
//! Organizations, workspaces, projects, API keys, feedback configs,
//! datasets and their versioned examples, evaluators and their revisions,
//! evaluator rules (and the leadership locks of the rule scheduler and the job
//! compactor), the experiments
//! of orrery's runner, annotation queues, the edited steps agents are replayed
//! from and provider credentials, stored in Postgres with versioned
//! migrations. The job queue's tables live in the
//! same migration sequence (`orrery-queue` owns the queue logic, not its
//! DDL), so one ordered history describes the whole Postgres schema.
//!
//! [`MetaStore`] holds the connection pool and hands out one repository per
//! table group. Every tenant-owned read and write takes a
//! [`WorkspaceScope`](orrery_core::ids::WorkspaceScope), so a query that is
//! not scoped to a workspace does not compile; only the tenancy lookups
//! that authentication and the admin commands need are unscoped.
//!
//! **Queries are checked at run time, not at compile time.** sqlx's
//! `query!` macros would need a database (or committed offline query data
//! regenerated with `sqlx-cli` after every query or migration change) to
//! build, and `just check` and CI's check job run without containers.
//! Every statement here is instead executed by the integration tests
//! against the real schema (`tests/`), which also covers what compile-time
//! checks cannot: constraints, triggers and row-level semantics. SQL text
//! is always a `&'static str` (sqlx 0.9 refuses other strings without an
//! explicit `AssertSqlSafe`), and every value is a bind parameter.

mod agent_replays;
pub mod annotations;
mod api_keys;
mod bootstrap;
mod credentials;
pub mod cursor;
mod datasets;
mod deletions;
mod error;
mod evaluators;
mod examples;
mod feedback_configs;
mod feedback_locks;
mod json;
mod leader;
mod model_prices;
pub mod notify;
mod projects;
mod redaction;
mod rows;
mod rules;
mod runners;
mod store;
mod tenancy;
#[cfg(feature = "testing")]
pub mod testing;
mod worker_tokens;

pub use agent_replays::{AgentReplay, AgentReplays, EditedField, NewAgentReplay};
pub use annotations::{
    AnnotationItem, AnnotationQueue, AnnotationQueues, ItemCounts, ItemFilter, ItemTarget,
    QueueFilter, QueueSettings, RubricItem,
};
pub use api_keys::{
    API_KEY_PREFIX_CONSTRAINT, ApiKeyRecord, ApiKeyRole, ApiKeys, CreatedApiKey, KeyRejection,
    StoredApiKey,
};
pub use bootstrap::{
    BOOTSTRAP_KEY_NAME, BOOTSTRAP_TENANT_NAME, BootstrappedTenant, KeyBootstrap, LocalTenant,
};
pub use credentials::{
    CREDENTIAL_BLOCKERS, CREDENTIAL_IN_USE_CONSTRAINT, CREDENTIAL_NAME_CONSTRAINT,
    CREDENTIAL_PINNED_IN_USE_CONSTRAINT, CREDENTIAL_TARGET_IN_USE_CONSTRAINT, CredentialUpdate,
    NewCredential, ProviderCredential, ProviderCredentials, RewrapReport, SHREDDED_KEY_ID,
    UsableCredential,
};
pub use datasets::{
    DATASET_NAME_CONSTRAINT, Dataset, DatasetFilter, DatasetSummary, DatasetUpdate, DatasetVersion,
    Datasets, NewDataset, ResolvedVersion,
};
pub use deletions::{ArchiveScrub, TraceDeletion, TraceDeletions};
pub use error::MetaError;
pub use evaluators::{
    EVALUATOR_CREDENTIAL_CONSTRAINT, EVALUATOR_NAME_CONSTRAINT, Evaluator, EvaluatorRevision,
    EvaluatorWrite, Evaluators,
};
pub use examples::{
    DatasetWrite, Example, ExampleChange, ExampleFilter, ExamplePaging, ExamplePreview,
    ExampleUpdate, ExampleValue, Examples, KeptAttachments, MAX_EXAMPLE_LOOKUP,
    MAX_EXAMPLES_PER_WRITE, NewExample, WriteError, WriteRejection, WrittenVersion,
};
pub use feedback_configs::{
    FEEDBACK_CONFIG_IN_USE_CONSTRAINT, FeedbackConfigFilter, FeedbackConfigs,
    MAX_FEEDBACK_CONFIGS_PAGE, StoredFeedbackConfig,
};
pub use feedback_locks::lock_feedback_with;
pub use leader::{ARCHIVE_SCRUB_LOCK, JOB_COMPACTOR_LOCK, LeaderLock, RULE_SCHEDULER_LOCK};
pub use model_prices::{
    MAX_WORKSPACE_PRICES, ModelPrices, NewModelPrice, PriceTableVersion, WORKSPACE_PRICE_LIMIT,
};
pub use notify::{CACHE_CHANNEL, JOBS_CHANNEL, Notice, Notifications};
pub use projects::{
    DATASET_VERSION_KEY, DEFAULT_PROJECT_NAME, ENDED_AT_KEY, ExperimentDataset, NameState,
    NewProject, PROGRESS_KEY, PROJECT_DATASET_CONSTRAINT, PROJECT_DATASET_VERSION_CONSTRAINT,
    PROJECT_ID_CONSTRAINT, PROJECT_NAME_CONSTRAINT, Project, ProjectFilter, ProjectKind,
    ProjectUpdate, Projects,
};
pub use redaction::{RedactionPolicies, StoredRedactionPolicy};
pub use rules::{
    Backfill, BackfillStatus, EvaluatorRules, RULE_DATASET_CONSTRAINT, RULE_EVALUATOR_CONSTRAINT,
    RULE_PROJECT_CONSTRAINT, Rule, RuleFilter, RuleWrite, ScanPass,
};
pub use runners::{DueRunner, ExperimentRunners, NewRunner, Runner};
pub use store::{DEFAULT_FEEDBACK_LOCK_CONNECTIONS, MetaStore, PoolStats};

/// A transaction of the metadata store: the crates above open one on
/// [`MetaStore::pool`] and pass it to the `_with` functions of this crate
/// and `orrery-queue`, so their statements commit together.
pub type Transaction<'c> = sqlx::Transaction<'c, sqlx::Postgres>;
pub use tenancy::{
    Organization, Organizations, WORKSPACE_NAME_CONSTRAINT, WORKSPACE_ORGANIZATION_CONSTRAINT,
    Workspace, Workspaces,
};
pub use worker_tokens::{
    CreatedWorkerToken, StoredWorkerToken, WORKER_TOKEN_PREFIX_CONSTRAINT, WorkerTokenRecord,
    WorkerTokens,
};

use std::str::FromStr as _;
use std::time::Duration;

use orrery_core::secret::SecretString;
use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions};

/// The Postgres schema migrations in `crates/orrery-meta/migrations/`,
/// embedded at compile time. Apply them with [`migrate`].
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// How to reach Postgres.
#[derive(Clone, Debug)]
pub struct PostgresConfig {
    /// Connection URL (`postgres://user:password@host:port/database`); a
    /// secret because it may hold the password.
    pub url: SecretString,
    /// Pool size.
    pub max_connections: u32,
    /// How long to wait for a free or new connection.
    pub acquire_timeout: Duration,
}

/// Opens a connection pool and checks that the database answers.
pub async fn connect(config: &PostgresConfig) -> Result<PgPool, MetaError> {
    let url = config.url.expose();
    if !(url.starts_with("postgres://") || url.starts_with("postgresql://")) {
        return Err(MetaError::InvalidUrl);
    }
    let options = PgConnectOptions::from_str(url).map_err(|_| MetaError::InvalidUrl)?;
    let pool = PgPoolOptions::new()
        .max_connections(config.max_connections)
        .acquire_timeout(config.acquire_timeout)
        .connect_with(options)
        .await?;
    Ok(pool)
}

/// The session-level advisory lock that lets one process of a deployment
/// migrate its stores at a time. ClickHouse has neither transactions nor
/// locks, so processes that started together each applied and recorded its
/// migrations (AC CFG-019); sqlx's own lock covers only the Postgres sequence.
const SCHEMA_LOCK: i64 = 0x6f72_7265_7279_0001;

/// A Postgres session holding the schema migration lock. Releasing it, or
/// dropping it (the session closes), lets the next process migrate.
#[derive(Debug)]
pub struct SchemaLock(sqlx::PgConnection);

/// How often a process that waits for the schema migration lock asks again.
const SCHEMA_LOCK_POLL: Duration = Duration::from_millis(200);

/// How often a process that waits for the schema migration lock says so.
const SCHEMA_LOCK_LOG_EVERY: Duration = Duration::from_secs(10);

/// Waits for the schema migration lock of the deployment `config` names,
/// on a session of its own (no pool connection is held).
///
/// Startup fails fast when Postgres does not answer (AC CFG-009): opening
/// the session and every request on it get `config.acquire_timeout`, the
/// deadline a pool connection has. While another process holds the lock,
/// that is, while it migrates, this one keeps asking, and logs that it waits.
pub async fn lock_schema(config: &PostgresConfig) -> Result<SchemaLock, MetaError> {
    use sqlx::Connection as _;

    let url = config.url.expose();
    if !(url.starts_with("postgres://") || url.starts_with("postgresql://")) {
        return Err(MetaError::InvalidUrl);
    }
    let options = PgConnectOptions::from_str(url).map_err(|_| MetaError::InvalidUrl)?;
    let deadline = config.acquire_timeout;
    let mut session = within(deadline, sqlx::PgConnection::connect_with(&options)).await?;
    let started = tokio::time::Instant::now();
    let mut next_log = started + SCHEMA_LOCK_LOG_EVERY;
    loop {
        let locked: bool = within(
            deadline,
            sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
                .bind(SCHEMA_LOCK)
                .fetch_one(&mut session),
        )
        .await?;
        if locked {
            return Ok(SchemaLock(session));
        }
        let now = tokio::time::Instant::now();
        if now >= next_log {
            tracing::info!(
                waited_secs = now.duration_since(started).as_secs(),
                "waiting for another process to finish migrating this deployment's stores"
            );
            next_log = now + SCHEMA_LOCK_LOG_EVERY;
        }
        tokio::time::sleep(SCHEMA_LOCK_POLL).await;
    }
}

/// `request`'s result, or [`MetaError::Unavailable`] when Postgres has not
/// answered it within `deadline`.
async fn within<T>(
    deadline: Duration,
    request: impl Future<Output = Result<T, sqlx::Error>>,
) -> Result<T, MetaError> {
    match tokio::time::timeout(deadline, request).await {
        Ok(result) => Ok(result?),
        Err(_) => Err(MetaError::Unavailable(sqlx::Error::Io(
            std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!("Postgres did not answer within {deadline:?}"),
            ),
        ))),
    }
}

impl SchemaLock {
    /// Releases the lock by closing its session; `deadline` bounds the
    /// goodbye to a Postgres that stopped answering (its session ends with
    /// the connection either way).
    pub async fn release(self, deadline: Duration) -> Result<(), MetaError> {
        use sqlx::Connection as _;

        within(deadline, self.0.close()).await
    }
}

/// Migrations a database may record under an earlier version: `(recorded,
/// current)`. The merge of the decisions campaign (5f27573e) moved main's
/// migration 25, which scans a rule's ties again, to 37, behind the
/// campaign's own 25 to 36. A database that main migrated from 2c71629e to
/// 1dc63e75 records it as 25, and sqlx refuses that as an edited migration.
pub const RENUMBERED_MIGRATIONS: &[(i64, i64)] = &[(25, 37)];

/// Applies every pending migration of [`MIGRATOR`]. Concurrent callers are
/// serialized by sqlx's advisory lock, so every process of a deployment
/// may call it at startup.
///
/// A migration recorded under the version it had before a renumbering
/// ([`RENUMBERED_MIGRATIONS`]) is first moved to its current version, but
/// only when its recorded checksum is that of the current migration: then
/// it is the same SQL, already applied, and the versions it was moved behind
/// are applied after it.
pub async fn migrate(pool: &PgPool) -> Result<(), MetaError> {
    adopt_renumbered_migrations(pool).await?;
    MIGRATOR.run(pool).await?;
    Ok(())
}

async fn adopt_renumbered_migrations(pool: &PgPool) -> Result<(), MetaError> {
    let recorded: bool = sqlx::query_scalar("SELECT to_regclass('_sqlx_migrations') IS NOT NULL")
        .fetch_one(pool)
        .await?;
    if !recorded {
        return Ok(());
    }
    for &(old, new) in RENUMBERED_MIGRATIONS {
        let Some(migration) = MIGRATOR.iter().find(|m| m.version == new) else {
            continue;
        };
        // A concurrent caller's update makes this one match no row.
        sqlx::query(
            "UPDATE _sqlx_migrations SET version = $2, description = $3 \
             WHERE version = $1 AND checksum = $4 \
               AND NOT EXISTS (SELECT 1 FROM _sqlx_migrations WHERE version = $2)",
        )
        .bind(old)
        .bind(new)
        .bind(migration.description.as_ref())
        .bind(migration.checksum.as_ref())
        .execute(pool)
        .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrations_are_embedded_in_order() {
        let versions: Vec<i64> = MIGRATOR.iter().map(|m| m.version).collect();
        assert_eq!(
            versions,
            [
                1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23,
                24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41
            ]
        );
        for migration in MIGRATOR.iter() {
            assert!(!migration.sql.as_str().trim().is_empty());
        }
    }

    #[tokio::test]
    async fn invalid_urls_are_reported_without_the_url() {
        for url in [
            "mysql://user:hunter2@host/db",
            "postgres://user:hunter2@host:notaport/db",
        ] {
            let config = PostgresConfig {
                url: SecretString::new(url.to_owned()),
                max_connections: 1,
                acquire_timeout: Duration::from_millis(10),
            };
            let err = connect(&config).await.unwrap_err();
            assert!(matches!(err, MetaError::InvalidUrl), "{err}");
            assert!(!err.to_string().contains("hunter2"));
            assert!(!format!("{config:?}").contains("hunter2"));
        }
    }
}
