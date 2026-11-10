//! A fresh, migrated Postgres database per test.
//!
//! Tests run against the real Postgres from `deploy/docker-compose.yml`
//! (`just test-integration`). Each test creates a database named
//! `orrery_it_<uuid>`, applies the migrations and drops it at the end.
//! Connection settings: `ORRERY_DATABASE_URL`, defaulting to
//! `deploy/.env.example`.

#![allow(dead_code)]

use std::str::FromStr as _;
use std::time::Duration;

use orrery_core::ids::WorkspaceScope;
use orrery_meta::{MetaStore, PostgresConfig, Workspace};
use sqlx::AssertSqlSafe;
use sqlx::postgres::{PgConnectOptions, PgPool};
use uuid::Uuid;

/// The Postgres server URL of the tests.
pub fn server_url() -> String {
    std::env::var("ORRERY_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://orrery:orrery-dev@127.0.0.1:15432/orrery".to_owned())
}

/// A fresh database with every migration applied.
pub struct TestDb {
    /// The database name.
    pub name: String,
    /// Its connection settings.
    pub config: PostgresConfig,
    /// The store over it.
    pub meta: MetaStore,
}

impl TestDb {
    pub async fn new() -> Self {
        let name = format!("orrery_it_{}", Uuid::new_v4().simple());
        let admin = PgPool::connect_with(PgConnectOptions::from_str(&server_url()).unwrap())
            .await
            .unwrap();
        sqlx::query(AssertSqlSafe(format!("CREATE DATABASE {name}")))
            .execute(&admin)
            .await
            .unwrap();
        admin.close().await;
        let url = server_url();
        let (base, _) = url.rsplit_once('/').unwrap();
        let config = PostgresConfig {
            url: format!("{base}/{name}").into(),
            max_connections: 8,
            acquire_timeout: Duration::from_secs(10),
        };
        let pool = orrery_meta::connect(&config).await.unwrap();
        orrery_meta::migrate(&pool).await.unwrap();
        Self {
            name,
            config,
            meta: MetaStore::new(pool),
        }
    }

    pub fn pool(&self) -> &PgPool {
        self.meta.pool()
    }

    /// A new organization with one workspace.
    pub async fn workspace(&self) -> Workspace {
        let org = self.meta.organizations().create("org").await.unwrap();
        self.meta
            .workspaces()
            .create(org.id, &format!("ws-{}", Uuid::new_v4().simple()))
            .await
            .unwrap()
    }

    /// The scope of a new workspace.
    pub async fn scope(&self) -> WorkspaceScope {
        self.workspace().await.scope()
    }

    /// Fails the next `times` inserts into `table` as unique violations of
    /// `constraint`, whatever they insert: random prefixes never collide on
    /// their own. Inserts after those go through.
    pub async fn refuse_inserts(&self, table: &str, constraint: &str, times: u32) {
        for statement in [
            "CREATE SEQUENCE insert_attempts".to_owned(),
            format!(
                "CREATE FUNCTION refuse_insert() RETURNS trigger AS $$ BEGIN \
                 IF nextval('insert_attempts') <= {times} THEN \
                 RAISE unique_violation USING CONSTRAINT = '{constraint}'; END IF; \
                 RETURN NEW; END $$ LANGUAGE plpgsql"
            ),
            format!(
                "CREATE TRIGGER refuse_insert BEFORE INSERT ON {table} \
                 FOR EACH ROW EXECUTE FUNCTION refuse_insert()"
            ),
        ] {
            sqlx::query(AssertSqlSafe(statement))
                .execute(self.pool())
                .await
                .unwrap();
        }
    }

    /// How many inserts reached the trigger of [`TestDb::refuse_inserts`]; a
    /// sequence keeps counting through the failed ones.
    pub async fn insert_attempts(&self) -> i64 {
        sqlx::query_scalar("SELECT last_value FROM insert_attempts")
            .fetch_one(self.pool())
            .await
            .unwrap()
    }

    pub async fn drop(self) {
        self.meta.close().await;
        let admin = PgPool::connect_with(PgConnectOptions::from_str(&server_url()).unwrap())
            .await
            .unwrap();
        sqlx::query(AssertSqlSafe(format!(
            "DROP DATABASE IF EXISTS {} WITH (FORCE)",
            self.name
        )))
        .execute(&admin)
        .await
        .unwrap();
        admin.close().await;
    }
}
