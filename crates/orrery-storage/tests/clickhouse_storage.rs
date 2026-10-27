//! Integration tests for the ClickHouse storage layer (`ClickHouseStorage`)
//! against the real ClickHouse from `deploy/docker-compose.yml`
//! (`just test-integration`). Each test uses a fresh database named
//! `orrery_it_<uuid>` and drops it at the end.
//!
//! Connection settings: `ORRERY_CLICKHOUSE_URL`, `ORRERY_CLICKHOUSE_USER`,
//! `ORRERY_CLICKHOUSE_PASSWORD`, defaulting to `deploy/.env.example`.

use std::time::Duration;

use orrery_storage::migrations::MIGRATIONS;
use orrery_storage::{ClickHouseConfig, ClickHouseStorage, StorageError};
use uuid::Uuid;

fn env_or(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.to_owned())
}

fn config(database: &str) -> ClickHouseConfig {
    ClickHouseConfig {
        url: env_or("ORRERY_CLICKHOUSE_URL", "http://127.0.0.1:18123"),
        user: env_or("ORRERY_CLICKHOUSE_USER", "orrery"),
        password: env_or("ORRERY_CLICKHOUSE_PASSWORD", "orrery-dev").into(),
        database: database.to_owned(),
        query_timeout: Duration::from_secs(30),
    }
}

/// A fresh, migrated database.
struct TestDb {
    name: String,
    storage: ClickHouseStorage,
}

impl TestDb {
    async fn new() -> Self {
        let name = format!("orrery_it_{}", Uuid::new_v4().simple());
        let storage = ClickHouseStorage::new(config(&name)).unwrap();
        let report = storage.migrate().await.unwrap();
        assert_eq!(report.applied.len(), MIGRATIONS.len());
        Self { name, storage }
    }

    async fn drop(self) {
        clickhouse::Client::default()
            .with_url(env_or("ORRERY_CLICKHOUSE_URL", "http://127.0.0.1:18123"))
            .with_user(env_or("ORRERY_CLICKHOUSE_USER", "orrery"))
            .with_password(env_or("ORRERY_CLICKHOUSE_PASSWORD", "orrery-dev"))
            .query_raw(&format!("DROP DATABASE IF EXISTS {}", self.name))
            .execute()
            .await
            .unwrap();
    }
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn migrate_creates_the_database_once() {
    let db = TestDb::new().await;
    db.storage.ping().await.unwrap();
    let again = db.storage.migrate().await.unwrap();
    assert!(again.applied.is_empty());
    assert_eq!(again.already_applied.len(), MIGRATIONS.len());
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn an_unreachable_server_is_unavailable() {
    let mut config = config("orrery");
    // A port nothing listens on.
    config.url = "http://127.0.0.1:9".to_owned();
    let storage = ClickHouseStorage::new(config).unwrap();
    let err = storage.ping().await.unwrap_err();
    assert!(matches!(err, StorageError::Unavailable { .. }), "{err:?}");
    assert!(err.is_retryable());
}
