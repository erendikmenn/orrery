//! O2: replay preserves evidence while physical row diagnostics may grow.
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::too_many_lines)]
mod common;
use common::{Harness, chunked};
use orrery_blob::ArchiveProtocol;
use orrery_core::{
    ids::RunId,
    query::{RunQuery, TimeRange},
    time::Timestamp,
};
use orrery_ingest::{Ingest, IngestConfig, IngestStores, OtlpRequest, OtlpTransport, Replayed};
use orrery_ingest::{otlp::OtlpFormat, testing::otlp};
use orrery_storage::{Storage as _, testing::TestClickHouse};
use serde_json::json;
use std::sync::Arc;

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn repeated_update_and_otlp_replay_changes_only_physical_counts_on_both_views() {
    let h = Harness::new().await;
    let start = Timestamp::now().saturating_add_micros(-10_000_000);
    let id = RunId::new_v7();
    h.ingest.create_run(h.info("/langsmith/runs",Some("application/json"),None),chunked(&serde_json::to_vec(&json!({"id":id,"start_time":start,"name":"before","run_type":"chain","session_name":"replay"})).unwrap())).await.unwrap();
    h.ingest
        .update_run(
            h.info(
                &format!("/langsmith/runs/{id}"),
                Some("application/json"),
                None,
            ),
            id,
            chunked(
                &serde_json::to_vec(&json!({"name":"winner","outputs":{"answer":42}})).unwrap(),
            ),
        )
        .await
        .unwrap();
    let sid = otlp::span_id();
    let tid = otlp::trace_id();
    let otlp_id = otlp::run_id(tid, sid);
    let req = otlp::request(
        vec![],
        vec![otlp::span(
            tid,
            sid,
            None,
            "otlp",
            start,
            None,
            otlp::attributes(&[
                ("input.value", json!("{\"n\":1E003}")),
                ("input.mime_type", json!("application/json")),
            ]),
        )],
    );
    h.ingest
        .otlp(
            OtlpRequest {
                info: h.info("/v1/traces", Some("application/x-protobuf"), None),
                transport: OtlpTransport::Http(OtlpFormat::Protobuf),
                project: Some(b"replay"),
            },
            chunked(&otlp::encode(&req)),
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
    assert_eq!(records.len(), 3);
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
    for record in &records {
        assert_eq!(
            replay.replay_record(record.clone()).await.unwrap(),
            Replayed::Written
        );
    }
    let ids = [id, otlp_id];
    let mut original = Vec::new();
    for id in ids {
        let before = h.run(id).await.unwrap();
        assert_eq!(
            fresh
                .storage
                .get_run(&h.scope, id, None)
                .await
                .unwrap()
                .unwrap(),
            before
        );
        original.push(before);
    }
    let query = RunQuery::new(
        vec![h.project("replay").await.unwrap()],
        TimeRange {
            from: start.saturating_add_micros(-1),
            to: start.saturating_add_micros(1),
        },
    );
    let original_page = h.ch.storage.query_runs(&h.scope, &query).await.unwrap();
    assert_eq!(original_page.items.len(), 2);
    for multiplicity in 1..=2 {
        for record in &records {
            if record.envelope.protocol == ArchiveProtocol::LangsmithRun {
                continue;
            }
            assert_eq!(
                replay.replay_record(record.clone()).await.unwrap(),
                Replayed::Written
            );
            assert_eq!(
                h.ingest.replay_record(record.clone()).await.unwrap(),
                Replayed::Written
            );
        }
        for storage in [&fresh.storage, &h.ch.storage] {
            for before in &original {
                let mut after = storage
                    .get_run(&h.scope, before.summary.id, None)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    after.summary.event_count,
                    before.summary.event_count + multiplicity
                );
                after.summary.event_count = before.summary.event_count;
                assert_eq!(
                    &after, before,
                    "all customer fields and event/receive extrema remain identical"
                );
            }
            let mut page = storage.query_runs(&h.scope, &query).await.unwrap();
            for (after, before) in page.items.iter_mut().zip(&original_page.items) {
                assert_eq!(after.event_count, before.event_count + multiplicity);
                after.event_count = before.event_count;
                assert_eq!(after, before);
            }
        }
    }
    replay.shutdown().await;
    fresh.drop().await;
    h.drop().await;
}
