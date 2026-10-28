//! Integration tests of the ClickHouse storage handle (migrations and
//! readiness) against the real ClickHouse from `deploy/docker-compose.yml`
//! (`just test-integration`).

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

mod common;

use common::{TestDb, config};
use orrery_storage::migrations::MIGRATIONS;
use orrery_storage::{ClickHouseStorage, Storage, StorageError};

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
    storage.shutdown().await;
}
