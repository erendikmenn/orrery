//! OFF-007: detail payload variants cannot retain fields from an older value.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

mod support;

use axum::http::{Method, StatusCode};
use orrery_core::ids::RunId;
use serde_json::json;
use support::{Fixture, ago, request, root_run, send};

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_payload_variants_do_not_leak_stale_inline_or_offloaded_fields() {
    let f = Fixture::new().await;
    let app = f.router();
    let run = RunId::new_v7();
    let mut start = root_run(run, ago(60), "payload-shapes", "payload", "chain");
    start["outputs"] = json!({"original":"small"});
    f.ingest_batch(&app, &json!({"post":[start]})).await;
    let path = format!("/api/v1/runs/{run}");
    let first = send(&app, request(Method::GET, &path, Some(&f.key), None)).await;
    assert_eq!(first.status, StatusCode::OK);
    assert_eq!(
        first.body["outputs"],
        json!({"offloaded":false,"value":{"original":"small"}})
    );

    let large = json!({"changed":"x".repeat(70000)});
    f.ingest_batch(&app, &json!({"patch":[{"id":run,"outputs":large}]}))
        .await;
    let second = send(&app, request(Method::GET, &path, Some(&f.key), None)).await;
    assert_eq!(second.status, StatusCode::OK);
    assert_eq!(second.body["outputs"]["offloaded"], true);
    assert_eq!(
        second.body["outputs"]["size_bytes"],
        serde_json::to_vec(&large).unwrap().len()
    );
    assert!(second.body["outputs"]["preview"].is_string());
    assert!(second.body["outputs"].get("value").is_none());
    assert!(second.body["outputs"].get("pointer").is_none());
    let full = send(
        &app,
        request(
            Method::GET,
            &format!("{path}/payloads/outputs"),
            Some(&f.key),
            None,
        ),
    )
    .await;
    assert_eq!(full.status, StatusCode::OK);
    assert_eq!(full.body, large);

    f.ingest_batch(&app, &json!({"patch":[{"id":run,"outputs":{}}]}))
        .await;
    let third = send(&app, request(Method::GET, &path, Some(&f.key), None)).await;
    assert_eq!(third.status, StatusCode::OK);
    assert_eq!(third.body["outputs"], json!({"offloaded":false,"value":{}}));
    for absent in ["size_bytes", "preview", "pointer"] {
        assert!(third.body["outputs"].get(absent).is_none());
    }
    let full = send(
        &app,
        request(
            Method::GET,
            &format!("{path}/payloads/outputs"),
            Some(&f.key),
            None,
        ),
    )
    .await;
    assert_eq!(full.status, StatusCode::OK);
    assert_eq!(full.body, json!({}));
    assert_eq!(third.body["id"], first.body["id"]);
    assert_eq!(third.body["inputs"], first.body["inputs"]);
    f.drop().await;
}
