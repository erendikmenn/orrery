//! Error JSON encoding and offload thresholds across both read surfaces.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod support;
use axum::http::{Method, StatusCode};
use orrery_core::ids::RunId;
use orrery_storage::Storage as _;
use serde_json::json;
use support::{Fixture, ago, request, root_run, send};

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn error_offload_measures_json_bytes_and_full_reads_decode_once() {
    let f = Fixture::new().await;
    let router = f.router();
    for size in [65535, 65536, 65537] {
        let mut error = "\"\\\n😀".repeat(400);
        let initial = serde_json::to_string(&error).unwrap().len();
        error.push_str(&"x".repeat(size - initial));
        let encoded = serde_json::to_string(&error).unwrap();
        assert_eq!(encoded.len(), size);
        assert!(error.len() < 65536);
        let id = RunId::new_v7();
        let mut run = root_run(id, ago(5), "errors", "error", "chain");
        run["error"] = json!(error);
        f.ingest_batch(&router, &json!({"post": [run]})).await;
        let detail =
            f.ch.storage
                .get_run(&f.scope, id, None)
                .await
                .unwrap()
                .unwrap();
        let stored = detail.error.unwrap();
        assert_eq!(stored.pointer.is_some(), size > 65536);
        assert!(encoded.starts_with(&stored.text));
        let answer = send(
            &router,
            request(
                Method::GET,
                &format!("/api/v1/runs/{id}/payloads/error"),
                Some(&f.key),
                None,
            ),
        )
        .await;
        assert_eq!(answer.status, StatusCode::OK);
        assert_eq!(answer.bytes.as_slice(), encoded.as_bytes());
        assert_eq!(answer.body, json!(error));
        let answer = send(
            &router,
            request(
                Method::GET,
                &format!("/langsmith/runs/{id}"),
                Some(&f.key),
                None,
            ),
        )
        .await;
        assert_eq!(answer.status, StatusCode::OK);
        assert_eq!(answer.body["error"], json!(error));
    }
    f.drop().await;
}
