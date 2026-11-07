//! A patch's empty `extra`: LangSmith rules 5 read it as not provided, and a
//! record of an earlier version replays as it was stored.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod common;
use common::{Harness, chunked, json};
use orrery_blob::ArchiveRecord;
use orrery_core::{ids::RunId, time::Timestamp};
use orrery_ingest::{Ingest, IngestConfig, IngestStores, Replayed};
use orrery_storage::{Storage as _, testing::TestClickHouse};
use serde_json::json;
use std::sync::Arc;

/// `records` written under `version` into an empty trace store.
async fn replayed(h: &Harness, records: &[ArchiveRecord], version: u32) -> TestClickHouse {
    let fresh = TestClickHouse::create().await;
    let replay = Ingest::start(
        IngestStores {
            storage: Arc::new(fresh.storage.clone()),
            meta: h.pg.meta.clone(),
            blob: h.blob.clone(),
            archive: Arc::clone(&h.archive),
        },
        // No client waits for a replay, so no commit deadline applies.
        IngestConfig {
            commit_deadline: std::time::Duration::ZERO,
            ..IngestConfig::default()
        },
    );
    for record in records {
        let mut recorded = record.clone();
        recorded.envelope.mapping_rules = version;
        assert_eq!(
            replay.replay_record(recorded).await.unwrap(),
            Replayed::Written
        );
    }
    replay.shutdown().await;
    fresh
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_records_version_decides_what_a_patchs_empty_extra_did() {
    let h = Harness::new().await;
    let start = Timestamp::now().saturating_add_micros(-10_000_000);
    let id = RunId::new_v7();
    let extra = json!({"metadata": {"revision_id": "r-1"}, "runtime": {"sdk": "langsmith-py"}});
    let post = json!({
        "id": id, "start_time": start, "name": "root", "run_type": "chain",
        "session_name": "replay", "extra": extra,
    });
    h.ingest
        .create_run(
            h.info("/langsmith/runs", Some("application/json"), None),
            chunked(&serde_json::to_vec(&post).unwrap()),
        )
        .await
        .unwrap();
    let path = format!("/langsmith/runs/{id}");
    h.ingest
        .update_run(
            h.info(&path, Some("application/json"), None),
            id,
            chunked(&serde_json::to_vec(&json!({"extra": {}, "name": "ended"})).unwrap()),
        )
        .await
        .unwrap();
    let mut records = Vec::new();
    for segment in h
        .blob
        .list_archive_segments(h.scope.workspace_id())
        .await
        .unwrap()
    {
        records.extend(h.blob.read_archive_segment(&segment).await.unwrap());
    }
    assert_eq!(records.len(), 2);
    assert!(
        records
            .iter()
            .all(|r| r.envelope.mapping_rules == orrery_ingest::pipeline::MAPPING_RULES)
    );

    // The version in force reproduces what ingest stored.
    let run = h.run(id).await.unwrap();
    assert_eq!(json(&run.extra.unwrap().text), extra);
    assert_eq!(run.summary.metadata["revision_id"], "r-1");
    assert_eq!(run.summary.name.as_deref(), Some("ended"));
    let current = replayed(&h, &records, orrery_ingest::pipeline::MAPPING_RULES).await;
    let stored = h.ch.run_event_rows().await;
    assert_eq!(current.run_event_rows().await, stored);
    current.drop().await;

    // Version 4 keeps the loss, the same way every time.
    let old = replayed(&h, &records, 4).await;
    let rows = old.run_event_rows().await;
    let patched = rows
        .lines()
        .map(json)
        .find(|row| row["kind"] != "start")
        .unwrap();
    assert_eq!(patched["extra"], "{}");
    assert_eq!(patched["metadata_set"], 1);
    let run = old.storage.get_run(&h.scope, id, None).await.unwrap();
    let run = run.unwrap();
    assert_eq!(run.extra.unwrap().text, "{}");
    assert!(run.summary.metadata.is_empty());
    let again = replayed(&h, &records, 4).await;
    assert_eq!(again.run_event_rows().await, rows);
    assert_ne!(rows, stored);
    again.drop().await;
    old.drop().await;
    h.drop().await;
}
