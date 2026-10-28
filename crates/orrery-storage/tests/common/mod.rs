//! Shared harness of the storage integration tests: a fresh, migrated
//! ClickHouse database per test (`orrery_it_<uuid>`, dropped at the end)
//! and builders for run events.
//!
//! Connection settings: `ORRERY_CLICKHOUSE_URL`, `ORRERY_CLICKHOUSE_USER`,
//! `ORRERY_CLICKHOUSE_PASSWORD`, defaulting to `deploy/.env.example`.

#![allow(dead_code)]

use std::time::Duration;

use orrery_core::ids::{
    EventId, ProjectId, RequestId, RunId, TraceId, WorkspaceId, WorkspaceScope,
};
use orrery_core::run::{EventKind, EventSource, RunEvent, RunFields, RunIdentity, event_time};
use orrery_core::time::Timestamp;
use orrery_storage::migrations::MIGRATIONS;
use orrery_storage::{ClickHouseConfig, ClickHouseStorage, Storage, WriterConfig};
use uuid::Uuid;

pub fn env_or(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.to_owned())
}

pub fn config(database: &str) -> ClickHouseConfig {
    ClickHouseConfig {
        url: env_or("ORRERY_CLICKHOUSE_URL", "http://127.0.0.1:18123"),
        user: env_or("ORRERY_CLICKHOUSE_USER", "orrery"),
        password: env_or("ORRERY_CLICKHOUSE_PASSWORD", "orrery-dev").into(),
        database: database.to_owned(),
        reads: orrery_storage::ReadLimits::default(),
        query_timeout: Duration::from_secs(60),
        writer: WriterConfig {
            // Short, so tests that write one batch do not wait long.
            flush_interval: Duration::from_millis(20),
            ..WriterConfig::default()
        },
    }
}

/// A raw client for assertions on the stored tables.
pub fn raw_client(database: &str) -> clickhouse::Client {
    clickhouse::Client::default()
        .with_url(env_or("ORRERY_CLICKHOUSE_URL", "http://127.0.0.1:18123"))
        .with_user(env_or("ORRERY_CLICKHOUSE_USER", "orrery"))
        .with_password(env_or("ORRERY_CLICKHOUSE_PASSWORD", "orrery-dev"))
        .with_database(database)
}

/// A fresh, migrated database and a storage on it.
pub struct TestDb {
    pub name: String,
    pub storage: ClickHouseStorage,
    pub raw: clickhouse::Client,
}

impl TestDb {
    pub async fn new() -> Self {
        Self::with_writer(config("x").writer).await
    }

    pub async fn with_writer(writer: WriterConfig) -> Self {
        let name = format!("orrery_it_{}", Uuid::new_v4().simple());
        let mut config = config(&name);
        config.writer = writer;
        let storage = ClickHouseStorage::new(config).unwrap();
        let report = storage.migrate().await.unwrap();
        assert_eq!(report.applied.len(), MIGRATIONS.len());
        let raw = raw_client(&name);
        Self { name, storage, raw }
    }

    pub async fn drop(self) {
        self.storage.shutdown().await;
        raw_client("default")
            .query_raw(&format!("DROP DATABASE IF EXISTS {}", self.name))
            .execute()
            .await
            .unwrap();
    }

    /// `SELECT count() FROM <from>` with the given UUID parameters.
    pub async fn count(&self, from: &str, params: &[(&str, Uuid)]) -> u64 {
        let mut query = self.raw.query_raw(&format!("SELECT count() FROM {from}"));
        for (name, value) in params {
            query = query.param(name, value.to_string());
        }
        query.fetch_one::<u64>().await.unwrap()
    }
}

/// A fresh workspace scope.
pub fn scope() -> WorkspaceScope {
    WorkspaceScope::new(WorkspaceId::new_v7())
}

/// A project id of the tests.
pub fn project() -> ProjectId {
    ProjectId::from_uuid(Uuid::from_u128(0x0190_f3a0_0000_7000_8000_0000_0000_0001))
}

/// 2026-10-27T10:00:00Z plus `seconds`.
pub fn at(seconds: i64) -> Timestamp {
    Timestamp::parse("2026-10-27T10:00:00Z")
        .unwrap()
        .saturating_add_micros(seconds * 1_000_000)
}

/// The identity of run `run` in trace `trace`, started at `start`.
pub fn identity(
    scope: WorkspaceScope,
    trace: TraceId,
    run: RunId,
    start: Timestamp,
) -> RunIdentity {
    RunIdentity {
        workspace_id: scope.workspace_id(),
        project_id: project(),
        trace_id: trace,
        run_id: run,
        start_time: start,
    }
}

/// An event of `identity` with a fresh request and the event time the
/// contract derives, received at `received_at`.
pub fn event(
    identity: RunIdentity,
    kind: EventKind,
    seq: u64,
    received_at: Timestamp,
    fields: RunFields,
) -> RunEvent {
    let request_id = RequestId::new_v7();
    RunEvent {
        event_time: event_time(
            kind,
            identity.start_time,
            fields.end_time,
            (kind == EventKind::Heartbeat).then_some(received_at),
            received_at,
        ),
        identity,
        event_id: EventId::derive(request_id, 0),
        seq,
        kind,
        received_at,
        source: EventSource::Langsmith,
        request_id,
        fields,
    }
}

/// A root run id (whose trace id is the same UUID).
pub fn root() -> (TraceId, RunId) {
    let uuid = Uuid::now_v7();
    (TraceId::from_uuid(uuid), RunId::from_uuid(uuid))
}
