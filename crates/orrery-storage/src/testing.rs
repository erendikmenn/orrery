//! Test support (feature `testing`): a fresh, migrated ClickHouse database
//! per test.
//!
//! Integration tests of the crates above the trace store run against the
//! real ClickHouse from `deploy/docker-compose.yml`, and only this crate
//! may issue ClickHouse SQL. Each test creates a database named
//! `orrery_it_<uuid>`, applies the migrations, and drops it with
//! [`TestClickHouse::drop`]. The server comes from `ORRERY_CLICKHOUSE_URL`,
//! `ORRERY_CLICKHOUSE_USER` and `ORRERY_CLICKHOUSE_PASSWORD`, defaulting to
//! `deploy/.env.example`. Failures panic: this module is for tests only.

// Test support: failures panic, so a broken test setup stops the test.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

pub mod workload;

use std::time::Duration;

use uuid::Uuid;

use crate::ch::{ClickHouseConfig, ClickHouseStorage, WriterConfig};
use crate::storage::Storage as _;

fn env_or(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.to_owned())
}

/// The connection settings of the tests for `database`, with a short
/// flush interval so tests that write one batch do not wait long.
pub fn config(database: &str) -> ClickHouseConfig {
    ClickHouseConfig {
        url: env_or("ORRERY_CLICKHOUSE_URL", "http://127.0.0.1:18123"),
        user: env_or("ORRERY_CLICKHOUSE_USER", "orrery"),
        password: env_or("ORRERY_CLICKHOUSE_PASSWORD", "orrery-dev").into(),
        database: database.to_owned(),
        reads: crate::ch::ReadLimits::default(),
        query_timeout: Duration::from_secs(60),
        writer: WriterConfig {
            flush_interval: Duration::from_millis(20),
            ..WriterConfig::default()
        },
    }
}

/// A fresh database with every migration applied, and a storage on it.
pub struct TestClickHouse {
    /// The database name.
    pub name: String,
    /// The storage over it.
    pub storage: ClickHouseStorage,
}

impl TestClickHouse {
    /// Creates and migrates a fresh database.
    pub async fn create() -> Self {
        Self::with_writer(config("unused").writer).await
    }

    /// Creates and migrates a fresh database whose storage uses `writer`.
    pub async fn with_writer(writer: WriterConfig) -> Self {
        let name = format!("orrery_it_{}", Uuid::new_v4().simple());
        let mut config = config(&name);
        config.writer = writer;
        let storage = ClickHouseStorage::new(config).expect("valid test settings");
        storage
            .migrate()
            .await
            .expect("the test ClickHouse server answers (just dev-up)");
        Self { name, storage }
    }

    /// Every stored run event as `JSONEachRow` text, in event id order, for
    /// comparing what two replays wrote byte for byte.
    pub async fn run_event_rows(&self) -> String {
        let bytes = crate::ch::admin_client(self.storage.config())
            .with_database(&self.name)
            .query("SELECT * FROM run_events ORDER BY event_id")
            .fetch_bytes("JSONEachRow")
            .expect("a run events query")
            .collect()
            .await
            .expect("the run events");
        String::from_utf8(bytes.to_vec()).expect("JSON text")
    }

    /// Flushes the storage and drops the database.
    pub async fn drop(self) {
        self.storage.shutdown().await;
        let admin = crate::ch::admin_client(self.storage.config());
        admin
            .query(&format!("DROP DATABASE IF EXISTS {}", self.name))
            .execute()
            .await
            .expect("DROP DATABASE");
    }
}
