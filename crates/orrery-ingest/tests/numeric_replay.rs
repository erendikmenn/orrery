//! Historical and current numeric mappings replay into fresh real stores.
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::too_many_lines)]
mod common;
use common::{Harness, chunked};
use orrery_core::{ids::RunId, time::Timestamp};
use orrery_ingest::otlp::OtlpFormat;
use orrery_ingest::testing::{Multipart, otlp};
use orrery_ingest::{Ingest, IngestConfig, IngestStores, OtlpRequest, OtlpTransport, Replayed};
use orrery_storage::{Storage as _, testing::TestClickHouse};
use serde_json::json;
use std::sync::Arc;

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn recorded_mapping_controls_numbers_across_transports_without_rewriting_archives() {
    let h = Harness::new().await;
    let start = Timestamp::now().saturating_add_micros(-10_000_000);
    let exact = r#"{"big":18446744073709551617,"n":-0,"z":1E003}"#;
    let legacy = r#"{"big":1.8446744073709552e+19,"n":-0.0,"z":1000.0}"#;
    let mut ids = Vec::new();
    for transport in 0..3 {
        let id = RunId::new_v7();
        ids.push(id);
        let mut event = json!({"id":id,"start_time":start,"name":"numeric","run_type":"llm","session_name":"numbers"});
        event["outputs"] = json!({"usage_metadata":{"input_tokens":3.0,"output_tokens":2.0}});
        event["inputs"] = orrery_core::json::parse(exact).unwrap();
        match transport {
            0 => {
                h.ingest
                    .create_run(
                        h.info("/langsmith/runs", Some("application/json"), None),
                        chunked(&serde_json::to_vec(&event).unwrap()),
                    )
                    .await
                    .unwrap();
            }
            1 => {
                h.ingest
                    .batch(
                        h.info("/langsmith/runs/batch", Some("application/json"), None),
                        chunked(
                            &serde_json::to_vec(&serde_json::Value::Object(
                                serde_json::Map::from_iter([(
                                    "post".into(),
                                    serde_json::Value::Array(vec![event]),
                                )]),
                            ))
                            .unwrap(),
                        ),
                    )
                    .await
                    .unwrap();
            }
            _ => {
                let body = Multipart::new().json(&format!("post.{id}"), &event).part(
                    &format!("post.{id}.inputs"),
                    "application/json",
                    exact.as_bytes(),
                );
                h.ingest
                    .multipart(
                        h.info(
                            "/langsmith/runs/multipart",
                            Some(&body.content_type()),
                            None,
                        ),
                        chunked(&body.finish()),
                    )
                    .await
                    .unwrap();
            }
        }
    }
    let sid = otlp::span_id();
    let tid = otlp::trace_id();
    ids.push(otlp::run_id(tid, sid));
    let req = otlp::request(
        vec![],
        vec![otlp::span(
            tid,
            sid,
            None,
            "numeric",
            start,
            None,
            otlp::attributes(&[
                ("input.value", json!(exact)),
                ("openinference.span.kind", json!("LLM")),
                ("gen_ai.usage.input_tokens", json!(9_007_199_254_740_994.0)),
                ("input.mime_type", json!("application/json")),
            ]),
        )],
    );
    h.ingest
        .otlp(
            OtlpRequest {
                info: h.info("/v1/traces", Some("application/x-protobuf"), None),
                transport: OtlpTransport::Http(OtlpFormat::Protobuf),
                project: Some(b"numbers"),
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
    assert_eq!(records.len(), 4);
    assert!(records.iter().all(|r| {
        // Each protocol family counts its own versions.
        let current = if r.envelope.protocol == orrery_blob::ArchiveProtocol::OtlpHttpProtobuf {
            orrery_ingest::otlp::MAPPING_RULES
        } else {
            orrery_ingest::pipeline::MAPPING_RULES
        };
        r.envelope.mapping_rules == current
    }));
    for (version, expected) in [(3, exact), (2, exact), (1, legacy)] {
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
        for record in &records {
            let mut recorded = record.clone();
            recorded.envelope.mapping_rules = version;
            assert!(matches!(
                replay.replay_record(recorded).await.unwrap(),
                Replayed::Written
            ));
        }
        for id in &ids {
            let run = fresh
                .storage
                .get_run(&h.scope, *id, None)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(run.inputs.unwrap().text, expected);
            let expected_count = if version < 3 {
                None
            } else if *id == *ids.last().unwrap() {
                Some(9_007_199_254_740_994)
            } else {
                Some(3)
            };
            assert_eq!(run.summary.tokens.prompt_tokens, expected_count);
        }
        let mut unknown = records[0].clone();
        unknown.envelope.mapping_rules = 99;
        assert!(matches!(
            replay.replay_record(unknown).await.unwrap(),
            Replayed::Skipped(_)
        ));
        replay.shutdown().await;
        fresh.drop().await;
    }
    for id in ids {
        assert_eq!(h.run(id).await.unwrap().inputs.unwrap().text, exact);
    }
    let mut unchanged = Vec::new();
    for segment in h
        .blob
        .list_archive_segments(h.scope.workspace_id())
        .await
        .unwrap()
    {
        unchanged.extend(h.blob.read_archive_segment(&segment).await.unwrap());
    }
    assert_eq!(unchanged, records);
    h.drop().await;
}
