//! Availability controls against real stores with their clients deliberately closed.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

mod support;

use axum::http::{Method, StatusCode};
use orrery_api::{ApiConfig, AppParts, AppState};
use orrery_blob::BlobStore;
use orrery_core::api_key::ApiKey;
use orrery_storage::{ClickHouseConfig, ClickHouseStorage, Storage};
use serde_json::json;
use std::sync::Arc;
use support::{Fixture, request, send};
use url::Url;

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_auth_dependency_failure_is_retryable_without_disclosing_store_details() {
    let f = Fixture::new().await;
    let app = f.router();
    let valid = send(
        &app,
        request(Method::GET, "/api/v1/projects", Some(&f.key), None),
    )
    .await;
    assert_eq!(valid.status, StatusCode::OK);
    assert_eq!(valid.body["items"][0]["name"], "default");
    assert!(valid.body.get("error").is_none());
    f.auth
        .forget_key(ApiKey::parse_str(&f.key).unwrap().prefix());
    f.pg.meta.close().await;
    for path in ["/api/v1/projects", "/langsmith/sessions", "/v1/traces"] {
        let method = if path == "/v1/traces" {
            Method::POST
        } else {
            Method::GET
        };
        let refused = send(&app, request(method, path, Some(&f.key), Some(&json!({})))).await;
        assert_eq!(refused.status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(
            refused.headers["retry-after"]
                .to_str()
                .unwrap()
                .parse::<u64>()
                .unwrap()
                > 0
        );
        if path == "/api/v1/projects" {
            assert_eq!(refused.body["error"]["code"], "unavailable");
            assert_eq!(
                refused.body["error"]["message"],
                "authentication is unavailable; retry later"
            );
        } else if path == "/langsmith/sessions" {
            assert_eq!(
                refused.body,
                json!({"detail":"authentication is unavailable; retry later"})
            );
        } else {
            assert_eq!(refused.body["code"], 14);
            assert_eq!(
                refused.body["message"],
                "authentication is unavailable; retry later"
            );
        }
        let body = String::from_utf8(refused.bytes).unwrap();
        for forbidden in [
            &f.pg.name,
            "postgres://",
            "127.0.0.1",
            "SELECT",
            "pool closed",
        ] {
            assert!(!body.contains(forbidden));
        }
    }
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_info_survives_unavailable_stores_and_ingest_shutdown() {
    let f = Fixture::new().await;
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("blobs");
    std::fs::create_dir(&root).unwrap();
    let blob = BlobStore::open(&Url::from_directory_path(&root).unwrap())
        .await
        .unwrap();
    // Reserve a port, without listening: a connection cannot reach another service.
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let unavailable = ClickHouseStorage::new(ClickHouseConfig {
        url: format!("http://{}", socket.local_addr().unwrap()),
        query_timeout: std::time::Duration::from_millis(100),
        ..ClickHouseConfig::local()
    })
    .unwrap();
    let app = orrery_api::router(AppState::new(AppParts {
        storage: Arc::new(unavailable.clone()),
        meta: f.pg.meta.clone(),
        blob,
        archive: Arc::clone(&f.archive),
        auth: Arc::clone(&f.auth),
        api: Some(ApiConfig::default()),
        ingest: Some(f.ingest.clone()),
        url_signer: None,
        public_url: None,
    }));
    let before = send(&app, request(Method::GET, "/langsmith/info", None, None)).await;
    assert_eq!(before.status, StatusCode::OK);
    assert_eq!(
        before.body["batch_ingest_config"]["use_multipart_endpoint"],
        true
    );
    f.pg.meta.close().await;
    // Replacing our private empty root with a file makes every blob write fail.
    std::fs::remove_dir(&root).unwrap();
    std::fs::write(&root, b"not a directory").unwrap();
    let readiness = send(&app, request(Method::GET, "/readyz", None, None)).await;
    assert_eq!(readiness.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        readiness.body["checks"],
        // A role that acknowledges writes probes the blob root too (K2).
        json!({
            "trace_store":"unavailable", "postgres":"unavailable", "blob_store":"unavailable",
            "blob_store_writable":"unavailable"
        })
    );
    for drained in [false, true] {
        if drained {
            f.ingest.shutdown().await;
        }
        let info = send(&app, request(Method::GET, "/langsmith/info", None, None)).await;
        assert_eq!(info.status, StatusCode::OK);
        assert_eq!(info.body, before.body);
        assert!(!info.headers.contains_key("retry-after"));
    }
    std::fs::remove_file(&root).unwrap();
    unavailable.shutdown().await;
    drop(socket);
    f.drop().await;
}
