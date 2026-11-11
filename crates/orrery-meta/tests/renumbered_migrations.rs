//! Upgrading a database that records a migration under the version it had
//! before a renumbering (`orrery_meta::RENUMBERED_MIGRATIONS`).
//!
//! Main applied the migration that scans a rule's ties again as 25 from
//! 2c71629e to 1dc63e75; the merge of the decisions campaign (5f27573e) moved
//! it to 37. Without the adoption, `orrery migrate` of the current binary
//! refused such a database: "migration 25 was previously applied but has
//! been modified" (the compat lane's upgrade drill U-01 from 1dc63e75).
//!
//! These run against the real Postgres from `deploy/docker-compose.yml`
//! (`just test-integration`), each in a fresh database `orrery_it_<uuid>`.

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

use std::str::FromStr as _;

use orrery_meta::{MIGRATOR, RENUMBERED_MIGRATIONS};
use sqlx::migrate::{Migration, Migrator};
use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions};
use sqlx::{AssertSqlSafe, Row as _, SqlSafeStr as _};
use uuid::Uuid;

fn admin_options() -> PgConnectOptions {
    let url = std::env::var("ORRERY_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://orrery:orrery-dev@127.0.0.1:15432/orrery".to_owned());
    PgConnectOptions::from_str(&url).unwrap()
}

struct TestDb {
    name: String,
    pool: PgPool,
}

impl TestDb {
    /// A fresh database with `migrations` applied by sqlx, as an earlier
    /// binary embedding exactly those would have applied them.
    async fn with(migrations: Vec<Migration>) -> Self {
        let name = format!("orrery_it_{}", Uuid::new_v4().simple());
        let admin = PgPool::connect_with(admin_options()).await.unwrap();
        sqlx::query(AssertSqlSafe(format!("CREATE DATABASE {name}")))
            .execute(&admin)
            .await
            .unwrap();
        admin.close().await;
        let pool = PgPoolOptions::new()
            .max_connections(4)
            .connect_with(admin_options().database(&name))
            .await
            .unwrap();
        let migrator = Migrator {
            migrations: migrations.into(),
            ..Migrator::DEFAULT
        };
        migrator.run(&pool).await.unwrap();
        Self { name, pool }
    }

    async fn drop(self) {
        self.pool.close().await;
        let admin = PgPool::connect_with(admin_options()).await.unwrap();
        sqlx::query(AssertSqlSafe(format!(
            "DROP DATABASE IF EXISTS {} WITH (FORCE)",
            self.name
        )))
        .execute(&admin)
        .await
        .unwrap();
        admin.close().await;
    }

    /// The recorded migrations: version, description and checksum.
    async fn recorded(&self) -> Vec<(i64, String, Vec<u8>)> {
        sqlx::query("SELECT version, description, checksum FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&self.pool)
            .await
            .unwrap()
            .iter()
            .map(|row| (row.get(0), row.get(1), row.get(2)))
            .collect()
    }

    /// Columns, constraints and indexes of the public schema, in a stable
    /// order, without the migration bookkeeping.
    async fn schema(&self) -> Vec<String> {
        let mut schema: Vec<String> = sqlx::query_scalar(
            "SELECT concat_ws('|', table_name, column_name, data_type, is_nullable, \
                              coalesce(column_default, '')) \
             FROM information_schema.columns \
             WHERE table_schema = 'public' AND table_name <> '_sqlx_migrations'",
        )
        .fetch_all(&self.pool)
        .await
        .unwrap();
        schema.extend(
            sqlx::query_scalar::<_, String>(
                "SELECT concat_ws('|', conrelid::regclass::text, conname, \
                                  pg_get_constraintdef(oid)) \
                 FROM pg_constraint WHERE connamespace = 'public'::regnamespace",
            )
            .fetch_all(&self.pool)
            .await
            .unwrap(),
        );
        schema.extend(
            sqlx::query_scalar::<_, String>(
                "SELECT concat_ws('|', tablename, indexname, indexdef) FROM pg_indexes \
                 WHERE schemaname = 'public' AND tablename <> '_sqlx_migrations'",
            )
            .fetch_all(&self.pool)
            .await
            .unwrap(),
        );
        schema.sort();
        schema
    }
}

/// Main's migrations up to `recorded`, with the renumbered migration under
/// its earlier version `recorded`.
fn main_before_the_renumbering(recorded: i64, current: i64) -> Vec<Migration> {
    let moved = MIGRATOR.iter().find(|m| m.version == current).unwrap();
    let mut migrations: Vec<Migration> = MIGRATOR
        .iter()
        .filter(|m| m.version < recorded)
        .cloned()
        .collect();
    migrations.push(Migration::new(
        recorded,
        moved.description.clone(),
        moved.migration_type,
        moved.sql.clone(),
        moved.no_tx,
    ));
    migrations
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_database_recording_the_rule_tie_migration_as_25_upgrades_to_the_current_schema() {
    assert_eq!(RENUMBERED_MIGRATIONS, [(25, 37)]);
    let old = TestDb::with(main_before_the_renumbering(25, 37)).await;
    let fresh = TestDb::with(MIGRATOR.iter().cloned().collect()).await;
    // sqlx alone refuses it: the recorded 25 is not the embedded 25. A
    // refusal leaves sqlx's advisory lock on its connection, so it gets a
    // pool of its own, closed before the upgrade.
    let alone = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(admin_options().database(&old.name))
        .await
        .unwrap();
    let refused = MIGRATOR.run(&alone).await.unwrap_err();
    alone.close().await;
    assert!(
        refused
            .to_string()
            .contains("previously applied but has been modified"),
        "{refused}"
    );

    orrery_meta::migrate(&old.pool).await.unwrap();

    let expected: Vec<(i64, String, Vec<u8>)> = MIGRATOR
        .iter()
        .map(|m| (m.version, m.description.to_string(), m.checksum.to_vec()))
        .collect();
    assert_eq!(old.recorded().await, expected);
    assert_eq!(old.schema().await, fresh.schema().await);
    // Running again is a no-op, and the current binary keeps accepting it.
    orrery_meta::migrate(&old.pool).await.unwrap();
    MIGRATOR.run(&old.pool).await.unwrap();
    assert_eq!(old.recorded().await, expected);

    old.drop().await;
    fresh.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_recorded_25_with_other_sql_is_still_refused_and_left_alone() {
    // Not the renumbered migration: sqlx's refusal stands and nothing moves.
    let mut migrations: Vec<Migration> = MIGRATOR
        .iter()
        .filter(|m| m.version < 25)
        .cloned()
        .collect();
    migrations.push(Migration::new(
        25,
        "something else".into(),
        sqlx::migrate::MigrationType::Simple,
        "CREATE TABLE something_else (id int)".into_sql_str(),
        false,
    ));
    let db = TestDb::with(migrations).await;
    let before = db.recorded().await;

    let refused = orrery_meta::migrate(&db.pool).await.unwrap_err();
    assert!(
        refused
            .to_string()
            .contains("previously applied but has been modified"),
        "{refused}"
    );
    assert_eq!(db.recorded().await, before);

    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn concurrent_upgrades_of_a_renumbered_database_record_every_migration_once() {
    let db = TestDb::with(main_before_the_renumbering(25, 37)).await;
    let runs = (0..4).map(|_| {
        let pool = db.pool.clone();
        tokio::spawn(async move { orrery_meta::migrate(&pool).await })
    });
    for run in runs {
        run.await.unwrap().unwrap();
    }
    let versions: Vec<i64> = db.recorded().await.into_iter().map(|row| row.0).collect();
    let expected: Vec<i64> = MIGRATOR.iter().map(|m| m.version).collect();
    assert_eq!(versions, expected);

    db.drop().await;
}
