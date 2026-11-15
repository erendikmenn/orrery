//! A blob that fails its integrity check answers 502 `blob_corrupt`, never
//! 500 (decision K1 of the robustness campaign, chaos C-S3-04; X8).
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod support;
use std::path::{Path, PathBuf};

use axum::http::{Method, StatusCode, header};
use orrery_core::ids::{ExampleId, RunId};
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

async fn upload_attachment_parts(
    f: &Fixture,
    router: &axum::Router,
    method: Method,
    path: &str,
    multipart: orrery_ingest::testing::Multipart,
) -> StatusCode {
    let upload = axum::http::Request::builder()
        .method(method)
        .uri(path)
        .header("x-api-key", &f.key)
        .header("content-type", multipart.content_type())
        .body(axum::body::Body::from(multipart.finish()))
        .unwrap();
    send(router, upload).await.status
}

async fn signed_run_attachment(
    f: &Fixture,
    router: &axum::Router,
    content: &[u8],
) -> (orrery_core::run::Attachment, String) {
    use orrery_ingest::testing::Multipart;
    let run = RunId::new_v7();
    let multipart = Multipart::new()
        .json(
            &format!("post.{run}"),
            &root_run(run, ago(20), "signed-files", "with file", "tool"),
        )
        .part(
            &format!("attachment.{run}.data"),
            "application/octet-stream",
            content,
        );
    assert_eq!(
        upload_attachment_parts(
            f,
            router,
            Method::POST,
            "/langsmith/runs/multipart",
            multipart
        )
        .await,
        StatusCode::ACCEPTED
    );
    let detail =
        f.ch.storage
            .get_run(&f.scope, run, None)
            .await
            .unwrap()
            .unwrap();
    let read = send(
        router,
        request(
            Method::GET,
            &format!("http://orrery.test/langsmith/runs/{run}"),
            Some(&f.key),
            None,
        ),
    )
    .await;
    assert_eq!(read.status, StatusCode::OK);
    let url = read.body["s3_urls"]["attachment.data"]["presigned_url"]
        .as_str()
        .unwrap()
        .to_owned();
    (detail.attachments.into_iter().next().unwrap(), url)
}

async fn signed_example_attachment(
    f: &Fixture,
    router: &axum::Router,
    content: &[u8],
) -> (orrery_core::run::Attachment, String) {
    use orrery_ingest::testing::Multipart;
    let created = send(
        router,
        request(
            Method::POST,
            "/langsmith/datasets",
            Some(&f.key),
            Some(&json!({"name": "signed-files"})),
        ),
    )
    .await;
    assert_eq!(created.status, StatusCode::OK);
    let dataset = created.body["id"].as_str().unwrap();
    let example = ExampleId::new_v7();
    let path = format!("/langsmith/v1/platform/datasets/{dataset}/examples");
    let multipart = Multipart::new()
        .json(&example.to_string(), &json!({}))
        .json(
            &format!("{example}.inputs"),
            &json!({"question": "synthetic"}),
        )
        .part(
            &format!("{example}.attachment.data"),
            "application/octet-stream",
            content,
        );
    assert_eq!(
        upload_attachment_parts(f, router, Method::POST, &path, multipart).await,
        StatusCode::OK
    );
    let stored =
        f.pg.meta
            .examples()
            .get(&f.scope, dataset.parse().unwrap(), example, 1, true)
            .await
            .unwrap()
            .unwrap();
    let read = send(
        router,
        request(
            Method::GET,
            &format!("http://orrery.test/langsmith/examples/{example}"),
            Some(&f.key),
            None,
        ),
    )
    .await;
    assert_eq!(read.status, StatusCode::OK);
    let url = read.body["attachment_urls"]["attachment.data"]["presigned_url"]
        .as_str()
        .unwrap()
        .to_owned();
    // A URL already issued still refers to its original immutable upload.
    // The legacy lookup must search retained revisions, not just the latest.
    let replacement = Multipart::new()
        .json(&example.to_string(), &json!({}))
        .part(
            &format!("{example}.attachment.data"),
            "application/octet-stream",
            b"replacement",
        );
    assert_eq!(
        upload_attachment_parts(f, router, Method::PATCH, &path, replacement).await,
        StatusCode::OK
    );
    let current =
        f.pg.meta
            .examples()
            .get(&f.scope, dataset.parse().unwrap(), example, 1, true)
            .await
            .unwrap()
            .unwrap();
    let attachment = stored.attachments.into_iter().next().unwrap();
    assert_ne!(current.attachments[0].blob_key, attachment.blob_key);
    (attachment, url)
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn signed_attachment_downloads_check_original_metadata() {
    // CWE-354 / K1 / C-S3-04: the SDK downloads signed URLs without an API key.
    let f = Fixture::new().await;
    let state = f.state(orrery_api::ApiConfig::default());
    let router = orrery_api::router(state.clone());
    let content = b"0123456789".repeat(1_000);
    let run = signed_run_attachment(&f, &router, &content).await;
    let example = signed_example_attachment(&f, &router, &content).await;
    // A legacy bearer token without any recorded original metadata must
    // never turn the current bytes into their own integrity oracle.
    let unknown_run = RunId::new_v7().to_string();
    let mut parts: Vec<_> = run.0.blob_key.split('/').collect();
    parts[5] = &unknown_run;
    let unreferenced_key = parts.join("/");
    let file = f.blob_dir().join(&unreferenced_key);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, &content).unwrap();
    let unreferenced = state.url_signer().unwrap().sign(
        &f.scope,
        &unreferenced_key,
        "application/octet-stream",
        i64::MAX,
    );
    let missing = send(
        &router,
        request(
            Method::GET,
            &format!("/langsmith/attachments/{unreferenced}"),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    let mut checks = Vec::new();
    for (kind, (attachment, url)) in [("run", run), ("example", example)] {
        let listed = url::Url::parse(&url).unwrap().path().to_owned();
        let legacy = state.url_signer().unwrap().sign(
            &f.scope,
            &attachment.blob_key,
            &attachment.content_type,
            i64::MAX,
        );
        let file = f.blob_dir().join(&attachment.blob_key);
        for (generation, path) in [
            ("listed", listed),
            ("legacy", format!("/langsmith/attachments/{legacy}")),
        ] {
            std::fs::write(&file, &content).unwrap();
            let good = send(&router, request(Method::GET, &path, None, None)).await;
            assert_eq!(good.status, StatusCode::OK);
            assert_eq!(good.bytes, content);
            flip(&file);
            let response = router
                .clone()
                .oneshot(request(Method::GET, &path, None, None))
                .await
                .unwrap();
            let status = response.status();
            let body = axum::body::to_bytes(response.into_body(), 1 << 20).await;
            checks.push((
                kind,
                generation,
                "hash",
                status == StatusCode::OK && body.is_err(),
            ));
            std::fs::write(&file, &content[..100]).unwrap();
            let wrong_size = send(&router, request(Method::GET, &path, None, None)).await;
            checks.push((
                kind,
                generation,
                "size",
                wrong_size.status == StatusCode::BAD_GATEWAY,
            ));
        }
        std::fs::write(file, &content).unwrap();
    }
    f.drop().await;
    assert!(checks.iter().all(|(_, _, _, passed)| *passed), "{checks:?}");
}
