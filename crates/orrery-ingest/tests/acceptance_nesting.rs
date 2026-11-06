//! B-2 multipart JSON payload depth against real stores.
#![allow(clippy::unwrap_used)]

mod common;

use common::{Harness, chunked};
use orrery_core::ids::RunId;
use orrery_core::time::Timestamp;
use orrery_ingest::RejectReason;
use orrery_ingest::testing::Multipart;
use serde_json::json;

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_payload_depth_boundary_is_stored_or_dropped_without_neighbors() {
    let h = Harness::new().await;
    for depth in [1000, 1001] {
        let id = RunId::new_v7();
        let neighbor = RunId::new_v7();
        let raw = format!(
            r#"{{"nested":{}42{}}}"#,
            "[".repeat(depth - 1),
            "]".repeat(depth - 1)
        );
        let start = Timestamp::now()
            .saturating_add_micros(-1_000_000)
            .to_rfc3339();
        let body = Multipart::new()
            .json(
                &format!("post.{id}"),
                &json!({"id":id,"start_time":start,"name":"deep"}),
            )
            .part(
                &format!("post.{id}.inputs"),
                "application/json",
                raw.as_bytes(),
            )
            .json(
                &format!("post.{neighbor}"),
                &json!({"id":neighbor,"start_time":start,"name":"neighbor"}),
            );
        let ct = body.content_type();
        let outcome = h
            .ingest
            .multipart(
                h.info("/runs/multipart", Some(&ct), None),
                chunked(&body.finish()),
            )
            .await
            .unwrap();
        if depth == 1000 {
            assert_eq!((outcome.accepted, outcome.rejected), (2, 0));
            assert_eq!(h.run(id).await.unwrap().inputs.unwrap().text, raw);
        } else {
            assert_eq!((outcome.accepted, outcome.rejected), (1, 1));
            assert!(h.run(id).await.is_none());
        }
        assert_eq!(
            h.run(neighbor).await.unwrap().summary.name.as_deref(),
            Some("neighbor")
        );
    }
    assert_eq!(h.ingest.counters().rejected(RejectReason::TooDeep), 1);
    h.drop().await;
}
