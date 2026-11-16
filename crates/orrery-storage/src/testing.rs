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
    /// Holds every writer-buffer permit until the returned guard is dropped.
    /// Writes still use the real writer and database, but wait before admission.
    pub async fn hold_writer_budget(&self) -> tokio::sync::OwnedSemaphorePermit {
        self.storage
            .hold_writer_budget()
            .await
            .expect("the test writer budget is open")
    }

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

    /// The tables of the database holding `needle` in any column, read
    /// through every column (states of aggregates included, finalized).
    pub async fn tables_containing(&self, needle: &str) -> Vec<String> {
        #[derive(clickhouse::Row, serde::Deserialize)]
        struct Column {
            table: String,
            name: String,
            r#type: String,
        }
        let client = crate::ch::admin_client(self.storage.config());
        let columns = client
            .query(
                "SELECT table, name, type FROM system.columns \
                 WHERE database = ? AND table IN \
                   (SELECT name FROM system.tables WHERE database = ? AND engine LIKE '%MergeTree%')",
            )
            .bind(&self.name)
            .bind(&self.name)
            .fetch_all::<Column>()
            .await
            .expect("list columns");
        let mut by_table: std::collections::BTreeMap<String, Vec<(String, String)>> =
            std::collections::BTreeMap::new();
        for column in columns {
            by_table
                .entry(column.table)
                .or_default()
                .push((column.name, column.r#type));
        }
        let mut found = Vec::new();
        for (table, columns) in by_table {
            let predicates: Vec<String> = columns
                .iter()
                .map(|(name, ty)| {
                    let value = if ty.starts_with("AggregateFunction(") {
                        format!("finalizeAggregation(`{name}`)")
                    } else {
                        format!("`{name}`")
                    };
                    format!("positionCaseInsensitive(toString({value}), ?) > 0")
                })
                .collect();
            let sql = format!(
                "SELECT count() FROM `{}`.`{table}` WHERE {}",
                self.name,
                predicates.join(" OR ")
            );
            let mut query = client.query(&sql);
            for _ in &columns {
                query = query.bind(needle);
            }
            let hits: u64 = query.fetch_one().await.expect("scan a table");
            if hits > 0 {
                found.push(table);
            }
        }
        found
    }

    /// How many finished queries of `kind` (`Select`, `Insert`) ran on this
    /// database, from the server's query log; with `table`, only those
    /// that touched it.
    pub async fn logged_queries(&self, kind: &str, table: Option<&str>) -> u64 {
        let client = crate::ch::admin_client(self.storage.config());
        client
            .query("SYSTEM FLUSH LOGS")
            .execute()
            .await
            .expect("SYSTEM FLUSH LOGS");
        client
            .query(
                "SELECT count() FROM system.query_log \
                 WHERE current_database = ? AND query_kind = ? AND type = 'QueryFinish' \
                   AND (? = '' OR has(tables, concat(current_database, '.', ?)))",
            )
            .bind(&self.name)
            .bind(kind)
            .bind(table.unwrap_or(""))
            .bind(table.unwrap_or(""))
            .fetch_one::<u64>()
            .await
            .expect("the query log")
    }

    /// Pauses or resumes background merges of this database's run aggregates.
    pub async fn set_aggregate_merges(&self, enabled: bool) {
        let action = if enabled { "START" } else { "STOP" };
        crate::ch::admin_client(self.storage.config())
            .with_database(&self.name)
            .query(&format!("SYSTEM {action} MERGES runs"))
            .execute()
            .await
            .expect("control test aggregate merges");
    }

    /// Makes run-event inserts fail against this test database, or restores
    /// the same table with its materialized-view dependencies intact.
    pub async fn set_run_events_available(&self, available: bool) {
        let (from, to) = if available {
            ("run_events_unavailable", "run_events")
        } else {
            ("run_events", "run_events_unavailable")
        };
        crate::ch::admin_client(self.storage.config())
            .with_database(&self.name)
            .query(&format!("RENAME TABLE {from} TO {to}"))
            .execute()
            .await
            .expect("rename the test run-events table");
    }

    /// Failed write/schema lookup error codes in this database, without payloads.
    pub async fn failed_write_exceptions(&self) -> Vec<u32> {
        let client = crate::ch::admin_client(self.storage.config());
        client
            .query("SYSTEM FLUSH LOGS")
            .execute()
            .await
            .expect("flush query log");
        client
            .query(
                "SELECT toUInt32(exception_code) FROM system.query_log \
                 WHERE current_database = ? AND query_kind IN ('Insert', 'Describe') \
                   AND type IN ('ExceptionBeforeStart', 'ExceptionWhileProcessing')",
            )
            .bind(&self.name)
            .fetch_all::<u32>()
            .await
            .expect("failed insert codes")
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
