//! B-2 ingest order, null, duplicate and malformed-neighbor controls.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

mod common;

use common::{Harness, chunked};
use orrery_core::ids::RunId;
use orrery_core::run::RunStatus;
use orrery_core::time::Timestamp;
use orrery_ingest::testing::{Multipart, dotted_order};
use orrery_ingest::{IngestError, RejectReason};
use serde_json::{Value, json};

fn run(id: RunId, start: Timestamp) -> Value {
    json!({
        "id": id, "trace_id": id, "dotted_order": dotted_order(None,start,id),
        "start_time": start.to_rfc3339(), "session_name": "acceptance-custom",
        "name": "original", "run_type": "chain", "inputs": {"text": "a\u{0}b"},
        "tags": ["keep"], "extra": {"metadata": {"keep": "value"}}
    })
}

async fn batch(h: &Harness, body: &Value) -> orrery_ingest::IngestOutcome {
    h.ingest
        .batch(
            h.info("/runs/batch", Some("application/json"), None),
            chunked(&serde_json::to_vec(body).unwrap()),
        )
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_reverse_multipart_order_cannot_restore_post_fields_or_default_project() {
    let h = Harness::new().await;
    for patch_first in [false, true] {
        let id = RunId::new_v7();
        let start = Timestamp::now().saturating_add_micros(-5_000_000);
        let mut post = run(id, start);
        // Explicit dotted-order identity wins over a submillisecond field discrepancy.
        post["start_time"] = json!(start.saturating_add_micros(1).to_rfc3339());
        let patch = json!({"id":id,"name":"end wins","end_time":Timestamp::now().to_rfc3339(),
            "outputs":{"answer":42}});
        let parts = if patch_first {
            Multipart::new()
                .json(&format!("patch.{id}"), &patch)
                .json(&format!("post.{id}"), &post)
        } else {
            Multipart::new()
                .json(&format!("post.{id}"), &post)
                .json(&format!("patch.{id}"), &patch)
        };
        let ct = parts.content_type();
        let outcome = h
            .ingest
            .multipart(
                h.info("/runs/multipart", Some(&ct), None),
                chunked(&parts.finish()),
            )
            .await
            .unwrap();
        assert_eq!((outcome.accepted, outcome.rejected), (2, 0));
        let stored = h.run(id).await.unwrap();
        assert_eq!(stored.summary.name.as_deref(), Some("end wins"));
        assert_eq!(stored.summary.start_time, start);
        assert_ne!(stored.summary.start_time, start.saturating_add_micros(1));
        assert_eq!(stored.summary.status, RunStatus::Success);
        assert_eq!(
            stored.summary.project_id,
            h.project("acceptance-custom").await.unwrap()
        );
        assert_ne!(Some(stored.summary.project_id), h.project("default").await);
        assert_eq!(
            serde_json::from_str::<Value>(&stored.outputs.unwrap().text).unwrap(),
            json!({"answer":42})
        );
        assert_eq!(stored.summary.event_count, 2);
    }
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_null_patch_cannot_clear_stored_fields_or_reopen_coalesced_start() {
    let h = Harness::new().await;
    let id = RunId::new_v7();
    let start = Timestamp::now().saturating_add_micros(-5_000_000);
    let end = start.saturating_add_micros(1_000_000);
    let mut post = run(id, start);
    post["end_time"] = json!(end.to_rfc3339());
    batch(&h, &json!({"post":[post]})).await;
    let original = h.run(id).await.unwrap();
    assert!(original.has_start);
    assert_eq!(original.summary.status, RunStatus::Success);
    let patch = json!({"id":id,"name":null,"run_type":null,"tags":null,"session_id":null,
        "parent_run_id":null,"end_time":null,"inputs":null,"extra":null});
    batch(&h, &json!({"patch":[patch]})).await;
    let stored = h.run(id).await.unwrap();
    assert_eq!(stored.summary.name, original.summary.name);
    assert_eq!(stored.summary.run_type, original.summary.run_type);
    assert_eq!(stored.summary.tags, original.summary.tags);
    assert_eq!(stored.summary.metadata, original.summary.metadata);
    assert_eq!(stored.inputs, original.inputs);
    assert_eq!(stored.summary.project_id, original.summary.project_id);
    assert_eq!(stored.summary.end_time, Some(end));
    assert_eq!(stored.summary.status, RunStatus::Success);
    assert_eq!(stored.summary.event_count, 2);
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_duplicate_and_invalid_creates_cannot_overwrite_or_drop_valid_neighbors() {
    let h = Harness::new().await;
    for multipart in [false, true] {
        let id = RunId::new_v7();
        let good = RunId::new_v7();
        let invalid = RunId::new_v7();
        let start = Timestamp::now().saturating_add_micros(-5_000_000);
        let first = run(id, start);
        let mut duplicate = first.clone();
        duplicate["name"] = json!("must not replace original");
        duplicate["inputs"] = json!({"text":"lost suffix"});
        let mut bad = run(invalid, start);
        bad["name"] = json!(17);
        let survivor = run(good, start);
        // A previous request populates the identity cache, independently of
        // whether the next duplicate is represented as JSON or multipart.
        batch(&h, &json!({"post":[first]})).await;
        let outcome = if multipart {
            let parts = Multipart::new()
                .json(&format!("post.{id}"), &duplicate)
                .json(&format!("post.{invalid}"), &bad)
                .json(&format!("post.{good}"), &survivor);
            let ct = parts.content_type();
            h.ingest
                .multipart(
                    h.info("/runs/multipart", Some(&ct), None),
                    chunked(&parts.finish()),
                )
                .await
                .unwrap()
        } else {
            batch(&h, &json!({"post":[duplicate,bad,survivor]})).await
        };
        assert_eq!(
            (outcome.accepted, outcome.rejected, outcome.duplicates),
            (1, 1, 1)
        );
        let stored = h.run(id).await.unwrap();
        assert_eq!(stored.summary.name.as_deref(), Some("original"));
        assert_eq!(stored.summary.event_count, 1);
        let inputs = stored.inputs.unwrap().text;
        assert_eq!(
            serde_json::from_str::<Value>(&inputs).unwrap(),
            json!({"text":"a\u{0}b"})
        );
        assert!(inputs.contains(r"\u0000"));
        assert!(h.run(invalid).await.is_none());
        assert_eq!(
            h.run(good).await.unwrap().summary.name.as_deref(),
            Some("original")
        );
    }
    assert_eq!(h.ingest.counters().rejected(RejectReason::InvalidField), 2);
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_invalid_utf8_is_replaced_and_non_json_neighbor_does_not_hide_it() {
    let h = Harness::new().await;
    let id = RunId::new_v7();
    let bad = RunId::new_v7();
    let start = Timestamp::now().saturating_add_micros(-5_000_000);
    let parts = Multipart::new()
        .json(&format!("post.{id}"), &run(id, start))
        .part(
            &format!("post.{id}.inputs"),
            "application/json; length=14",
            b"{\"text\":\"a\xffb\"}",
        )
        .part(&format!("post.{bad}"), "application/json", b"not-json");
    let ct = parts.content_type();
    let outcome = h
        .ingest
        .multipart(
            h.info("/runs/multipart", Some(&ct), None),
            chunked(&parts.finish()),
        )
        .await
        .unwrap();
    assert_eq!((outcome.accepted, outcome.rejected), (1, 1));
    assert_eq!(
        serde_json::from_str::<Value>(&h.run(id).await.unwrap().inputs.unwrap().text).unwrap(),
        json!({"text":"a�b"})
    );
    assert!(h.run(bad).await.is_none());
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_duplicate_single_create_archives_both_attempts_without_rewriting_run() {
    let h = Harness::new().await;
    let id = RunId::new_v7();
    let start = Timestamp::now().saturating_add_micros(-5_000_000);
    let first = run(id, start);
    let mut second = first.clone();
    second["name"] = json!("duplicate must not replace");
    h.ingest
        .create_run(
            h.info("/runs", None, None),
            chunked(&serde_json::to_vec(&first).unwrap()),
        )
        .await
        .unwrap();
    let result = h
        .ingest
        .create_run(
            h.info("/runs", None, None),
            chunked(&serde_json::to_vec(&second).unwrap()),
        )
        .await;
    assert!(matches!(result, Err(IngestError::Conflict)));
    let mut bodies = Vec::new();
    for segment in h
        .blob
        .list_archive_segments(h.scope.workspace_id())
        .await
        .unwrap()
    {
        for record in h.blob.read_archive_segment(&segment).await.unwrap() {
            bodies.push(serde_json::from_slice::<Value>(&record.body).unwrap());
        }
    }
    assert_eq!(bodies.len(), 2);
    assert!(bodies.contains(&first));
    assert!(bodies.contains(&second));
    let stored = h.run(id).await.unwrap();
    assert_eq!(stored.summary.name.as_deref(), Some("original"));
    assert_eq!(stored.summary.event_count, 1);
    h.drop().await;
}
