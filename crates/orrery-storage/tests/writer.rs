//! Integration tests of the group-commit writer against the real
//! ClickHouse from `deploy/docker-compose.yml` (`just test-integration`).

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{TestDb, at, event, identity, root, scope};
use orrery_core::feedback::{FeedbackSourceType, NewFeedback};
use orrery_core::ids::{FeedbackId, RunId, WorkspaceId, WorkspaceScope};
use orrery_core::run::{Attachment, EventKind, Payload, RunAttachment, RunEvent, RunFields};
use orrery_core::time::Timestamp;
use orrery_storage::{FeedbackWrite, Storage, StorageError, WriteBatch, WriterConfig};
use uuid::Uuid;

fn named_start(scope: WorkspaceScope, name: &str) -> RunEvent {
    let (trace, run) = root();
    event(
        identity(scope, trace, run, at(0)),
        EventKind::Start,
        1,
        at(1),
        RunFields {
            name: Some(name.to_owned()),
            inputs: Some(Payload::inline(r#"{"q":"hello"}"#)),
            ..RunFields::default()
        },
    )
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn concurrent_writes_are_grouped_and_visible_once_acknowledged() {
    let db = TestDb::with_writer(WriterConfig {
        flush_interval: Duration::from_millis(200),
        ..WriterConfig::default()
    })
    .await;
    let scope = scope();
    let storage = Arc::new(db.storage.clone());
    let started = Instant::now();
    let writes: Vec<_> = (0..64)
        .map(|i| {
            let storage = Arc::clone(&storage);
            tokio::spawn(async move {
                let events = (0..10)
                    .map(|j| named_start(scope, &format!("w{i}-{j}")))
                    .collect();
                storage.write(WriteBatch::of_events(scope, events)).await
            })
        })
        .collect();
    for write in writes {
        write.await.unwrap().unwrap();
    }
    // One flush interval for the whole group, not one per write.
    assert!(started.elapsed() < Duration::from_secs(5));

    // Acknowledged means visible: no waiting before reading.
    let ws = scope.workspace_id().as_uuid();
    assert_eq!(
        db.count("run_events WHERE workspace_id = {ws:UUID}", &[("ws", ws)])
            .await,
        640
    );
    assert_eq!(
        db.count("runs_merged(workspace_id = {ws:UUID})", &[("ws", ws)])
            .await,
        640
    );
    // Grouped: far fewer inserts (parts) than writes.
    let parts: u64 = db
        .raw
        .query_raw(
            "SELECT count() FROM system.parts WHERE database = currentDatabase() \
             AND table = 'run_events' AND active",
        )
        .fetch_one()
        .await
        .unwrap();
    assert!(parts < 32, "{parts} parts for 64 writes");
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_full_buffer_pushes_back_and_shutdown_flushes_it() {
    let db = TestDb::with_writer(WriterConfig {
        // Nothing flushes on its own during the test.
        flush_interval: Duration::from_secs(600),
        max_batch_rows: 1_000_000,
        max_batch_bytes: 1 << 30,
        buffer_bytes: 64 * 1024,
        ..WriterConfig::default()
    })
    .await;
    let scope = scope();
    // About 26 KiB each: two fit in the 64 KiB buffer, a third does not.
    let payload = "x".repeat(25 * 1024);
    let big = |name: &str| {
        let mut event = named_start(scope, name);
        event.fields.outputs = Some(Payload::inline(format!("{{\"o\":\"{payload}\"}}")));
        WriteBatch::of_events(scope, vec![event])
    };

    // Two writes fit in the buffer and wait for the flush.
    let storage = db.storage.clone();
    let first = tokio::spawn({
        let storage = storage.clone();
        let batch = big("a");
        async move { storage.write(batch).await }
    });
    let second = tokio::spawn({
        let storage = storage.clone();
        let batch = big("b");
        async move { storage.write(batch).await }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    // A third does not fit: try_write refuses at once, write waits.
    let err = storage.try_write(big("c")).await.unwrap_err();
    assert!(matches!(err, StorageError::Overloaded), "{err:?}");
    assert!(err.is_retryable());
    let waiting = tokio::spawn({
        let storage = storage.clone();
        let batch = big("d");
        async move { storage.write(batch).await }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!waiting.is_finished());
    // Larger than the whole buffer: refused.
    let mut huge = big("e");
    huge.events[0].fields.inputs = Some(Payload::inline("y".repeat(100 * 1024)));
    assert!(matches!(
        storage.write(huge).await,
        Err(StorageError::TooLarge { .. })
    ));

    // Shutdown flushes the queued writes; the waiting one is turned away.
    db.storage.shutdown().await;
    first.await.unwrap().unwrap();
    second.await.unwrap().unwrap();
    assert!(matches!(
        waiting.await.unwrap(),
        Err(StorageError::ShuttingDown)
    ));
    assert!(matches!(
        storage.write(big("f")).await,
        Err(StorageError::ShuttingDown)
    ));
    let ws = scope.workspace_id().as_uuid();
    assert_eq!(
        db.count("run_events WHERE workspace_id = {ws:UUID}", &[("ws", ws)])
            .await,
        2
    );
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn batches_spanning_many_partitions_are_split() {
    let db = TestDb::new().await;
    let scope = scope();
    // 150 runs, one per month: more partitions than one insert block may
    // hold (max_partitions_per_insert_block = 100).
    let events: Vec<RunEvent> = (0..150_i64)
        .map(|month| {
            let start = Timestamp::parse("2010-01-15T00:00:00Z")
                .unwrap()
                .saturating_add_micros(month * 31 * 86_400 * 1_000_000);
            let (trace, run) = root();
            event(
                identity(scope, trace, run, start),
                EventKind::Start,
                1,
                start,
                RunFields::default(),
            )
        })
        .collect();
    db.storage
        .write(WriteBatch::of_events(scope, events))
        .await
        .unwrap();
    let ws = scope.workspace_id().as_uuid();
    assert_eq!(
        db.count("runs_merged(workspace_id = {ws:UUID})", &[("ws", ws)])
            .await,
        150
    );
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn rows_of_another_workspace_are_refused() {
    let db = TestDb::new().await;
    let mine = scope();
    let theirs = WorkspaceScope::new(WorkspaceId::new_v7());
    let foreign = named_start(theirs, "intruder");
    let err = db
        .storage
        .write(WriteBatch::of_events(mine, vec![foreign]))
        .await
        .unwrap_err();
    assert!(matches!(err, StorageError::Invalid(_)), "{err:?}");
    assert_eq!(db.count("run_events", &[]).await, 0);
    // An empty batch is a no-op.
    db.storage.write(WriteBatch::new(mine)).await.unwrap();
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn feedback_and_attachments_are_written_with_events() {
    let db = TestDb::new().await;
    let scope = scope();
    let start = named_start(scope, "with extras");
    let run_identity = start.identity;
    let mut new = NewFeedback::new(FeedbackId::new_v7(), "quality");
    new.run_id = Some(run_identity.run_id);
    new.source_type = FeedbackSourceType::Model;
    let feedback = new.into_feedback(Timestamp::now(), 1).unwrap();
    let mut batch = WriteBatch::of_events(scope, vec![start]);
    batch.feedback.push(FeedbackWrite {
        feedback,
        deleted: false,
    });
    batch.attachments.push(RunAttachment {
        identity: run_identity,
        attachment: Attachment {
            name: "image.png".to_owned(),
            content_type: "image/png".to_owned(),
            size_bytes: 3,
            blake3: "a".repeat(64),
            blob_key: "attachments/x/2026/10/27/run/event/0".to_owned(),
        },
        seq: 1,
        received_at: Timestamp::now(),
    });
    batch.urgent = true;
    let started = Instant::now();
    db.storage.write(batch).await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));

    let ws = scope.workspace_id().as_uuid();
    let run = run_identity.run_id.as_uuid();
    assert_eq!(
        db.count(
            "feedback_v2 FINAL WHERE workspace_id = {ws:UUID} AND run_id = {run:UUID} AND key = 'quality'",
            &[("ws", ws), ("run", run)]
        )
        .await,
        1
    );
    let blake3: String = db
        .raw
        .query_raw("SELECT toString(blake3) FROM run_attachments FINAL WHERE run_id = {run:UUID}")
        .param("run", run.to_string())
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(blake3, "a".repeat(64));
    let _ = RunId::from_uuid(Uuid::nil());
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn inserts_never_go_through_the_servers_async_insert_buffer() {
    // ClickHouse 26.8 defaults to async_insert = 1, which would buffer
    // every group commit again on the server (50 to 200 ms more).
    let db = TestDb::new().await;
    let scope = scope();
    db.storage
        .write(WriteBatch::of_events(scope, vec![named_start(scope, "a")]))
        .await
        .unwrap();
    let batch = WriteBatch::of_events(scope, vec![named_start(scope, "b")]);
    db.storage.insert_unbatched(&batch, false).await.unwrap();
    db.raw.query("SYSTEM FLUSH LOGS").execute().await.unwrap();
    let settings: Vec<String> = db
        .raw
        .query(
            "SELECT Settings['async_insert'] FROM system.query_log \
             WHERE type = 'QueryFinish' AND query_kind = 'Insert' \
               AND has(databases, ?) AND event_date >= yesterday()",
        )
        .bind(&db.name)
        .fetch_all()
        .await
        .unwrap();
    assert!(settings.len() >= 2, "{settings:?}");
    assert!(settings.iter().all(|value| value == "0"), "{settings:?}");
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_burst_of_urgent_writes_shares_inserts() {
    // Single operations close their group at once, but take what is
    // queued behind them: 200 of them must not become 200 inserts.
    let db = TestDb::with_writer(WriterConfig {
        flush_interval: Duration::from_secs(3_600),
        max_concurrent_inserts: 1,
        ..WriterConfig::default()
    })
    .await;
    let storage = Arc::new(db.storage.clone());
    let scope = scope();
    let tasks: Vec<_> = (0..200)
        .map(|i| {
            let storage = Arc::clone(&storage);
            tokio::spawn(async move {
                let mut batch =
                    WriteBatch::of_events(scope, vec![named_start(scope, &format!("r{i}"))]);
                batch.urgent = true;
                storage.write(batch).await.unwrap();
            })
        })
        .collect();
    for task in tasks {
        task.await.unwrap();
    }
    db.raw.query("SYSTEM FLUSH LOGS").execute().await.unwrap();
    let inserts: u64 = db
        .raw
        .query(
            "SELECT count() FROM system.query_log \
             WHERE type = 'QueryFinish' AND query_kind = 'Insert' \
               AND has(tables, ?) AND event_date >= yesterday()",
        )
        .bind(format!("{}.run_events", db.name))
        .fetch_one()
        .await
        .unwrap();
    assert!(inserts <= 40, "{inserts} inserts for 200 writes");
    db.drop().await;
}
