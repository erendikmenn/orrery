//! C2 / F-007: immutable first filing across writers, deletion and replay.
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::too_many_lines)]
mod common;
use bytes::Bytes;
use common::{Harness, chunked};
use orrery_blob::ArchiveProtocol;
use orrery_core::{
    feedback::{FeedbackUpdate, NewFeedback, Score},
    ids::{FeedbackId, RunId},
    patch::Patch,
    time::Timestamp,
};
use orrery_ingest::{
    Ingest, IngestConfig, IngestStores,
    feedback::{FeedbackRequest, FeedbackWriter, StartWindow},
    testing::Multipart,
};
use orrery_meta::MetaStore;
use orrery_storage::{Storage as _, testing::TestClickHouse};
use serde_json::json;
use std::{sync::Arc, time::Duration};

fn writer(h: &Harness, meta: MetaStore) -> FeedbackWriter {
    FeedbackWriter::new(
        Arc::new(h.ch.storage.clone()),
        meta,
        Arc::clone(&h.archive),
        StartWindow {
            max_age: Duration::from_secs(400 * 86400),
            max_ahead: Duration::from_secs(86400),
        },
    )
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn recreation_and_reordered_replay_preserve_the_first_unfiled_identity() {
    let h = Harness::new().await;
    let writer = writer(&h, h.pg.meta.clone());
    let run = RunId::new_v7();
    let id = FeedbackId::new_v7();
    let raw = Bytes::from(json!({"id":id,"run_id":run,"key":"quality","score":0.5}).to_string());
    let request = FeedbackRequest {
        scope: h.scope,
        path: "/langsmith/feedback",
        content_type: Some("application/json"),
        content_encoding: None,
    };
    let first = writer.create_langsmith(request, raw.clone()).await.unwrap();
    assert_eq!(first.project_id, None);
    assert_eq!(first.run_start_time, None);
    let delete_path = format!("/langsmith/feedback/{id}");
    writer
        .delete_langsmith(
            FeedbackRequest {
                path: &delete_path,
                ..request
            },
            id,
        )
        .await
        .unwrap();
    assert!(
        h.ch.storage
            .get_feedback(&h.scope, id)
            .await
            .unwrap()
            .is_none()
    );
    let replacement = Bytes::from(
        json!({"id":id,"run_id":RunId::new_v7(),"key":"quality","score":0.75}).to_string(),
    );
    let recreated = writer
        .create_langsmith(request, replacement.clone())
        .await
        .unwrap();
    assert_eq!(recreated.created_at, first.created_at);
    assert_eq!(recreated.run_id, first.run_id);
    assert_eq!(recreated.project_id, first.project_id);
    assert_eq!(recreated.run_start_time, first.run_start_time);
    // A later run cannot move the already accepted filing, including replay.
    let start = Timestamp::now().saturating_add_micros(-1_000_000);
    h.ingest.create_run(h.info("/langsmith/runs",Some("application/json"),None),chunked(&serde_json::to_vec(&json!({"id":run,"start_time":start,"name":"late","run_type":"chain","session_name":"late-project"})).unwrap())).await.unwrap();
    let mut again = NewFeedback::new(id, "quality");
    again.run_id = Some(RunId::new_v7());
    let again = writer.create(&h.scope, again).await.unwrap();
    assert_eq!(again.created_at, first.created_at);
    assert_eq!(again.run_start_time, None);
    assert_eq!(again.trace_id, None);
    assert_eq!(again.run_id, Some(run));
    let original =
        h.ch.storage
            .get_feedback(&h.scope, id)
            .await
            .unwrap()
            .unwrap();
    let mut records = Vec::new();
    for key in h
        .blob
        .list_archive_segments(h.scope.workspace_id())
        .await
        .unwrap()
    {
        records.extend(h.blob.read_archive_segment(&key).await.unwrap());
    }
    for body in [&raw, &replacement] {
        assert!(records.iter().any(
            |r| r.envelope.protocol == ArchiveProtocol::LangsmithFeedback
                && r.envelope.feedback_materialized
                && r.body == body
        ));
    }
    assert_eq!(
        records
            .iter()
            .filter(|r| r.envelope.protocol == ArchiveProtocol::OrreryFeedback)
            .count(),
        4
    );
    let fresh = TestClickHouse::create().await;
    let replay = Ingest::start(
        IngestStores {
            storage: Arc::new(fresh.storage.clone()),
            meta: h.pg.meta.clone(),
            blob: h.blob.clone(),
            archive: Arc::clone(&h.archive),
        },
        IngestConfig::default(),
    );
    // Resolved companions keep identical keys and versions even out of order.
    let mut historical: Vec<_> = records
        .iter()
        .filter(|r| {
            matches!(
                r.envelope.protocol,
                ArchiveProtocol::LangsmithFeedback | ArchiveProtocol::LangsmithFeedbackDelete
            )
        })
        .cloned()
        .collect();
    historical.sort_by_key(|r| (r.envelope.received_at, r.envelope.seq_base));
    for record in &mut historical {
        record.envelope.mapping_rules = 3;
        record.envelope.feedback_materialized = false;
    }
    let historical_created = historical.last().unwrap().envelope.received_at;
    records.reverse();
    for record in records {
        replay.replay_record(record).await.unwrap();
    }
    let rebuilt = fresh
        .storage
        .get_feedback(&h.scope, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rebuilt, original);
    assert_eq!(rebuilt.version, original.version);
    replay.shutdown().await;
    fresh.drop().await;
    let old = TestClickHouse::create().await;
    let legacy = Ingest::start(
        IngestStores {
            storage: Arc::new(old.storage.clone()),
            meta: h.pg.meta.clone(),
            blob: h.blob.clone(),
            archive: Arc::clone(&h.archive),
        },
        IngestConfig::default(),
    );
    for record in historical {
        legacy.replay_record(record).await.unwrap();
    }
    let historical = old
        .storage
        .get_feedback(&h.scope, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(historical.created_at, historical_created);
    assert_ne!(historical.created_at, first.created_at);
    assert_ne!(historical.run_id, first.run_id);
    legacy.shutdown().await;
    old.drop().await;
    h.drop().await;
}

/// The stored `value` and `correction` of `id` as text.
async fn spellings(
    storage: &orrery_storage::ClickHouseStorage,
    h: &Harness,
    id: FeedbackId,
) -> (Option<String>, Option<String>) {
    let row = storage.get_feedback(&h.scope, id).await.unwrap().unwrap();
    (
        row.value.map(|v| v.to_string()),
        row.correction.map(|v| v.to_string()),
    )
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn replay_writes_the_number_spellings_the_live_write_stored() {
    let h = Harness::new().await;
    let writer = writer(&h, h.pg.meta.clone());
    let request = FeedbackRequest {
        scope: h.scope,
        path: "/langsmith/feedback",
        content_type: Some("application/json"),
        content_encoding: None,
    };
    let (first, second) = (FeedbackId::new_v7(), FeedbackId::new_v7());
    let run = RunId::new_v7();
    let body = |id: FeedbackId| {
        Bytes::from(format!(
            r#"{{"id":"{id}","run_id":"{run}","key":"k","value":{{"x":1e999999}},"correction":{{"x":1E+003}}}}"#
        ))
    };
    writer.create_langsmith(request, body(first)).await.unwrap();
    writer
        .create_langsmith(request, body(second))
        .await
        .unwrap();
    let patched = writer
        .update_langsmith(
            FeedbackRequest {
                path: &format!("/langsmith/feedback/{second}"),
                ..request
            },
            second,
            Bytes::from_static(br#"{"value":{"y":2.50E-1}}"#),
        )
        .await
        .unwrap();
    assert_eq!(patched.value.unwrap().to_string(), r#"{"y":2.50E-1}"#);
    let live = (
        spellings(&h.ch.storage, &h, first).await,
        spellings(&h.ch.storage, &h, second).await,
    );
    assert_eq!(
        live.0,
        (
            Some(r#"{"x":1e999999}"#.to_owned()),
            Some(r#"{"x":1E+003}"#.to_owned())
        )
    );

    let fresh = TestClickHouse::create().await;
    let replay = Ingest::start(
        IngestStores {
            storage: Arc::new(fresh.storage.clone()),
            meta: h.pg.meta.clone(),
            blob: h.blob.clone(),
            archive: Arc::clone(&h.archive),
        },
        IngestConfig {
            commit_deadline: Duration::ZERO,
            ..IngestConfig::default()
        },
    );
    let mut records = Vec::new();
    for segment in h
        .blob
        .list_archive_segments(h.scope.workspace_id())
        .await
        .unwrap()
    {
        records.extend(h.blob.read_archive_segment(&segment).await.unwrap());
    }
    for record in records {
        replay.replay_record(record).await.unwrap();
    }
    let rebuilt = (
        spellings(&fresh.storage, &h, first).await,
        spellings(&fresh.storage, &h, second).await,
    );
    assert_eq!(rebuilt, live);
    replay.shutdown().await;
    fresh.drop().await;
    h.drop().await;
}

// On several threads, as the server runs: the collector then races the
// request, which a single-threaded runtime hides.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs containers: just test-integration"]
async fn the_companions_of_a_feedback_chunk_are_archived_together() {
    let h = Harness::new().await;
    let mut body = Multipart::new();
    for _ in 0..1_000 {
        let id = FeedbackId::new_v7();
        body = body.json(
            &format!("feedback.{id}"),
            &json!({"run_id": RunId::new_v7(), "key": "quality", "score": 0.5}),
        );
    }
    let content_type = body.content_type();
    let raw = body.finish();
    let outcome = h
        .ingest
        .multipart(
            h.info("/langsmith/runs/multipart", Some(&content_type), None),
            chunked(&raw),
        )
        .await
        .unwrap();
    assert_eq!(outcome.feedback, 1_000);
    let segments = h
        .blob
        .list_archive_segments(h.scope.workspace_id())
        .await
        .unwrap();
    let mut records = 0;
    for segment in &segments {
        records += h.blob.read_archive_segment(segment).await.unwrap().len();
    }
    assert_eq!(records, 1_001);
    // One write of a segment each 32 records took 3,000 entries a second.
    // The chunk is one segment, a second one only if a receive hour ended
    // inside it, and the raw request may be written on its own.
    assert!(segments.len() <= 3, "{} segments", segments.len());
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn independent_single_connection_writers_and_multipart_share_first_filing() {
    let h = Harness::new().await;
    let mut config = h.pg.config.clone();
    config.max_connections = 1;
    let a_meta = MetaStore::new(orrery_meta::connect(&config).await.unwrap());
    let b_meta = MetaStore::new(orrery_meta::connect(&config).await.unwrap());
    let a = writer(&h, a_meta.clone());
    let b = writer(&h, b_meta.clone());
    let id = FeedbackId::new_v7();
    let mut first = NewFeedback::new(id, "quality");
    first.run_id = Some(RunId::new_v7());
    let mut other = first.clone();
    other.run_id = Some(RunId::new_v7());
    let body = Multipart::new().json(
        &format!("feedback.{id}"),
        &json!({"run_id":RunId::new_v7(),"key":"quality","score":0.9}),
    );
    let content_type = body.content_type();
    let raw = body.finish();
    let work = async {
        tokio::join!(
            a.create(&h.scope, first),
            b.create(&h.scope, other),
            h.ingest.multipart(
                h.info("/langsmith/runs/multipart", Some(&content_type), None),
                chunked(&raw)
            )
        )
    };
    let (one, two, batch) = tokio::time::timeout(Duration::from_secs(10), Box::pin(work))
        .await
        .unwrap();
    let one = one.unwrap();
    let two = two.unwrap();
    assert_eq!(batch.unwrap().feedback, 1);
    assert_eq!(one.created_at, two.created_at);
    assert_eq!(one.run_id, two.run_id);
    let stored =
        h.ch.storage
            .get_feedback(&h.scope, id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(stored.created_at, one.created_at);
    assert_eq!(stored.run_id, one.run_id);
    let update = FeedbackUpdate {
        score: Patch::Set(Score::Number(0.8)),
        ..FeedbackUpdate::default()
    };
    let changed = tokio::time::timeout(Duration::from_secs(5), a.update(&h.scope, id, update))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(changed.created_at, one.created_at);
    assert_eq!(changed.run_id, one.run_id);
    a_meta.close().await;
    b_meta.close().await;
    h.drop().await;
}
