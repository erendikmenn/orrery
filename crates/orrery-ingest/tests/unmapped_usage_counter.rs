//! `ingest_unmapped_usage_spans_total` (`docs/architecture.md` section 15,
//! data-model 4.2 rule 8): a live OTLP span that reports a token count and
//! reaches the `chain` default is counted once; a replay counts nothing. The
//! counter is process-wide, so this binary holds this one test.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod common;
use std::sync::Arc;

use common::{Harness, chunked};
use orrery_core::metrics::metrics;
use orrery_core::time::Timestamp;
use orrery_ingest::otlp::OtlpFormat;
use orrery_ingest::testing::otlp::{attributes, encode, request, span, span_id, trace_id};
use orrery_ingest::{Ingest, IngestConfig, IngestStores, OtlpRequest, OtlpTransport, Replayed};
use orrery_storage::testing::TestClickHouse;
use serde_json::json;

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn live_spans_with_usage_that_reach_the_default_are_counted() {
    let h = Harness::new().await;
    let now = Timestamp::now();
    let at = |seconds: i64| now.saturating_add_micros(-seconds * 1_000_000);
    let trace_bytes = trace_id();
    let (wrapper, call, plain) = (span_id(), span_id(), span_id());
    let export = request(
        attributes(&[("service.name", json!("svc"))]),
        vec![
            // A wrapper with its calls' summed usage and no operation name.
            span(
                trace_bytes,
                wrapper,
                None,
                "agent run",
                at(10),
                Some(at(2)),
                attributes(&[
                    ("gen_ai.usage.input_tokens", json!(208)),
                    ("gen_ai.usage.output_tokens", json!(31)),
                ]),
            ),
            span(
                trace_bytes,
                call,
                Some(wrapper),
                "chat m",
                at(9),
                Some(at(3)),
                attributes(&[
                    ("gen_ai.operation.name", json!("chat")),
                    ("gen_ai.usage.input_tokens", json!(208)),
                    ("gen_ai.usage.output_tokens", json!(31)),
                ]),
            ),
            span(
                trace_bytes,
                plain,
                Some(wrapper),
                "step",
                at(8),
                Some(at(7)),
                attributes(&[]),
            ),
        ],
    );
    let before = metrics().ingest_unmapped_usage_spans.get();
    h.ingest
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
            chunked(&encode(&export)),
        )
        .await
        .unwrap();
    assert_eq!(metrics().ingest_unmapped_usage_spans.get(), before + 1);

    // Replaying the same record counts nothing.
    let mut records = Vec::new();
    for segment in h
        .blob
        .list_archive_segments(h.scope.workspace_id())
        .await
        .unwrap()
    {
        records.extend(h.blob.read_archive_segment(&segment).await.unwrap());
    }
    assert_eq!(records.len(), 1);
    let fresh = TestClickHouse::create().await;
    let replay = Ingest::start(
        IngestStores {
            storage: Arc::new(fresh.storage.clone()),
            meta: h.pg.meta.clone(),
            blob: h.blob.clone(),
            archive: Arc::clone(&h.archive),
        },
        IngestConfig {
            commit_deadline: std::time::Duration::ZERO,
            ..IngestConfig::default()
        },
    );
    assert_eq!(
        replay.replay_record(records[0].clone()).await.unwrap(),
        Replayed::Written
    );
    replay.shutdown().await;
    assert_eq!(metrics().ingest_unmapped_usage_spans.get(), before + 1);
    fresh.drop().await;
    h.drop().await;
}
