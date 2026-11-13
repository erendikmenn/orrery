//! A blob that fails its integrity check answers 502 `blob_corrupt`, never
//! 500 (decision K1 of the robustness campaign, chaos C-S3-04; X8).
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod support;
use std::path::{Path, PathBuf};

use axum::http::{Method, StatusCode, header};
use orrery_core::ids::RunId;
use orrery_storage::Storage as _;
use serde_json::json;
use support::{Fixture, ago, request, root_run, send};
use tower::ServiceExt as _;

/// The files under `dir` whose path contains `part` and ends with `suffix`.
fn files(dir: &Path, part: &str, suffix: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in std::fs::read_dir(next).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else {
                let text = path.to_string_lossy();
                if text.contains(part) && text.ends_with(suffix) {
                    found.push(path);
                }
            }
        }
    }
    found
}

/// Flips one bit in the middle of `path`.
fn flip(path: &Path) {
    let mut bytes = std::fs::read(path).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle] ^= 0x01;
    std::fs::write(path, bytes).unwrap();
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_corrupt_offloaded_payload_answers_502_blob_corrupt() {
    let f = Fixture::new().await;
    let router = f.router();
    let key = Some(f.key.as_str());
    let id = RunId::new_v7();
    let mut run = root_run(id, ago(5), "corrupt", "corrupt", "chain");
    run["inputs"] = json!({"blob": "abcdefghij".repeat(10_000)});
    f.ingest_batch(&router, &json!({"post": [run]})).await;
    let payload = format!("/api/v1/runs/{id}/payloads/inputs?trace_id={id}");
    let answer = send(&router, request(Method::GET, &payload, key, None)).await;
    assert_eq!(answer.status, StatusCode::OK);

    let stored = files(f.blob_dir(), &id.as_uuid().to_string(), "inputs.json.zst");
    assert_eq!(stored.len(), 1, "{stored:?}");
    flip(&stored[0]);
    let answer = send(&router, request(Method::GET, &payload, key, None)).await;
    assert_eq!(answer.status, StatusCode::BAD_GATEWAY, "{}", answer.body);
    assert_eq!(answer.body["error"]["code"], "blob_corrupt");
    // Retrying reads the same bytes: no Retry-After.
    assert!(answer.headers.get(header::RETRY_AFTER).is_none());
    let langsmith = format!("/langsmith/runs/{id}");
    let answer = send(&router, request(Method::GET, &langsmith, key, None)).await;
    assert_eq!(answer.status, StatusCode::BAD_GATEWAY, "{}", answer.body);

    // A truncated blob fails the same way.
    let bytes = std::fs::read(&stored[0]).unwrap();
    std::fs::write(&stored[0], &bytes[..bytes.len() / 3]).unwrap();
    let answer = send(&router, request(Method::GET, &payload, key, None)).await;
    assert_eq!(answer.status, StatusCode::BAD_GATEWAY, "{}", answer.body);
    assert_eq!(answer.body["error"]["code"], "blob_corrupt");
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_corrupt_attachment_is_refused_or_never_delivered_whole() {
    use orrery_ingest::testing::Multipart;

    let f = Fixture::new().await;
    let router = f.router();
    let key = Some(f.key.as_str());
    let run = RunId::new_v7();
    let create = root_run(run, ago(20), "files", "with file", "tool");
    let content = b"0123456789".repeat(1_000);
    let multipart = Multipart::new().json(&format!("post.{run}"), &create).part(
        &format!("attachment.{run}.data"),
        "application/octet-stream",
        &content,
    );
    let ingest = axum::http::Request::post("/langsmith/runs/multipart")
        .header("x-api-key", &f.key)
        .header("content-type", multipart.content_type())
        .body(axum::body::Body::from(multipart.finish()))
        .unwrap();
    assert_eq!(send(&router, ingest).await.status, StatusCode::ACCEPTED);
    let uri = format!("/api/v1/runs/{run}/attachments/data?trace_id={run}");
    let answer = send(&router, request(Method::GET, &uri, key, None)).await;
    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(answer.bytes, content);

    let detail =
        f.ch.storage
            .get_run(&f.scope, run, None)
            .await
            .unwrap()
            .unwrap();
    let stored = [f.blob_dir().join(&detail.attachments[0].blob_key)];
    // The same size, other bytes: the status is sent before the bytes are
    // read, so the body ends in an error instead of its last chunk.
    flip(&stored[0]);
    let response = router
        .clone()
        .oneshot(request(Method::GET, &uri, key, None))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .is_err(),
        "a corrupt attachment was delivered whole"
    );

    // Another size: refused before any byte, as 502 blob_corrupt.
    std::fs::write(&stored[0], &content[..100]).unwrap();
    let answer = send(&router, request(Method::GET, &uri, key, None)).await;
    assert_eq!(answer.status, StatusCode::BAD_GATEWAY, "{}", answer.body);
    assert_eq!(answer.body["error"]["code"], "blob_corrupt");
    f.drop().await;
}
