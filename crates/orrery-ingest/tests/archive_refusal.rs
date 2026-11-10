//! A write the archive can never take reaches no other store
//! (`docs/contracts/data-model.md` section 8.4): against real ClickHouse and
//! Postgres, since what is at stake is what they hold afterwards.
//!
//! The archive and the trace store are written at once, which a failure that
//! passes is safe for: the client retries and the archive catches up. A record
//! refused for its size fails the same way on every retry, so what the trace
//! store took would stay there, and replay could never rebuild it.

// Test code: failures panic.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use orrery_blob::archive::MAX_ENVELOPE_BYTES;
use orrery_core::ids::{FeedbackId, RunId, TraceId};
use orrery_core::time::Timestamp;
use orrery_ingest::IngestError;
use orrery_ingest::feedback::{FeedbackError, FeedbackRequest, FeedbackWriter, StartWindow};
use orrery_ingest::testing::dotted_order;
use orrery_storage::Storage as _;
use serde_json::json;

use crate::common::{Harness, chunked};

/// A `Content-Type` that alone takes an envelope over its limit.
fn oversized_content_type() -> String {
    format!("application/json; x={}", "x".repeat(MAX_ENVELOPE_BYTES))
}

async fn archived(h: &Harness) -> usize {
    h.blob
        .list_archive_segments(h.scope.workspace_id())
        .await
        .unwrap()
        .len()
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_run_the_archive_refuses_is_not_stored() {
    let h = Harness::new().await;
    let run = RunId::new_v7();
    let start = Timestamp::now();
    let body = serde_json::to_vec(&json!({"post": [{
        "id": run.to_string(),
        "trace_id": TraceId::from_uuid(run.as_uuid()).to_string(),
        "dotted_order": dotted_order(None, start, run),
        "name": "refused",
        "run_type": "chain",
        "start_time": start.to_rfc3339(),
        "session_name": "archive-refusal",
    }]}))
    .unwrap();

    let content_type = oversized_content_type();
    let err = h
        .ingest
        .batch(
            h.info("/langsmith/runs/batch", Some(&content_type), None),
            chunked(&body),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, IngestError::BodyTooLarge { .. }), "{err:?}");
    assert_eq!(archived(&h).await, 0);
    assert!(h.run(run).await.is_none(), "stored but never archived");

    // Only the header was at fault: the same body is stored and archived.
    let outcome = h
        .ingest
        .batch(
            h.info("/langsmith/runs/batch", Some("application/json"), None),
            chunked(&body),
        )
        .await
        .unwrap();
    assert_eq!((outcome.accepted, outcome.rejected), (1, 0));
    assert_eq!(archived(&h).await, 1);
    assert!(h.run(run).await.is_some());
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn feedback_the_archive_refuses_is_not_stored() {
    let h = Harness::new().await;
    let writer = FeedbackWriter::new(
        Arc::new(h.ch.storage.clone()),
        h.pg.meta.clone(),
        Arc::clone(&h.archive),
        StartWindow {
            max_age: Duration::from_secs(400 * 86_400),
            max_ahead: Duration::from_secs(86_400),
        },
    );
    let project =
        h.pg.meta
            .projects()
            .get_or_create(&h.scope, "archive-refusal")
            .await
            .unwrap()
            .id;
    let id = FeedbackId::new_v7();
    let body = Bytes::from(
        json!({
            "id": id.to_string(), "key": "summary", "score": 1,
            "session_id": project.to_string(),
        })
        .to_string(),
    );
    let content_type = oversized_content_type();
    let request = |content_type| FeedbackRequest {
        scope: h.scope,
        path: "/langsmith/feedback",
        content_type,
        content_encoding: None,
    };

    let err = writer
        .create_langsmith(request(Some(&content_type)), body.clone())
        .await
        .unwrap_err();
    assert!(
        matches!(err, FeedbackError::Ingest(IngestError::BodyTooLarge { .. })),
        "{err:?}"
    );
    assert_eq!(archived(&h).await, 0);
    assert!(
        h.ch.storage
            .get_feedback(&h.scope, id)
            .await
            .unwrap()
            .is_none(),
        "stored but never archived"
    );

    // Only the header was at fault.
    writer
        .create_langsmith(request(Some("application/json")), body)
        .await
        .unwrap();
    assert!(archived(&h).await > 0);
    assert!(
        h.ch.storage
            .get_feedback(&h.scope, id)
            .await
            .unwrap()
            .is_some()
    );
    h.drop().await;
}
