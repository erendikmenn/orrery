//! B-2 operation counts and exact decode-memory admission boundaries.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

mod common;

use common::{Harness, chunked};
use orrery_core::ids::RunId;
use orrery_core::time::Timestamp;
use orrery_ingest::otlp::OtlpFormat;
use orrery_ingest::testing::{Multipart, otlp};
use orrery_ingest::{IngestConfig, IngestError, OtlpRequest, OtlpTransport};
use serde_json::json;

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_operation_cap_checks_json_multipart_and_tiny_spans() {
    let h = Harness::with_config(IngestConfig {
        max_operations: 2,
        ..IngestConfig::default()
    })
    .await;
    for multipart in [false, true] {
        for count in [2, 3] {
            let ids: Vec<_> = (0..count).map(|_| RunId::new_v7()).collect();
            let posts: Vec<_> = ids
                .iter()
                .map(|id| {
                    json!({"id": id.to_string(),
                "start_time": Timestamp::now().saturating_add_micros(-1_000_000).to_rfc3339(),
                "name": "admitted", "run_type": "chain", "inputs": {"boundary": count}})
                })
                .collect();
            let outcome = if multipart {
                let mut parts = Multipart::new();
                for (id, post) in ids.iter().zip(&posts) {
                    parts = parts.json(&format!("post.{id}"), post);
                }
                let content_type = parts.content_type();
                h.ingest
                    .multipart(
                        h.info("/langsmith/runs/multipart", Some(&content_type), None),
                        chunked(&parts.finish()),
                    )
                    .await
            } else {
                h.ingest
                    .batch(
                        h.info("/langsmith/runs/batch", Some("application/json"), None),
                        chunked(&serde_json::to_vec(&json!({"post": posts})).unwrap()),
                    )
                    .await
            };
            if count == 2 {
                let accepted = outcome.unwrap();
                assert_eq!((accepted.accepted, accepted.rejected), (2, 0));
            } else {
                assert!(matches!(
                    outcome,
                    Err(IngestError::TooManyOperations { limit: 2 })
                ));
            }
            for id in ids {
                let stored = h.run(id).await;
                if count == 2 {
                    let stored = stored.unwrap();
                    assert_eq!(stored.summary.name.as_deref(), Some("admitted"));
                    assert_eq!(
                        serde_json::from_str::<serde_json::Value>(&stored.inputs.unwrap().text)
                            .unwrap(),
                        json!({"boundary": 2})
                    );
                } else {
                    assert!(stored.is_none());
                }
            }
        }
    }
    // Empty protobuf spans occupy only a tag and a zero length each, but
    // they still consume operation slots before decoding validates IDs.
    for count in [2, 3] {
        let body = otlp::encode(&otlp::request(vec![], vec![otlp::Span::default(); count]));
        let outcome = h
            .ingest
            .otlp(
                OtlpRequest {
                    info: h.info("/v1/traces", Some("application/x-protobuf"), None),
                    transport: OtlpTransport::Http(OtlpFormat::Protobuf),
                    project: None,
                },
                chunked(&body),
            )
            .await;
        if count == 2 {
            let accepted = outcome.unwrap();
            assert_eq!((accepted.accepted, accepted.rejected), (0, 2));
            assert!(accepted.message.is_some());
        } else {
            assert!(matches!(
                outcome,
                Err(IngestError::TooManyOperations { limit: 2 })
            ));
        }
    }
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_decode_charge_at_budget_and_one_value_over() {
    // The initial streaming reservation is one MiB. One operation costs
    // 3 KiB and the first document has fourteen conservative JSON values,
    // two of them objects at 640 bytes more each: a whole number of the
    // budget's 1 KiB permits, or it would round up past this exact room.
    // One more array value adds 128 bytes beyond it.
    let budget = (1 << 20) + 3072 + 14 * 128 + 2 * 640;
    assert_eq!(budget % 1024, 0);
    for (body, fits) in [
        (
            br#"{"post":[{}],"ignored":[0,0,0,0,0,0,0,0,0]}"#.as_slice(),
            true,
        ),
        (
            br#"{"post":[{}],"ignored":[0,0,0,0,0,0,0,0,0,0]}"#.as_slice(),
            false,
        ),
    ] {
        let h = Harness::with_config(IngestConfig {
            buffer_bytes: budget,
            max_operations: 2,
            ..IngestConfig::default()
        })
        .await;
        let outcome = h
            .ingest
            .batch(
                h.info("/langsmith/runs/batch", Some("application/json"), None),
                chunked(body),
            )
            .await;
        let segments = h
            .blob
            .list_archive_segments(h.scope.workspace_id())
            .await
            .unwrap();
        if fits {
            let accepted = outcome.unwrap();
            assert_eq!((accepted.accepted, accepted.rejected), (0, 1));
            assert_eq!(segments.len(), 1);
            let records = h.blob.read_archive_segment(&segments[0]).await.unwrap();
            assert_eq!(records.len(), 1);
            assert_eq!(records[0].body, body);
        } else {
            assert!(
                matches!(outcome, Err(IngestError::ExpandsTooMuch { limit }) if limit == budget)
            );
            assert!(segments.is_empty());
        }
        h.drop().await;
    }
}
