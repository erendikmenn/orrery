//! The UI through the real router of each role. No test here reaches a
//! store: every path they request is answered before one is needed, so the
//! stores are lazy and never connect, and no container is needed.

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

use std::borrow::Cow;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use axum::response::Response;
use http_body_util::BodyExt as _;
use orrery_api::assets::AssetSource;
use orrery_api::{ApiConfig, AppParts, AppState, AuthConfig, AuthMode, Authenticator};
use orrery_blob::{ArchiveConfig, ArchiveWriter, BlobStore};
use orrery_meta::MetaStore;
use orrery_storage::{ClickHouseConfig, ClickHouseStorage, WriterConfig};
use serde_json::Value;
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt as _;

const PAGE: &str = "<!doctype html>the page";

struct Built;

impl AssetSource for Built {
    fn file(&self, path: &str) -> Option<Cow<'static, [u8]>> {
        match path {
            "index.html" => Some(Cow::Borrowed(PAGE.as_bytes())),
            "assets/app-abc123.js" => Some(Cow::Borrowed(b"// app")),
            _ => None,
        }
    }
}

/// The router of a process that does or does not serve the API, as the `all`
/// and `api` roles do and the `ingest` and `worker` roles do not.
fn router(serves_api: bool) -> Router {
    // Port 9 is the discard port: nothing here may connect, and if a change
    // made a test connect it would fail at once.
    let pool = PgPoolOptions::new()
        .connect_lazy("postgres://orrery@127.0.0.1:9/none")
        .unwrap();
    let meta = MetaStore::new(pool);
    let blob = BlobStore::in_memory();
    let archive = Arc::new(ArchiveWriter::start(blob.clone(), ArchiveConfig::default()));
    let storage = ClickHouseStorage::new(ClickHouseConfig {
        url: "http://127.0.0.1:9".to_owned(),
        user: "none".to_owned(),
        password: "none".to_owned().into(),
        database: "none".to_owned(),
        reads: orrery_storage::ReadLimits::default(),
        query_timeout: Duration::from_secs(1),
        writer: WriterConfig::default(),
    })
    .unwrap();
    let state = AppState::new(AppParts {
        storage: Arc::new(storage),
        meta: meta.clone(),
        blob,
        archive,
        auth: Arc::new(Authenticator::new(
            meta,
            AuthMode::ApiKey,
            AuthConfig::default(),
        )),
        api: serves_api.then(ApiConfig::default),
        ingest: None,
        url_signer: None,
        public_url: None,
    });
    orrery_api::router_with_assets(state, Arc::new(Built))
}

async fn get(router: Router, path: &str, accept: &str) -> Response {
    router
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(path)
                .header(header::ACCEPT, accept)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
}

async fn text(response: Response) -> String {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8(bytes.to_vec()).unwrap()
}

#[tokio::test]
async fn a_process_that_serves_the_api_serves_the_page_at_the_root_and_deep_links() {
    for path in ["/", "/w/1/p/2/traces"] {
        let response = get(router(true), path, "text/html").await;

        assert_eq!(response.status(), StatusCode::OK, "{path}");
        assert_eq!(text(response).await, PAGE);
    }
}

#[tokio::test]
async fn built_files_are_served_too() {
    let response = get(router(true), "/assets/app-abc123.js", "*/*").await;

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(text(response).await, "// app");
}

#[tokio::test]
async fn a_page_carries_the_hardening_headers_and_its_policy() {
    let response = get(router(true), "/w/1", "text/html").await;

    let headers = response.headers();
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert_eq!(headers["cross-origin-resource-policy"], "same-origin");
    assert_eq!(headers["cross-origin-opener-policy"], "same-origin");
    assert_eq!(headers["cross-origin-embedder-policy"], "require-corp");
    assert!(headers.contains_key("x-request-id"));
    assert!(headers.contains_key("content-security-policy"));
}

#[tokio::test]
async fn an_unknown_api_path_keeps_its_error_body() {
    let response = get(router(true), "/api/v1/no-such-endpoint", "text/html").await;

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let body: Value = serde_json::from_str(&text(response).await).unwrap();
    assert_eq!(body["error"]["code"], "not_found");
}

#[tokio::test]
async fn health_stays_with_its_own_route() {
    let response = get(router(true), "/healthz", "text/html").await;

    assert_eq!(response.status(), StatusCode::OK);
    assert_ne!(text(response).await, PAGE);
}

#[tokio::test]
async fn a_process_that_does_not_serve_the_api_serves_no_page() {
    for path in ["/", "/w/1", "/assets/app-abc123.js"] {
        let response = get(router(false), path, "text/html").await;

        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
        assert_eq!(text(response).await, "", "{path}");
    }
}

#[tokio::test]
async fn such_a_process_still_says_why_at_the_api() {
    let response = get(router(false), "/api/v1/workspaces", "text/html").await;

    assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);
}

/// `ui/dist` is absent in a checkout that has not built the UI, and then
/// there is nothing to compare.
#[test]
fn the_embedded_source_holds_what_the_ui_build_wrote() {
    let index = concat!(env!("CARGO_MANIFEST_DIR"), "/../../ui/dist/index.html");
    let Ok(built) = std::fs::read(index) else {
        return;
    };

    let embedded = orrery_api::assets::embedded().file("index.html").unwrap();

    assert_eq!(embedded.as_ref(), built.as_slice());
}
