//! Producer profiles (OTLP mapping rules 7, data-model 4.2 rule 7, ADR 0037):
//! a record keeps the rules it was archived under, so a record of rules 6
//! replays its native model calls as chains, the same way every time.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod common;
use std::sync::Arc;

use common::{Harness, chunked};
use orrery_blob::ArchiveRecord;
use orrery_core::time::Timestamp;
use orrery_ingest::otlp::OtlpFormat;
use orrery_ingest::testing::otlp::{
    InstrumentationScope, attributes, encode, request, run_id, span, span_id, trace_id,
};
use orrery_ingest::{Ingest, IngestConfig, IngestStores, OtlpRequest, OtlpTransport, Replayed};
use orrery_storage::{Storage as _, testing::TestClickHouse};
use serde_json::json;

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
    // Each process loads the prices before it prices anything.
    assert!(replay.reload_prices().await.unwrap() > 0);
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
async fn a_records_version_decides_whether_a_native_call_is_a_model_run() {
    let h = Harness::new().await;
    assert!(h.ingest.reload_prices().await.unwrap() > 0);
    let now = Timestamp::now();
    let at = |seconds: i64| now.saturating_add_micros(-seconds * 1_000_000);
    let trace_bytes = trace_id();
    let (interaction, call) = (span_id(), span_id());
    let mut export = request(
        attributes(&[("service.name", json!("claude-code"))]),
        vec![
            span(
                trace_bytes,
                interaction,
                None,
                "claude_code.interaction",
                at(10),
                Some(at(2)),
                attributes(&[("span.type", json!("interaction"))]),
            ),
            span(
                trace_bytes,
                call,
                Some(interaction),
                "claude_code.llm_request",
                at(9),
                Some(at(3)),
                attributes(&[
                    ("span.type", json!("llm_request")),
                    ("gen_ai.request.model", json!("claude-haiku-5-5")),
                    ("input_tokens", json!(4)),
                    ("cache_read_tokens", json!(3_484)),
                    ("cache_creation_tokens", json!(9_325)),
                    ("output_tokens", json!(300)),
                    ("ttft_ms", json!(662)),
                ]),
            ),
        ],
    );
    export.resource_spans[0].scope_spans[0].scope = Some(InstrumentationScope {
        name: bytes::Bytes::from_static(b"com.anthropic.claude_code.tracing"),
        ..InstrumentationScope::default()
    });
    let body = encode(&export);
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
            chunked(&body),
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
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].envelope.mapping_rules, 9);
    let model_run = h.run(run_id(trace_bytes, call)).await.unwrap();
    assert_eq!(model_run.summary.run_type.unwrap().as_str(), "llm");
    assert_eq!(model_run.summary.tokens.prompt_tokens, Some(12_813));

    // The version in force reproduces what ingest stored.
    let stored = h.ch.run_event_rows().await;
    let current = replayed(&h, &records, orrery_ingest::otlp::MAPPING_RULES).await;
    assert_eq!(current.run_event_rows().await, stored);
    current.drop().await;

    // Rules 6 had no producer table: the call is a chain, its own token names
    // read nothing, and the trace rolls up no tokens. Every replay agrees.
    let old = replayed(&h, &records, 6).await;
    let rows = old.run_event_rows().await;
    assert_ne!(rows, stored);
    for id in [call, interaction] {
        let run = old
            .storage
            .get_run(&h.scope, run_id(trace_bytes, id), None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(run.summary.run_type.unwrap().as_str(), "chain");
        assert!(run.summary.tokens.is_empty());
        assert_eq!(run.summary.first_token_time, None);
    }
    let again = replayed(&h, &records, 6).await;
    assert_eq!(again.run_event_rows().await, rows);
    again.drop().await;
    old.drop().await;
    h.drop().await;
}
