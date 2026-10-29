//! A process of the `all` role against fresh ClickHouse and Postgres
//! databases, for the HTTP tests of the orrery API and the LangSmith
//! reads.

#![allow(dead_code)]

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use orrery_api::{ApiConfig, AppParts, AppState, AuthConfig, AuthMode, Authenticator};
use orrery_blob::{ArchiveConfig, ArchiveWriter, BlobStore, UrlSigner};
use orrery_core::ids::{OrganizationId, RunId, WorkspaceScope};
use orrery_core::secret::SecretBytes;
use orrery_core::time::Timestamp;
use orrery_ingest::testing::dotted_order;
use orrery_ingest::{Ingest, IngestConfig, IngestStores};
use orrery_meta::testing::TestDatabase;
use orrery_storage::testing::TestClickHouse;
use serde_json::{Value, json};
use tower::ServiceExt as _;
use url::Url;

/// The stores, the services and a key of the default workspace.
pub struct Fixture {
    pub ch: TestClickHouse,
    pub pg: TestDatabase,
    pub blob: BlobStore,
    pub archive: Arc<ArchiveWriter>,
    pub ingest: Ingest,
    pub auth: Arc<Authenticator>,
    pub scope: WorkspaceScope,
    pub organization: OrganizationId,
    pub key: String,
    dir: tempfile::TempDir,
}

impl Fixture {
    /// A process with API-key authentication.
    pub async fn new() -> Self {
        Self::with_mode(false).await
    }

    /// A process in local mode (no key needed in the default
    /// organization).
    pub async fn local() -> Self {
        Self::with_mode(true).await
    }

    async fn with_mode(local: bool) -> Self {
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
        let ingest = Ingest::start(
            IngestStores {
                storage: Arc::new(ch.storage.clone()),
                meta: pg.meta.clone(),
                blob: blob.clone(),
                archive: Arc::clone(&archive),
            },
            IngestConfig::default(),
        );
        let mode = if local {
            AuthMode::Local {
                organization_id: tenant.organization.id,
                workspace_id: tenant.workspace.id,
            }
        } else {
            AuthMode::ApiKey
        };
        let auth = Arc::new(Authenticator::new(
            pg.meta.clone(),
            mode,
            AuthConfig::default(),
        ));
        Self {
            ch,
            pg,
            blob,
            archive,
            ingest,
            auth,
            scope,
            organization: tenant.organization.id,
            key,
            dir,
        }
    }

    /// The router of an `all` process.
    pub fn router(&self) -> Router {
        orrery_api::router(self.state(ApiConfig::default()))
    }

    /// Where the blob store keeps its files (the archive among them).
    pub fn blob_dir(&self) -> &std::path::Path {
        self.dir.path()
    }

    /// The state of an `all` process with `api` settings.
    pub fn state(&self, api: ApiConfig) -> AppState {
        AppState::new(AppParts {
            storage: Arc::new(self.ch.storage.clone()),
            meta: self.pg.meta.clone(),
            blob: self.blob.clone(),
            archive: Arc::clone(&self.archive),
            auth: Arc::clone(&self.auth),
            api: Some(api),
            ingest: Some(self.ingest.clone()),
            url_signer: Some(UrlSigner::new(&SecretBytes::new(vec![7; 32])).unwrap()),
            public_url: None,
        })
    }

    /// Stops the services and drops the databases.
    pub async fn drop(self) {
        self.ingest.shutdown().await;
        self.archive.shutdown().await;
        self.ch.drop().await;
        self.pg.drop().await;
    }

    /// Ingests LangSmith run operations (`{"post": [...], "patch": [...]}`)
    /// and waits until they are stored.
    pub async fn ingest_batch(&self, router: &Router, batch: &Value) {
        let request = Request::post("/langsmith/runs/batch")
            .header("x-api-key", &self.key)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(batch).unwrap()))
            .unwrap();
        let response = send(router, request).await;
        assert_eq!(response.status, StatusCode::ACCEPTED, "{}", response.body);
    }
}

/// A fake OpenAI-compatible provider on a local port, answering every
/// chat completion with `OK` and its usage (12 prompt and 2 completion
/// tokens).
pub async fn fake_provider() -> std::net::SocketAddr {
    let app = Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(|| async {
            (
                [("content-type", "application/json")],
                r#"{"id": "c1", "choices": [{"message": {"role": "assistant", "content": "OK"}}], "usage": {"prompt_tokens": 12, "completion_tokens": 2}}"#,
            )
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    addr
}

/// BYOK parts that reach a local fake provider over plain http (local
/// mode, `127.0.0.1` allowlisted, no roots needed), with a test master
/// key.
pub fn local_byok() -> orrery_api::Byok {
    let policy = orrery_llm::EgressPolicy::new(&["127.0.0.1".to_owned()], true).unwrap();
    let client = orrery_llm::LlmClient::with_resolver(
        policy.clone(),
        orrery_llm::LlmConfig::default(),
        Arc::new(orrery_llm::SystemResolver),
        orrery_llm::Roots::Empty,
    )
    .unwrap();
    orrery_api::Byok {
        keys: Some(Arc::new(orrery_core::crypto::LocalKeyWrapper::new(
            orrery_core::crypto::MasterKey::new(&[9; 32]).unwrap(),
            Vec::new(),
        ))),
        policy,
        client: Some(client),
    }
}

/// A response with its body as JSON (`Value::Null` when it is not JSON)
/// and as bytes.
pub struct Answer {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Value,
    pub bytes: Vec<u8>,
}

/// Sends `request` through `router`.
pub async fn send(router: &Router, request: Request<Body>) -> Answer {
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), 64 << 20)
        .await
        .unwrap()
        .to_vec();
    let body = parse_any_depth(&bytes).unwrap_or(Value::Null);
    Answer {
        status,
        headers,
        body,
        bytes,
    }
}

/// A JSON body at any nesting: a response wraps values nested up to the
/// 1,000 levels a write accepts in a few levels more, deeper than
/// `serde_json`'s default limit of 128.
fn parse_any_depth(bytes: &[u8]) -> Option<Value> {
    use serde::Deserialize as _;
    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    deserializer.disable_recursion_limit();
    let value = Value::deserialize(&mut deserializer).ok()?;
    deserializer.end().ok()?;
    Some(value)
}

/// A request with an optional JSON body and the given API key.
pub fn request(
    method: Method,
    uri: &str,
    key: Option<&str>,
    body: Option<&Value>,
) -> Request<Body> {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(key) = key {
        builder = builder.header("x-api-key", key);
    }
    match body {
        Some(body) => builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(body).unwrap()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    }
}

/// `seconds` ago.
pub fn ago(seconds: i64) -> Timestamp {
    Timestamp::now().saturating_add_micros(-seconds * 1_000_000)
}

/// A LangSmith root run create in `project`.
pub fn root_run(id: RunId, start: Timestamp, project: &str, name: &str, run_type: &str) -> Value {
    json!({
        "id": id.to_string(), "trace_id": id.to_string(),
        "dotted_order": dotted_order(None, start, id), "name": name, "run_type": run_type,
        "start_time": start.to_rfc3339(), "session_name": project,
        "inputs": {"question": format!("what about {name}?")},
    })
}

/// A LangSmith child run create in `trace` under `parent` (whose dotted
/// order is `parent_order`).
pub struct Child<'a> {
    pub id: RunId,
    pub trace: RunId,
    pub parent: RunId,
    pub parent_order: &'a str,
    pub start: Timestamp,
}

/// The create of `child` in `project`.
pub fn child_run(child: &Child<'_>, project: &str, name: &str, run_type: &str) -> Value {
    let Child {
        id,
        trace,
        parent,
        parent_order,
        start,
    } = *child;
    json!({
        "id": id.to_string(), "trace_id": trace.to_string(),
        "parent_run_id": parent.to_string(),
        "dotted_order": dotted_order(Some(parent_order), start, id), "name": name,
        "run_type": run_type, "start_time": start.to_rfc3339(), "session_name": project,
        "inputs": {"prompt": name},
    })
}

/// `run` ended after `millis` with `outputs` (and `error`, if given).
pub fn ended(mut run: Value, millis: i64, outputs: &Value, error: Option<&str>) -> Value {
    let start = Timestamp::parse(run["start_time"].as_str().unwrap()).unwrap();
    run["end_time"] = json!(start.saturating_add_micros(millis * 1_000).to_rfc3339());
    run["outputs"] = outputs.clone();
    if let Some(error) = error {
        run["error"] = json!(error);
    }
    run
}

/// Outputs reporting token usage.
pub fn usage(input: u64, output: u64) -> Value {
    json!({"answer": "ok", "usage_metadata": {
        "input_tokens": input, "output_tokens": output, "total_tokens": input + output,
    }})
}

/// Exports one OTLP/protobuf request to `/v1/traces` into `project`.
pub async fn export_otlp(
    router: &Router,
    key: &str,
    project: &str,
    request: &orrery_ingest::testing::otlp::ExportTraceServiceRequest,
) {
    let request = Request::post("/v1/traces")
        .header("x-api-key", key)
        .header("langsmith-project", project)
        .header(header::CONTENT_TYPE, "application/x-protobuf")
        .body(Body::from(orrery_ingest::testing::otlp::encode(request)))
        .unwrap();
    let answer = send(router, request).await;
    assert_eq!(answer.status, StatusCode::OK, "{:?}", answer.bytes);
}
