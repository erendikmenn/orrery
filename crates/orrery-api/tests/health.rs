//! Liveness and readiness against real ClickHouse, Postgres and a blob
//! directory.

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use orrery_api::{AppParts, AppState, AuthConfig, AuthMode, Authenticator};
use orrery_blob::{ArchiveConfig, ArchiveWriter, BlobStore};
use orrery_meta::testing::TestDatabase;
use orrery_storage::{ClickHouseConfig, ClickHouseStorage, Storage, WriterConfig};
use serde_json::{Value, json};
use tower::ServiceExt as _;
use url::Url;

fn env_or(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.to_owned())
}

/// The trace store of `deploy/docker-compose.yml` (or one that is not
/// there, at `url`).
fn clickhouse(url: &str) -> ClickHouseStorage {
    ClickHouseStorage::new(ClickHouseConfig {
        url: url.to_owned(),
        user: env_or("ORRERY_CLICKHOUSE_USER", "orrery"),
        password: env_or("ORRERY_CLICKHOUSE_PASSWORD", "orrery-dev").into(),
        database: env_or("ORRERY_CLICKHOUSE_DATABASE", "orrery"),
        reads: orrery_storage::ReadLimits::default(),
        query_timeout: Duration::from_secs(5),
        writer: WriterConfig::default(),
    })
    .unwrap()
}

/// Must run on a Tokio runtime (the archive writer spawns its task).
fn state(db: &TestDatabase, storage: ClickHouseStorage, blob: BlobStore) -> AppState {
    let archive = Arc::new(ArchiveWriter::start(blob.clone(), ArchiveConfig::default()));
    AppState::new(AppParts {
        storage: Arc::new(storage),
        meta: db.meta.clone(),
        blob,
        archive,
        auth: Arc::new(Authenticator::new(
            db.meta.clone(),
            AuthMode::ApiKey,
            AuthConfig::default(),
        )),
        api: None,
        ingest: None,
        url_signer: None,
        public_url: None,
    })
}

async fn get(state: &AppState, path: &str) -> (StatusCode, Vec<u8>) {
    let response = orrery_api::router(state.clone())
        .oneshot(Request::get(path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 65_536)
        .await
        .unwrap();
    (status, body.to_vec())
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn ready_when_every_dependency_answers() {
    let db = TestDatabase::create().await;
    let dir = tempfile::tempdir().unwrap();
    let blob = BlobStore::open(&Url::from_directory_path(dir.path()).unwrap())
        .await
        .unwrap();
    let storage = clickhouse(&env_or("ORRERY_CLICKHOUSE_URL", "http://127.0.0.1:18123"));
    let state = state(&db, storage.clone(), blob);

    let (status, body) = get(&state, "/healthz").await;
    assert_eq!(
        (status, body.as_slice()),
        (StatusCode::OK, b"ok".as_slice())
    );
    let (status, body) = get(&state, "/readyz").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap(),
        json!({
            "status": "ready",
            "checks": {"trace_store": "ok", "postgres": "ok", "blob_store": "ok"}
        })
    );

    state.archive().shutdown().await;
    storage.shutdown().await;
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn paths_a_role_does_not_serve_answer_501() {
    // A process that serves neither the API nor ingest (the worker role).
    let db = TestDatabase::create().await;
    let dir = tempfile::tempdir().unwrap();
    let blob = BlobStore::open(&Url::from_directory_path(dir.path()).unwrap())
        .await
        .unwrap();
    let storage = clickhouse(&env_or("ORRERY_CLICKHOUSE_URL", "http://127.0.0.1:18123"));
    let state = state(&db, storage.clone(), blob);

    for path in ["/api/v1", "/api/v1/workspaces", "/api/v1/runs/query"] {
        let (status, body) = get(&state, path).await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{path}");
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["error"]["code"], "not_implemented", "{path}");
    }
    for path in ["/langsmith/runs/multipart", "/langsmith/sessions"] {
        let (status, body) = get(&state, path).await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{path}");
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert!(body["detail"].is_string(), "{path}");
    }
    let response = orrery_api::router(state.clone())
        .oneshot(
            Request::post("/v1/traces")
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);
    assert_eq!(response.headers()["content-type"], "application/json");
    // Paths no role serves stay 404.
    assert_eq!(get(&state, "/nowhere").await.0, StatusCode::NOT_FOUND);

    state.archive().shutdown().await;
    storage.shutdown().await;
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn not_ready_when_a_dependency_is_down() {
    let db = TestDatabase::create().await;
    let dir = tempfile::tempdir().unwrap();
    let blob = BlobStore::open(&Url::from_directory_path(dir.path()).unwrap())
        .await
        .unwrap();
    // Nothing listens on port 9.
    let storage = clickhouse("http://127.0.0.1:9");
    let state = state(&db, storage.clone(), blob);

    let (status, body) = get(&state, "/readyz").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["status"], "unavailable");
    assert_eq!(body["checks"]["trace_store"], "unavailable");
    assert_eq!(body["checks"]["postgres"], "ok");
    assert_eq!(body["checks"]["blob_store"], "ok");
    // Liveness does not depend on it.
    assert_eq!(get(&state, "/healthz").await.0, StatusCode::OK);

    // Postgres gone too.
    db.meta.close().await;
    let (_, body) = get(&state, "/readyz").await;
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["checks"]["postgres"], "unavailable");

    state.archive().shutdown().await;
    storage.shutdown().await;
    db.drop().await;
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn not_ready_when_the_blob_store_is_unreadable() {
    use std::os::unix::fs::PermissionsExt as _;

    let db = TestDatabase::create().await;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("blobs");
    let blob = BlobStore::open(&Url::from_directory_path(&root).unwrap())
        .await
        .unwrap();
    let storage = clickhouse(&env_or("ORRERY_CLICKHOUSE_URL", "http://127.0.0.1:18123"));
    let state = state(&db, storage.clone(), blob);
    assert_eq!(get(&state, "/readyz").await.0, StatusCode::OK);

    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o000)).unwrap();
    let (status, body) = get(&state, "/readyz").await;
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["checks"]["blob_store"], "unavailable");

    state.archive().shutdown().await;
    storage.shutdown().await;
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers and a two-second fault: just security limits"]
async fn lim048_readiness_bounds_a_delayed_real_clickhouse_connection() {
    let db = TestDatabase::create().await;
    let dir = tempfile::tempdir().unwrap();
    let blob = BlobStore::open(&Url::from_directory_path(dir.path()).unwrap())
        .await
        .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let relay_url = format!("http://{}", listener.local_addr().unwrap());
    let upstream = Url::parse(&env_or("ORRERY_CLICKHOUSE_URL", "http://127.0.0.1:18123")).unwrap();
    let address = format!(
        "{}:{}",
        upstream.host_str().unwrap(),
        upstream.port_or_known_default().unwrap()
    );
    let relay = tokio::spawn(async move {
        let (mut client, _) = listener.accept().await.unwrap();
        let mut actual = tokio::net::TcpStream::connect(address).await.unwrap();
        tokio::time::sleep(Duration::from_secs(3)).await;
        let _ = tokio::io::copy_bidirectional(&mut client, &mut actual).await;
    });
    let storage = clickhouse(&relay_url);
    let state = state(&db, storage.clone(), blob);
    let started = std::time::Instant::now();
    let (status, body) = get(&state, "/readyz").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let elapsed = started.elapsed();
    assert!(elapsed >= Duration::from_secs(2));
    assert!(elapsed < Duration::from_secs(3));
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["checks"]["trace_store"],
        "unavailable"
    );
    assert_eq!(get(&state, "/healthz").await.0, StatusCode::OK);
    relay.abort();
    let _ = relay.await;
    state.archive().shutdown().await;
    storage.shutdown().await;
    db.drop().await;
}
