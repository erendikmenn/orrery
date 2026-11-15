//! Test support (feature `testing`): a fresh, migrated database per test.
//!
//! Integration tests of the crates above the metadata store run against
//! the real Postgres from `deploy/docker-compose.yml`. Each test creates a
//! database named `orrery_it_<uuid>`, applies the migrations, and drops it
//! with [`TestDatabase::drop`]. The server comes from
//! `ORRERY_DATABASE_URL`, defaulting to `deploy/.env.example`. Failures
//! panic: this module is for tests only.

// Test support: failures panic, so a broken test setup stops the test.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

use std::str::FromStr as _;
use std::time::Duration;

use orrery_core::ids::ModelPriceId;
use sqlx::AssertSqlSafe;
use sqlx::postgres::{PgConnectOptions, PgPool};
use uuid::Uuid;

use crate::{MetaStore, PostgresConfig};

/// The Postgres server URL of the tests.
pub fn server_url() -> String {
    std::env::var("ORRERY_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://orrery:orrery-dev@127.0.0.1:15432/orrery".to_owned())
}

async fn admin_pool() -> PgPool {
    let options = PgConnectOptions::from_str(&server_url()).expect("ORRERY_DATABASE_URL parses");
    PgPool::connect_with(options)
        .await
        .expect("the test Postgres server answers (just dev-up)")
}

/// Vacuums and analyzes every table of `meta`'s database, as a benchmark
/// does before it measures.
pub async fn vacuum_analyze(meta: &MetaStore) {
    sqlx::query("VACUUM ANALYZE")
        .execute(meta.pool())
        .await
        .expect("VACUUM ANALYZE");
}

/// The number of example revisions in `meta`'s database, of every
/// workspace.
pub async fn example_revision_count(meta: &MetaStore) -> i64 {
    let (count,): (i64,) = sqlx::query_as("SELECT count(*) FROM example_revisions")
        .fetch_one(meta.pool())
        .await
        .expect("count example revisions");
    count
}

/// A fresh database with every migration applied.
pub struct TestDatabase {
    /// The database name.
    pub name: String,
    /// Its connection settings.
    pub config: PostgresConfig,
    /// The store over it.
    pub meta: MetaStore,
}

impl TestDatabase {
    /// Creates and migrates a fresh database.
    pub async fn create() -> Self {
        let name = format!("orrery_it_{}", Uuid::new_v4().simple());
        let admin = admin_pool().await;
        sqlx::query(AssertSqlSafe(format!("CREATE DATABASE {name}")))
            .execute(&admin)
            .await
            .expect("CREATE DATABASE");
        admin.close().await;
        let url = server_url();
        let base = url.rsplit_once('/').map_or(url.as_str(), |(base, _)| base);
        let config = PostgresConfig {
            url: format!("{base}/{name}").into(),
            max_connections: 8,
            acquire_timeout: Duration::from_secs(10),
        };
        let pool = crate::connect(&config).await.expect("connect");
        crate::migrate(&pool).await.expect("migrate");
        Self {
            name,
            config,
            meta: MetaStore::new(pool),
        }
    }

    /// Advisory lock waiters in this fresh database, for deterministic
    /// cross-store failure/recovery barriers in integration tests.
    pub async fn waiting_advisory_locks(&self) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' \
             AND NOT granted AND database = (SELECT oid FROM pg_database WHERE datname = $1)",
        )
        .bind(&self.name)
        .fetch_one(self.meta.pool())
        .await
        .expect("count advisory lock waiters")
    }

    /// Closes the pool and drops the database.
    pub async fn drop(self) {
        self.meta.close().await;
        let admin = admin_pool().await;
        sqlx::query(AssertSqlSafe(format!(
            "DROP DATABASE IF EXISTS {} WITH (FORCE)",
            self.name
        )))
        .execute(&admin)
        .await
        .expect("DROP DATABASE");
        admin.close().await;
    }
}

/// Dates a price row `seconds` earlier, as a transaction that started then
/// and committed only now would leave it.
pub async fn backdate_price(meta: &MetaStore, id: ModelPriceId, seconds: f64) {
    sqlx::query(
        "UPDATE model_prices SET created_at = created_at - make_interval(secs => $2) \
         WHERE id = $1",
    )
    .bind(id.as_uuid())
    .bind(seconds)
    .execute(meta.pool())
    .await
    .expect("backdate a price row");
}

/// Injects a real SQL error at annotation review finalization. Only available
/// with the testing feature, in a fresh per-test database.
pub async fn interrupt_annotation_review(meta: &MetaStore, enabled: bool) {
    let statements: &[&str] = if enabled {
        &[
            "CREATE FUNCTION refuse_review() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'injected review interruption'; END $$",
            "CREATE TRIGGER refuse_review BEFORE UPDATE ON annotation_queue_items FOR EACH ROW EXECUTE FUNCTION refuse_review()",
        ]
    } else {
        &[
            "DROP TRIGGER refuse_review ON annotation_queue_items",
            "DROP FUNCTION refuse_review()",
        ]
    };
    for statement in statements {
        sqlx::query(*statement)
            .execute(meta.pool())
            .await
            .expect("configure review interruption");
    }
}
