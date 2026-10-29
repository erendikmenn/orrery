//! B-2 archive-before-acknowledgment and request-header audit.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

mod support;

use axum::http::{HeaderValue, Method, StatusCode};
use orrery_core::ids::RunId;
use orrery_storage::Storage as _;
use serde_json::json;
use support::{Fixture, ago, request, root_run, send};

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_accepted_archives_omit_credentials_and_keep_exact_request_bytes() {
    let f = Fixture::local().await;
    let app = f.router();
    let id = RunId::new_v7();
    let body = json!({"post": [root_run(id, ago(5), "default", "archive canary body", "chain")]});
    let mut req = request(
        Method::POST,
        "/langsmith/runs/batch",
        Some(&f.key),
        Some(&body),
    );
    req.headers_mut().insert(
        "authorization",
        HeaderValue::from_static("Bearer fake-bearer-header-canary"),
    );
    req.headers_mut().insert(
        "cookie",
        HeaderValue::from_static("session=fake-cookie-header-canary"),
    );
    let answer = send(&app, req).await;
    assert_eq!(answer.status, StatusCode::ACCEPTED);
    let segments = f
        .blob
        .list_archive_segments(f.scope.workspace_id())
        .await
        .unwrap();
    assert!(!segments.is_empty());
    let mut matches = 0;
    for segment in segments {
        for record in f.blob.read_archive_segment(&segment).await.unwrap() {
            let envelope = record.envelope.to_json().unwrap();
            for canary in [
                f.key.as_str(),
                "fake-bearer-header-canary",
                "fake-cookie-header-canary",
            ] {
                assert!(!String::from_utf8_lossy(&envelope).contains(canary));
                assert!(!String::from_utf8_lossy(&record.body).contains(canary));
            }
            if record.body == serde_json::to_vec(&body).unwrap() {
                matches += 1;
                assert_eq!(record.envelope.path, "/langsmith/runs/batch");
                assert_eq!(record.envelope.workspace_id, f.scope.workspace_id());
            }
        }
    }
    assert_eq!(matches, 1);
    let stored =
        f.ch.storage
            .get_run(&f.scope, id, None)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(stored.summary.name.as_deref(), Some("archive canary body"));
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_archive_unavailability_cannot_acknowledge_an_unarchived_run() {
    let f = Fixture::local().await;
    let app = f.router();
    let accepted_id = RunId::new_v7();
    let accepted =
        json!({"post": [root_run(accepted_id, ago(5), "default", "acknowledged", "chain")]});
    let before = send(
        &app,
        request(Method::POST, "/langsmith/runs/batch", None, Some(&accepted)),
    )
    .await;
    assert_eq!(before.status, StatusCode::ACCEPTED);
    let segments = f
        .blob
        .list_archive_segments(f.scope.workspace_id())
        .await
        .unwrap();
    assert_eq!(segments.len(), 1);
    let records = f.blob.read_archive_segment(&segments[0]).await.unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].body, serde_json::to_vec(&accepted).unwrap());
    assert_eq!(f.archive.shutdown().await, 0);
    let id = RunId::new_v7();
    let body =
        json!({"post": [root_run(id, ago(5), "default", "unacknowledged attempt", "chain")]});
    let answer = send(
        &app,
        request(Method::POST, "/langsmith/runs/batch", None, Some(&body)),
    )
    .await;
    assert_eq!(answer.status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(answer.body["detail"].is_string());
    // DM section 8.4 permits the trace write to win this race: a retry
    // archives that prior attempt before any successful acknowledgment.
    let stored =
        f.ch.storage
            .get_run(&f.scope, id, None)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(
        stored.summary.name.as_deref(),
        Some("unacknowledged attempt")
    );
    assert_eq!(
        f.blob
            .list_archive_segments(f.scope.workspace_id())
            .await
            .unwrap(),
        segments
    );
    f.drop().await;
}
