//! The live trace fence and tombstones (`docs/contracts/data-model.md`
//! section 4.4, ADR 0034), against real ClickHouse and Postgres: a fenced
//! trace takes no late span, patch, deferred update or feedback entry on
//! live ingest, and replay honours the tombstone per operation, whatever
//! the receive order.

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::too_many_lines
)]

mod common;

use std::sync::Arc;

use orrery_blob::{Tombstone, TombstoneKind};
use orrery_core::ids::{FeedbackId, RunId, TraceId};
use orrery_core::time::Timestamp;
use orrery_ingest::otlp::OtlpFormat;
use orrery_ingest::testing::dotted_order;
use orrery_ingest::testing::otlp::{
    attributes, encode, request, run_id, span, span_id, trace, trace_id,
};
use orrery_ingest::{
    Ingest, IngestConfig, IngestStores, OtlpRequest, OtlpTransport, RejectReason, ReplayMode,
};
use orrery_storage::Storage as _;
use orrery_storage::testing::TestClickHouse;
use serde_json::{Value, json};

use crate::common::{Harness, chunked};

fn at() -> Timestamp {
    Timestamp::now().saturating_add_micros(-1_000_000)
}

async fn fence(h: &Harness, traces: &[TraceId]) {
    h.pg.meta
        .trace_deletions()
        .fence(&h.scope, None, traces, "test", Timestamp::now())
        .await
        .unwrap();
    h.ingest.fence_traces(&h.scope, traces);
}

async fn send_span(ingest: &Ingest, h: &Harness, t: [u8; 16], name: &str) -> RunId {
    let s = span_id();
    let when = at();
    let body = encode(&request(
        vec![],
        vec![span(t, s, None, name, when, Some(when), attributes(&[]))],
    ));
    ingest
        .otlp(
            OtlpRequest {
                info: h.info(
                    "/v1/traces",
                    Some(OtlpFormat::Protobuf.content_type()),
                    None,
                ),
                transport: OtlpTransport::Http(OtlpFormat::Protobuf),
                project: None,
            },
            chunked(&body),
        )
        .await
        .unwrap();
    run_id(t, s)
}

fn post(id: RunId, start: Timestamp, name: &str) -> Value {
    json!({
        "id": id.to_string(), "trace_id": id.to_string(), "name": name,
        "run_type": "chain", "start_time": start.to_rfc3339(),
        "dotted_order": dotted_order(None, start, id), "session_name": "fence",
    })
}

fn patch(id: RunId, start: Timestamp) -> Value {
    json!({
        "id": id.to_string(), "trace_id": id.to_string(),
        "dotted_order": dotted_order(None, start, id), "session_name": "fence",
        "end_time": Timestamp::now().to_rfc3339(), "outputs": {"answer": 42},
    })
}

async fn batch(h: &Harness, posts: Vec<Value>, patches: Vec<Value>) {
    let body = serde_json::to_vec(&json!({"post": posts, "patch": patches})).unwrap();
    h.ingest
        .batch(
            h.info("/langsmith/runs/batch", Some("application/json"), None),
            chunked(&body),
        )
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn fenced_traces_take_no_more_spans_or_runs() {
    let h = Harness::new().await;
    // OTLP: a span after the delete is dropped and counted.
    let t = trace_id();
    let before = send_span(&h.ingest, &h, t, "before").await;
    fence(&h, &[trace(t)]).await;
    let late = send_span(&h.ingest, &h, t, "late").await;
    assert!(h.run(before).await.is_some());
    assert!(h.run(late).await.is_none());
    assert_eq!(h.ingest.counters().rejected(RejectReason::TraceDeleted), 1);

    // LangSmith: a create and a patch naming the deleted trace are dropped.
    let start = at();
    let id = RunId::new_v7();
    let fenced_trace = TraceId::from_uuid(id.as_uuid());
    fence(&h, &[fenced_trace]).await;
    batch(&h, vec![post(id, start, "gone")], vec![patch(id, start)]).await;
    assert!(h.run(id).await.is_none());
    assert_eq!(h.ingest.counters().rejected(RejectReason::TraceDeleted), 3);

    // Another trace of the workspace goes through.
    let other = RunId::new_v7();
    batch(&h, vec![post(other, start, "kept")], Vec::new()).await;
    assert!(h.run(other).await.is_some());
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_deferred_update_of_a_fenced_trace_never_reaches_default() {
    let h = Harness::new().await;
    let start = at();
    let id = RunId::new_v7();
    // Its create never comes: the update is deferred (no project yet).
    let body = serde_json::to_vec(&json!({"patch": [{
        "id": id.to_string(), "trace_id": id.to_string(),
        "dotted_order": dotted_order(None, start, id),
        "end_time": Timestamp::now().to_rfc3339(),
    }]}))
    .unwrap();
    let outcome = h
        .ingest
        .batch(
            h.info("/langsmith/runs/batch", Some("application/json"), None),
            chunked(&body),
        )
        .await
        .unwrap();
    assert_eq!(outcome.deferred, 1);
    fence(&h, &[TraceId::from_uuid(id.as_uuid())]).await;
    // The final pass writes everything left: the fenced update is dropped.
    h.ingest.shutdown().await;
    assert!(h.run(id).await.is_none());
    h.ingest.shutdown().await;
    h.archive.shutdown().await;
    h.ch.drop().await;
    h.pg.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn feedback_on_a_fenced_trace_is_refused() {
    let h = Harness::new().await;
    let start = at();
    let id = RunId::new_v7();
    batch(&h, vec![post(id, start, "fb")], Vec::new()).await;
    let trace_id = TraceId::from_uuid(id.as_uuid());
    fence(&h, &[trace_id]).await;
    let body = orrery_ingest::testing::Multipart::new();
    let content_type = body.content_type();
    let fb_id = FeedbackId::new_v7();
    let payload = body
        .json(
            &format!("feedback.{fb_id}"),
            &json!({"id": fb_id.to_string(), "run_id": id.to_string(), "key": "score", "score": 1}),
        )
        .finish();
    h.ingest
        .multipart(
            h.info("/langsmith/runs/multipart", Some(&content_type), None),
            chunked(&payload),
        )
        .await
        .unwrap();
    assert_eq!(
        h.ingest.counters().rejected(RejectReason::TraceDeleted),
        1,
        "{:?}",
        h.ingest.counters()
    );
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn replay_skips_tombstoned_traces_per_operation_in_any_order() {
    let h = Harness::new().await;
    let start = at();
    // One batch mixes a doomed trace and one that stays; their positions
    // decide the `seq` of what replays.
    let doomed = RunId::new_v7();
    let kept = RunId::new_v7();
    batch(
        &h,
        vec![post(doomed, start, "doomed"), post(kept, start, "kept")],
        Vec::new(),
    )
    .await;
    let kept_before = h.run(kept).await.unwrap();

    // A late OTLP span of the doomed trace was archived before the delete.
    let t = doomed.as_uuid().into_bytes();
    send_span(&h.ingest, &h, t, "archived-late").await;

    h.blob
        .put_tombstone(
            h.scope.workspace_id(),
            &Tombstone {
                kind: TombstoneKind::Traces,
                project_id: None,
                trace_ids: vec![TraceId::from_uuid(doomed.as_uuid())],
                run_ids: Vec::new(),
                deleted_at: Timestamp::now(),
                hours: Vec::new(),
                created_before: None,
            },
        )
        .await
        .unwrap();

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
    let report = replay
        .replay_workspace(h.scope.workspace_id(), ReplayMode::Fresh)
        .await
        .unwrap();
    assert_eq!(report.written, 2, "{report:?}");
    assert!(
        fresh
            .storage
            .get_run(&h.scope, doomed, None)
            .await
            .unwrap()
            .is_none()
    );
    let kept_after = fresh
        .storage
        .get_run(&h.scope, kept, None)
        .await
        .unwrap()
        .unwrap();
    // The operation beside the tombstoned one keeps its identity and values.
    assert_eq!(kept_after.summary.name, kept_before.summary.name);
    replay.shutdown().await;
    fresh.drop().await;
    h.drop().await;
}
