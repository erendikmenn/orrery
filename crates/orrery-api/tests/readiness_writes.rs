//! `/readyz` of a role that acknowledges writes reflects whether the blob
//! root takes a write, through a cached probe (decision K2 of the
//! robustness campaign, chaos C-S3-08).
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod support;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use orrery_api::{ApiConfig, AppState};
use serde_json::Value;
use support::Fixture;
use tower::ServiceExt as _;

async fn get(state: &AppState, path: &str) -> (StatusCode, Value) {
    let response = orrery_api::router(state.clone())
        .oneshot(Request::get(path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 65_536)
        .await
        .unwrap();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

/// Sets the mode of `dir` and of every directory under it.
fn set_directories(dir: &Path, mode: u32) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            set_directories(&path, mode);
        }
    }
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap();
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_read_only_blob_root_makes_a_writing_role_unready_until_it_is_writable() {
    let f = Fixture::new().await;
    let probe = Duration::from_millis(300);
    let state = f
        .state(ApiConfig::default())
        .with_write_probe_interval(probe);
    let (status, body) = get(&state, "/readyz").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["checks"]["blob_store_writable"], "ok");

    set_directories(f.blob_dir(), 0o555);
    tokio::time::sleep(probe).await;
    let (status, body) = get(&state, "/readyz").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["status"], "unavailable");
    assert_eq!(body["checks"]["blob_store_writable"], "unavailable");
    // Reads still pass, and liveness never depends on the store.
    assert_eq!(body["checks"]["blob_store"], "ok");
    assert_eq!(
        orrery_api::router(state.clone())
            .oneshot(Request::get("/healthz").body(Body::empty()).unwrap())
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    set_directories(f.blob_dir(), 0o755);
    tokio::time::sleep(probe).await;
    let (status, body) = get(&state, "/readyz").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["checks"]["blob_store_writable"], "ok");
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn the_write_probe_writes_at_most_once_per_interval() {
    let f = Fixture::new().await;
    let state = f
        .state(ApiConfig::default())
        .with_write_probe_interval(Duration::from_secs(60));
    assert_eq!(get(&state, "/readyz").await.0, StatusCode::OK);
    let probe = f.blob_dir().join("health/write-probe");
    let written = std::fs::metadata(&probe).unwrap().modified().unwrap();
    // A later write would move the modification time past this pause.
    tokio::time::sleep(Duration::from_millis(50)).await;
    for _ in 0..20 {
        assert_eq!(get(&state, "/readyz").await.0, StatusCode::OK);
    }
    assert_eq!(
        std::fs::metadata(&probe).unwrap().modified().unwrap(),
        written
    );
    f.drop().await;
}
