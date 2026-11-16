//! Replay publishes identities only after durable writes, including recovery
//! between an archived create and its retry (ADR 0042).
#![allow(clippy::unwrap_used, clippy::panic)]
mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{Harness, chunked};
use orrery_core::feedback::NewFeedback;
use orrery_core::ids::{FeedbackId, RunId};
use orrery_core::time::Timestamp;
use orrery_ingest::feedback::{FeedbackWriter, StartWindow};
use orrery_ingest::{Ingest, IngestConfig, IngestError, IngestStores, ReplayMode};
use orrery_storage::Storage as _;
use orrery_storage::testing::TestClickHouse;
use serde_json::json;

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

async fn create(h: &Harness, id: RunId, batched: bool) -> bool {
    let body = json!({"id": id, "start_time": Timestamp::now(), "name": "kept",
                      "run_type": "chain", "session_name": "cache-recovery"});
    if batched {
        h.ingest
            .batch(
                h.info("/langsmith/runs/batch", Some("application/json"), None),
                chunked(&serde_json::to_vec(&json!({"post": [body]})).unwrap()),
            )
            .await
            .unwrap()
            .duplicates
            == 1
    } else {
        match h
            .ingest
            .create_run(
                h.info("/langsmith/runs", Some("application/json"), None),
                chunked(&serde_json::to_vec(&body).unwrap()),
            )
            .await
        {
            Ok(()) => false,
            Err(IngestError::Conflict) => true,
            Err(err) => panic!("unexpected create failure: {err}"),
        }
    }
}

async fn recovery(batched: bool) {
    let h = Harness::new().await;
    let id = RunId::new_v7();
    assert!(!create(&h, id, batched).await);
    let feedback_id = FeedbackId::new_v7();
    let writer = FeedbackWriter::new(
        Arc::new(h.ch.storage.clone()),
        h.pg.meta.clone(),
        Arc::clone(&h.archive),
        StartWindow {
            max_age: Duration::from_secs(400 * 86_400),
            max_ahead: Duration::from_secs(86_400),
        },
    );
    let mut feedback = NewFeedback::new(feedback_id, "replay-barrier");
    feedback.project_id = h.project("cache-recovery").await;
    writer.create(&h.scope, feedback).await.unwrap();
    assert!(create(&h, id, batched).await);
    // Replay flushes the first create before reaching this feedback lock.
    // Holding it prevents the retry until the failed target has recovered.
    let held =
        h.pg.meta
            .lock_feedback(&h.scope, &[feedback_id])
            .await
            .unwrap();
    let target = TestClickHouse::create().await;
    target.set_run_events_available(false).await;
    let replay = replay_into(&h, &target);
    let task_ingest = replay.clone();
    let workspace = h.scope.workspace_id();
    let task = tokio::spawn(async move {
        task_ingest
            .replay_workspace_into(workspace, ReplayMode::Fresh, true)
            .await
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if target.failed_write_exceptions().await.contains(&60)
                && h.pg.waiting_advisory_locks().await > 0
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    target.set_run_events_available(true).await;
    assert!(
        target
            .storage
            .ingest_identities(&h.scope, &[id])
            .await
            .unwrap()
            .is_empty()
    );
    drop(held);
    let report = task.await.unwrap().unwrap();
    replay.shutdown().await;
    let restored = target.storage.get_run(&h.scope, id, None).await.unwrap();
    assert!(
        restored.is_some(),
        "archived retry must restore the failed create: {report:?}"
    );
    assert_eq!(restored.unwrap().summary.name.as_deref(), Some("kept"));
    assert_eq!(report.records, 3, "{report:?}");
    assert_eq!(report.written, 2, "{report:?}");
    assert_eq!(report.duplicates, 0, "{report:?}");
    assert_eq!(report.failed.values().sum::<usize>(), 1, "{report:?}");
    target.drop().await;
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_failed_pipelined_create_does_not_suppress_the_archived_retry() {
    recovery(false).await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_failed_pipelined_batch_does_not_suppress_the_archived_retry() {
    recovery(true).await;
}
