//! K7 (ADR 0042): a workspace's replay leaves each record's writes in flight
//! and lets the group commit batch them, and into a database that held none
//! of the workspace's events it looks up no run it did not write. What it
//! stores is what a replay one record at a time stores, byte for byte.
#![allow(clippy::unwrap_used)]
mod common;

use std::sync::Arc;

use common::{Harness, chunked};
use orrery_core::ids::RunId;
use orrery_core::time::Timestamp;
use orrery_ingest::{Ingest, IngestConfig, IngestError, IngestStores, ReplayMode};
use orrery_storage::testing::TestClickHouse;
use serde_json::json;

/// Records the replay reads: creates, updates, a child, a refused create.
const RUNS: usize = 200;

fn replay_into(h: &Harness, target: &TestClickHouse) -> Ingest {
    Ingest::start(
        IngestStores {
            storage: Arc::new(target.storage.clone()),
            meta: h.pg.meta.clone(),
            blob: h.blob.clone(),
            archive: Arc::clone(&h.archive),
        },
        IngestConfig::default(),
    )
}

async fn create(h: &Harness, body: serde_json::Value) -> Result<(), IngestError> {
    h.ingest
        .create_run(
            h.info("/langsmith/runs", Some("application/json"), None),
            chunked(&serde_json::to_vec(&body).unwrap()),
        )
        .await
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_replay_into_an_empty_database_batches_writes_and_looks_up_nothing() {
    let h = Harness::new().await;
    let start = Timestamp::now().saturating_add_micros(-60_000_000);
    let mut ids = Vec::new();
    for index in 0..RUNS {
        let id = RunId::new_v7();
        create(
            &h,
            json!({"id": id, "start_time": start, "name": format!("run-{index}"),
                   "run_type": "chain", "session_name": "pipeline"}),
        )
        .await
        .unwrap();
        ids.push(id);
    }
    for id in ids.iter().step_by(10) {
        h.ingest
            .update_run(
                h.info(
                    &format!("/langsmith/runs/{id}"),
                    Some("application/json"),
                    None,
                ),
                *id,
                chunked(
                    &serde_json::to_vec(&json!({"end_time": start, "outputs": {"n": 1}})).unwrap(),
                ),
            )
            .await
            .unwrap();
    }
    create(
        &h,
        json!({"id": RunId::new_v7(), "start_time": start, "name": "child", "run_type": "tool",
               "parent_run_id": ids[0], "trace_id": ids[0], "session_name": "pipeline"}),
    )
    .await
    .unwrap();
    // A second create of a stored run is answered 409 and archived.
    assert!(matches!(
        create(
            &h,
            json!({"id": ids[1], "start_time": start, "name": "again", "run_type": "chain",
                   "session_name": "pipeline"}),
        )
        .await,
        Err(IngestError::Conflict)
    ));
    let workspace = h.scope.workspace_id();
    let mut records = Vec::new();
    for key in h.blob.list_archive_segments(workspace).await.unwrap() {
        records.extend(h.blob.read_archive_segment(&key).await.unwrap());
    }
    assert_eq!(records.len(), RUNS + RUNS / 10 + 2);

    // One record at a time, each waiting for its writes.
    let one_by_one = TestClickHouse::create().await;
    let replay = replay_into(&h, &one_by_one);
    for record in records {
        replay.replay_record(record).await.unwrap();
    }
    replay.shutdown().await;

    let pipelined = TestClickHouse::create().await;
    let selects = pipelined.logged_queries("Select", None).await;
    let inserts = pipelined.logged_queries("Insert", Some("run_events")).await;
    let replay = replay_into(&h, &pipelined);
    let report = replay
        .replay_workspace_into(workspace, ReplayMode::Fresh, true)
        .await
        .unwrap();
    replay.shutdown().await;
    assert_eq!(report.records, RUNS + RUNS / 10 + 2, "{report:?}");
    assert_eq!(report.written, RUNS + RUNS / 10 + 1, "{report:?}");
    assert_eq!(report.duplicates, 1, "{report:?}");
    assert!(report.failed.is_empty(), "{report:?}");
    // Only a run the replay wrote was looked up: the child's parent. One at
    // a time, every create looked its run up.
    let selects = pipelined.logged_queries("Select", None).await - selects;
    assert!(selects <= 1, "{selects} reads during the replay");
    assert_eq!(
        pipelined.run_event_rows().await,
        one_by_one.run_event_rows().await
    );
    // The writes were grouped: one at a time they took an insert each.
    let inserts = pipelined.logged_queries("Insert", Some("run_events")).await - inserts;
    assert!(
        inserts * 4 < RUNS as u64,
        "{inserts} inserts for {RUNS} records"
    );
    let alone = one_by_one
        .logged_queries("Insert", Some("run_events"))
        .await;
    assert!(alone >= RUNS as u64, "{alone} inserts one record at a time");
    one_by_one.drop().await;
    pipelined.drop().await;
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_replay_into_a_database_holding_events_still_finds_stored_runs() {
    let h = Harness::new().await;
    let start = Timestamp::now().saturating_add_micros(-60_000_000);
    let id = RunId::new_v7();
    create(
        &h,
        json!({"id": id, "start_time": start, "name": "kept", "run_type": "chain",
               "session_name": "pipeline"}),
    )
    .await
    .unwrap();
    // In place, into the database that holds the run: its create is the
    // stored one, found by a read, never taken for a run never written.
    let report = h
        .ingest
        .replay_workspace(h.scope.workspace_id(), ReplayMode::InPlace)
        .await
        .unwrap();
    assert_eq!(report.records, 1, "{report:?}");
    assert_eq!(report.duplicates, 1, "{report:?}");
    assert_eq!(report.written, 0, "{report:?}");
    h.drop().await;
}
