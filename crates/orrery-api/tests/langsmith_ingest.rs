//! The LangSmith ingest endpoints over HTTP, against real ClickHouse and
//! Postgres (`docs/contracts/langsmith-compat.md` sections 2 to 4).

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use orrery_api::{AppParts, AppState, AuthConfig, AuthMode, Authenticator};
use orrery_blob::{ArchiveConfig, ArchiveWriter, BlobStore};
use orrery_core::ids::{RunId, WorkspaceScope};
use orrery_core::time::Timestamp;
use orrery_ingest::testing::{Multipart, dotted_order, gzip, zstd};
use orrery_ingest::{IngestConfig, IngestStores, LangSmithIngest};
use orrery_meta::testing::TestDatabase;
use orrery_storage::Storage as _;
use orrery_storage::testing::TestClickHouse;
use serde_json::{Value, json};
use tower::ServiceExt as _;
use url::Url;

struct Fixture {
    ch: TestClickHouse,
    pg: TestDatabase,
    archive: Arc<ArchiveWriter>,
    ingest: LangSmithIngest,
    scope: WorkspaceScope,
    key: String,
    _dir: tempfile::TempDir,
}

impl Fixture {
    async fn new() -> Self {
        let ch = TestClickHouse::create().await;
        let pg = TestDatabase::create().await;
        let tenant = pg.meta.ensure_local_tenant().await.unwrap();
        #[allow(clippy::disallowed_methods)]
        let scope = tenant.workspace.scope();
        let key = pg
            .meta
            .api_keys()
            .create(&scope, "test", None)
            .await
            .unwrap()
            .key
            .expose()
            .clone();
        let dir = tempfile::tempdir().unwrap();
        let blob = BlobStore::open(&Url::from_directory_path(dir.path()).unwrap())
            .await
            .unwrap();
        let archive = Arc::new(ArchiveWriter::start(
            blob.clone(),
            ArchiveConfig {
                flush_interval: Duration::from_millis(20),
                ..ArchiveConfig::default()
            },
        ));
        let ingest = LangSmithIngest::start(
            IngestStores {
                storage: Arc::new(ch.storage.clone()),
                meta: pg.meta.clone(),
                blob,
                archive: Arc::clone(&archive),
            },
            IngestConfig::default(),
        );
        Self {
            ch,
            pg,
            archive,
            ingest,
            scope,
            key,
            _dir: dir,
        }
    }

    /// The process's router; `with_ingest` false is a process of the
    /// `api` role.
    fn router(&self, with_ingest: bool) -> Router {
        let blob = BlobStore::in_memory();
        orrery_api::router(AppState::new(AppParts {
            storage: Arc::new(self.ch.storage.clone()),
            meta: self.pg.meta.clone(),
            blob,
            archive: Arc::clone(&self.archive),
            auth: Arc::new(Authenticator::new(
                self.pg.meta.clone(),
                AuthMode::ApiKey,
                AuthConfig::default(),
            )),
            ingest: with_ingest.then(|| self.ingest.clone()),
            url_signer: None,
            public_url: None,
        }))
    }

    async fn drop(self) {
        self.ingest.shutdown().await;
        self.archive.shutdown().await;
        self.ch.drop().await;
        self.pg.drop().await;
    }
}

async fn send(
    router: &Router,
    request: Request<Body>,
) -> (StatusCode, Value, axum::http::HeaderMap) {
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, body, headers)
}

fn now_minus(seconds: i64) -> Timestamp {
    Timestamp::now().saturating_add_micros(-seconds * 1_000_000)
}

fn run(id: RunId, start: Timestamp) -> Value {
    json!({
        "id": id.to_string(), "trace_id": id.to_string(),
        "dotted_order": dotted_order(None, start, id), "name": "r", "run_type": "chain",
        "start_time": start.to_rfc3339(), "session_name": "http",
    })
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn info_is_public_and_exact() {
    let f = Fixture::new().await;
    for with_ingest in [true, false] {
        let (status, body, _) = send(
            &f.router(with_ingest),
            Request::get("/langsmith/info").body(Body::empty()).unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, orrery_api::langsmith::info::info_payload());
        assert_eq!(body["batch_ingest_config"]["size_limit"], 100);
        assert_eq!(body["instance_flags"]["zstd_compression_enabled"], true);
    }
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn multipart_and_batch_are_accepted_with_202() {
    let f = Fixture::new().await;
    let router = f.router(true);
    let (a, b) = (RunId::new_v7(), RunId::new_v7());
    let multipart = Multipart::new()
        .json(&format!("post.{a}"), &run(a, now_minus(5)))
        .json(&format!("post.{a}.inputs"), &json!({"q": "zstd"}));
    let content_type = multipart.content_type();
    let request = Request::post("/langsmith/runs/multipart")
        .header("x-api-key", &f.key)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CONTENT_ENCODING, "zstd")
        .body(Body::from(zstd(&multipart.finish())))
        .unwrap();
    let (status, body, _) = send(&router, request).await;
    assert_eq!((status, body), (StatusCode::ACCEPTED, json!({})));

    // A batch in which one operation is invalid: still 202.
    let mut bad = run(RunId::new_v7(), now_minus(5));
    bad["dotted_order"] = json!("garbage");
    let body = json!({"post": [run(b, now_minus(4)), bad]});
    let request = Request::post("/langsmith/runs/batch")
        .header("x-api-key", &f.key)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CONTENT_ENCODING, "gzip")
        .body(Body::from(gzip(&serde_json::to_vec(&body).unwrap())))
        .unwrap();
    let (status, body, _) = send(&router, request).await;
    assert_eq!((status, body), (StatusCode::ACCEPTED, json!({})));

    for id in [a, b] {
        let stored =
            f.ch.storage
                .get_run(&f.scope, id, None)
                .await
                .unwrap()
                .unwrap();
        assert_eq!(stored.summary.name.as_deref(), Some("r"));
    }
    assert_eq!(f.ingest.counters().rejected_total(), 1);
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn single_operations_answer_409_404_and_422() {
    let f = Fixture::new().await;
    let router = f.router(true);
    let id = RunId::new_v7();
    let create = || {
        Request::post("/langsmith/runs")
            .header("x-api-key", &f.key)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                serde_json::to_vec(&run(id, now_minus(3))).unwrap(),
            ))
            .unwrap()
    };
    let (status, body, _) = send(&router, create()).await;
    assert_eq!((status, body), (StatusCode::ACCEPTED, json!({})));
    let (status, body, _) = send(&router, create()).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(body["detail"].is_string());

    let patch = |run_id: &str| {
        Request::patch(format!("/langsmith/runs/{run_id}"))
            .header("x-api-key", &f.key)
            .body(Body::from(
                r#"{"end_time": 1793123064932, "outputs": {"x": 1}}"#,
            ))
            .unwrap()
    };
    let (status, _, _) = send(&router, patch(&id.to_string())).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let (status, body, _) = send(&router, patch(&RunId::new_v7().to_string())).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body, json!({"detail": "run not found"}));
    let (status, _, _) = send(&router, patch("not-a-uuid")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    let request = Request::post("/langsmith/runs")
        .header("x-api-key", &f.key)
        .body(Body::from(r#"{"id": "x"}"#))
        .unwrap();
    let (status, body, _) = send(&router, request).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["detail"], "invalid run: `id` must be a UUID");
    // A broken multipart envelope is unreadable: 422.
    let request = Request::post("/langsmith/runs/multipart")
        .header("x-api-key", &f.key)
        .header(header::CONTENT_TYPE, "multipart/form-data; boundary=B")
        .body(Body::from(
            "--B\r\nContent-Disposition: form-data; name=\"x\"\r\n\r\nno end",
        ))
        .unwrap();
    let (status, _, _) = send(&router, request).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn authentication_and_unimplemented_endpoints() {
    let f = Fixture::new().await;
    let router = f.router(true);
    let empty = |method: &str, path: &str, headers: &[(&str, &str)]| {
        let mut request = Request::builder().method(method).uri(path);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        request.body(Body::empty()).unwrap()
    };
    let (status, body, _) = send(&router, empty("POST", "/langsmith/runs/multipart", &[])).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(body["detail"].is_string());
    let bearer = [("authorization", f.key.as_str())];
    let (status, _, _) = send(&router, empty("POST", "/langsmith/runs/batch", &bearer)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let tenant = [("x-api-key", f.key.as_str()), ("x-tenant-id", "not-a-uuid")];
    let (status, _, _) = send(&router, empty("POST", "/langsmith/runs/batch", &tenant)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    for path in ["/langsmith/repos/x", "/langsmith/v2/runs", "/langsmith"] {
        let (status, body, _) = send(&router, empty("GET", path, &[])).await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{path}");
        assert!(body["detail"].is_string(), "{path}");
    }
    // A process that does not run ingest never answers 404 for it.
    let api_role = f.router(false);
    let key = [("x-api-key", f.key.as_str())];
    let (status, _, _) = send(&api_role, empty("POST", "/langsmith/runs/multipart", &key)).await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    f.drop().await;
}
