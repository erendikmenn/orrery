//! The LangSmith-compatible endpoints over HTTP, against real ClickHouse
//! and Postgres (`docs/contracts/langsmith-compat.md` sections 2 to 4 and
//! 9).

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use orrery_api::{AppParts, AppState, AuthConfig, AuthMode, Authenticator};
use orrery_blob::{ArchiveConfig, ArchiveWriter, BlobStore, UrlSigner};
use orrery_core::ids::{FeedbackId, RunId, WorkspaceScope};
use orrery_core::secret::SecretBytes;
use orrery_core::time::Timestamp;
use orrery_ingest::testing::{Multipart, dotted_order, gzip, zstd};
use orrery_ingest::{Ingest, IngestConfig, IngestStores};
use orrery_meta::testing::TestDatabase;
use orrery_storage::Storage as _;
use orrery_storage::testing::TestClickHouse;
use serde_json::{Value, json};
use tower::ServiceExt as _;
use url::Url;

struct Fixture {
    ch: TestClickHouse,
    pg: TestDatabase,
    blob: BlobStore,
    archive: Arc<ArchiveWriter>,
    ingest: Ingest,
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
        let ingest = Ingest::start(
            IngestStores {
                storage: Arc::new(ch.storage.clone()),
                meta: pg.meta.clone(),
                blob: blob.clone(),
                archive: Arc::clone(&archive),
            },
            IngestConfig::default(),
        );
        Self {
            ch,
            pg,
            blob,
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
        orrery_api::router(AppState::new(AppParts {
            storage: Arc::new(self.ch.storage.clone()),
            meta: self.pg.meta.clone(),
            blob: self.blob.clone(),
            archive: Arc::clone(&self.archive),
            auth: Arc::new(Authenticator::new(
                self.pg.meta.clone(),
                AuthMode::ApiKey,
                AuthConfig::default(),
            )),
            api: (!with_ingest).then(orrery_api::ApiConfig::default),
            ingest: with_ingest.then(|| self.ingest.clone()),
            url_signer: Some(UrlSigner::new(&SecretBytes::new(vec![7; 32])).unwrap()),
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
    // Payloads may nest deeper than serde_json's own limit.
    let body = std::str::from_utf8(&bytes)
        .ok()
        .and_then(|text| orrery_core::json::parse(text).ok())
        .unwrap_or(Value::Null);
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
    // Other methods of served paths: P2 endpoints that match a served
    // path (`get_run_stats`, JS `listGroupRuns`) and wrong methods.
    let run = RunId::new_v7().to_string();
    for (method, path) in [
        ("POST", "/langsmith/runs/stats".to_owned()),
        ("POST", "/langsmith/runs/group".to_owned()),
        ("POST", "/langsmith/runs/rules".to_owned()),
        ("DELETE", format!("/langsmith/runs/{run}")),
        ("POST", "/langsmith/info".to_owned()),
        ("GET", "/langsmith/runs/multipart".to_owned()),
        ("GET", "/langsmith/otel/v1/traces".to_owned()),
        // Presigned feedback is P2, and `tokens` is not a feedback id.
        ("GET", "/langsmith/feedback/tokens".to_owned()),
        ("POST", "/langsmith/feedback/tokens".to_owned()),
        ("GET", "/langsmith/feedback/tokens/some-token".to_owned()),
    ] {
        let (status, body, _) = send(&router, empty(method, &path, &key_header(&f.key))).await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{method} {path}");
        assert!(body["detail"].is_string(), "{method} {path}");
    }
    let (status, body, _) = send(
        &f.router(false),
        empty(
            "PUT",
            &format!("/langsmith/sessions/{run}"),
            &key_header(&f.key),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    assert!(body["detail"].is_string());
    // A process that does not run ingest never answers 404 for it.
    let api_role = f.router(false);
    let key = [("x-api-key", f.key.as_str())];
    let (status, _, _) = send(&api_role, empty("POST", "/langsmith/runs/multipart", &key)).await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    f.drop().await;
}

fn key_header(key: &str) -> [(&str, &str); 1] {
    [("x-api-key", key)]
}

async fn get_run(router: &Router, key: &str, id: &str) -> (StatusCode, Value) {
    let request = Request::get(format!("/langsmith/runs/{id}"))
        .header("x-api-key", key)
        .header(header::HOST, "orrery.test")
        .body(Body::empty())
        .unwrap();
    let (status, body, _) = send(router, request).await;
    (status, body)
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn runs_read_back_in_the_langsmith_shape() {
    let f = Fixture::new().await;
    let router = f.router(true);
    let (root, child) = (RunId::new_v7(), RunId::new_v7());
    let (root_start, child_start) = (now_minus(10), now_minus(9));
    let root_order = dotted_order(None, root_start, root);
    let child_order = dotted_order(Some(&root_order), child_start, child);
    let big = "x".repeat(70_000);
    let child_post = json!({
        "id": child.to_string(), "trace_id": root.to_string(), "dotted_order": child_order,
        "parent_run_id": root.to_string(), "name": "llm", "run_type": "llm",
        "start_time": child_start.to_rfc3339(), "session_name": "reads",
    });
    let mut child_patch = child_post.clone();
    child_patch["end_time"] = json!(now_minus(8).to_rfc3339());
    let feedback = FeedbackId::new_v7();
    let multipart = Multipart::new()
        .json(&format!("post.{root}"), &{
            let mut root_run = run(root, root_start);
            root_run["session_name"] = json!("reads");
            root_run
        })
        .json(&format!("post.{child}"), &child_post)
        .json(&format!("post.{child}.inputs"), &json!({"prompt": "hi"}))
        .part(&format!("attachment.{child}.notes"), "text/plain; length=5", b"hello")
        .json(&format!("patch.{child}"), &child_patch)
        .json(
            &format!("patch.{child}.outputs"),
            &json!({"text": big, "usage_metadata": {
                "input_tokens": 3, "output_tokens": 4, "total_tokens": 7,
                "input_token_details": {"cache_read": 2}, "total_cost": 0.25,
            }}),
        )
        .json(
            &format!("feedback.{feedback}"),
            &json!({"run_id": child.to_string(), "trace_id": root.to_string(), "key": "good", "score": true}),
        );
    let content_type = multipart.content_type();
    let request = Request::post("/langsmith/runs/multipart")
        .header("x-api-key", &f.key)
        .header(header::CONTENT_TYPE, content_type)
        .body(Body::from(multipart.finish()))
        .unwrap();
    assert_eq!(send(&router, request).await.0, StatusCode::ACCEPTED);

    let (status, body) = get_run(&router, &f.key, &child.to_string()).await;
    assert_eq!(status, StatusCode::OK);
    let project =
        f.pg.meta
            .projects()
            .get_by_name(&f.scope, "reads")
            .await
            .unwrap()
            .unwrap();
    assert_eq!(body["id"], child.to_string());
    assert_eq!(body["name"], "llm");
    assert_eq!(body["run_type"], "llm");
    assert_eq!(body["status"], "success");
    assert_eq!(body["trace_id"], root.to_string());
    assert_eq!(body["parent_run_id"], root.to_string());
    assert_eq!(body["parent_run_ids"], json!([root.to_string()]));
    assert_eq!(body["dotted_order"], child_order);
    assert_eq!(body["session_id"], project.id.to_string());
    assert_eq!(body["inputs"], json!({"prompt": "hi"}));
    // The outputs were offloaded; the full value comes back.
    assert_eq!(body["outputs"]["text"].as_str().unwrap().len(), 70_000);
    assert_eq!(
        (
            body["prompt_tokens"].clone(),
            body["completion_tokens"].clone(),
            body["total_tokens"].clone()
        ),
        (json!(3), json!(4), json!(7))
    );
    assert_eq!(body["prompt_token_details"], json!({"cache_read": 2}));
    assert_eq!(body["total_cost"], json!(0.25));
    assert_eq!(body["feedback_stats"]["good"]["n"], 1);
    assert!(body["app_path"].is_null());
    let attachment = &body["s3_urls"]["attachment.notes"];
    assert_eq!(attachment["mime_type"], "text/plain");
    let url = attachment["presigned_url"].as_str().unwrap();
    let path = url.strip_prefix("http://orrery.test").unwrap();
    let response = router
        .clone()
        .oneshot(Request::get(path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 1024)
        .await
        .unwrap();
    assert_eq!(&bytes[..], b"hello");
    // Over HTTP/2 the host comes as the request target's authority, with
    // no Host header: the attachments are listed the same way.
    let request = Request::get(format!("http://orrery.test/langsmith/runs/{child}"))
        .header("x-api-key", &f.key)
        .body(Body::empty())
        .unwrap();
    let (status, body, _) = send(&router, request).await;
    assert_eq!(status, StatusCode::OK);
    let url = body["s3_urls"]["attachment.notes"]["presigned_url"]
        .as_str()
        .unwrap();
    assert!(url.starts_with("http://orrery.test/"), "{url}");
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn incomplete_runs_never_read_with_null_required_fields() {
    let f = Fixture::new().await;
    let router = f.router(true);
    // The end of a run whose create has not arrived.
    let early = RunId::new_v7();
    let start = now_minus(6);
    let patch = json!({
        "id": early.to_string(), "trace_id": early.to_string(),
        "dotted_order": dotted_order(None, start, early), "end_time": now_minus(5).to_rfc3339(),
        "session_name": "incomplete",
    });
    let request = Request::post("/langsmith/runs/batch")
        .header("x-api-key", &f.key)
        .body(Body::from(
            serde_json::to_vec(&json!({"patch": [patch]})).unwrap(),
        ))
        .unwrap();
    assert_eq!(send(&router, request).await.0, StatusCode::ACCEPTED);
    let (status, body) = get_run(&router, &f.key, &early.to_string()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["name"], "");
    assert_eq!(body["run_type"], "chain");
    assert_eq!(body["inputs"], json!({}));
    assert_eq!(body["status"], "success");
    assert_eq!(body["dotted_order"], dotted_order(None, start, early));

    // A manual child of an unknown parent stores no dotted_order; it is
    // derived from the trace.
    let (orphan, parent) = (RunId::new_v7(), RunId::new_v7());
    let create = json!({
        "id": orphan.to_string(), "parent_run_id": parent.to_string(),
        "start_time": start.to_rfc3339(), "name": "orphan",
    });
    let request = Request::post("/langsmith/runs")
        .header("x-api-key", &f.key)
        .body(Body::from(serde_json::to_vec(&create).unwrap()))
        .unwrap();
    assert_eq!(send(&router, request).await.0, StatusCode::ACCEPTED);
    let (status, body) = get_run(&router, &f.key, &orphan.to_string()).await;
    assert_eq!(status, StatusCode::OK);
    let derived = body["dotted_order"].as_str().unwrap();
    assert!(derived.ends_with(&orphan.to_string()), "{derived}");
    assert_eq!(body["parent_run_id"], parent.to_string());

    let (status, body) = get_run(&router, &f.key, &RunId::new_v7().to_string()).await;
    assert_eq!(
        (status, body),
        (StatusCode::NOT_FOUND, json!({"detail": "run not found"}))
    );
    let (status, _) = get_run(&router, &f.key, "nope").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let request = Request::get(format!("/langsmith/runs/{orphan}"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&router, request).await.0, StatusCode::UNAUTHORIZED);
    f.drop().await;
}

/// `{"k": {"k": ... 1}}`, `depth` objects deep, as text.
fn deep_text(depth: usize) -> String {
    format!("{}1{}", "{\"k\":".repeat(depth), "}".repeat(depth))
}

/// The same as a value.
fn deep_object(depth: usize) -> Value {
    orrery_core::json::parse(&deep_text(depth)).unwrap()
}

/// The text of `run` with `inputs` set to the JSON text `raw`.
fn with_raw_inputs(run: &Value, raw: &str) -> String {
    let mut text = serde_json::to_string(run).unwrap();
    text.pop();
    format!("{text},\"inputs\":{raw}}}")
}

/// How many objects deep `value` nests under `"k"`.
fn object_depth(mut value: &Value) -> usize {
    let mut depth = 0;
    while let Some(inner) = value.get("k") {
        depth += 1;
        value = inner;
    }
    depth
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn deeply_nested_payloads_are_stored_and_read_back() {
    let f = Fixture::new().await;
    let router = f.router(true);
    let key = f.key.as_str();
    // Deeper than serde_json's limit of 128, as orjson (254 levels) and
    // JSON.stringify (any) write them.
    let deep = deep_object(300);
    let (batched, single, part) = (RunId::new_v7(), RunId::new_v7(), RunId::new_v7());
    let mut run_batched = run(batched, now_minus(5));
    run_batched["inputs"] = json!({"payload": deep});
    let run_too_deep = with_raw_inputs(&run(RunId::new_v7(), now_minus(5)), &deep_text(5_000));
    let body = format!("{{\"post\": [{run_batched}, {run_too_deep}]}}");
    let request = Request::post("/langsmith/runs/batch")
        .header("x-api-key", key)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .unwrap();
    let (status, _, _) = send(&router, request).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(
        f.ingest
            .counters()
            .rejected(orrery_ingest::RejectReason::TooDeep),
        1
    );

    let mut run_single = run(single, now_minus(4));
    run_single["outputs"] = json!({"payload": deep});
    let request = |body: String| {
        Request::post("/langsmith/runs")
            .header("x-api-key", key)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body))
            .unwrap()
    };
    let (status, _, _) = send(&router, request(run_single.to_string())).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let too_deep = with_raw_inputs(&run(RunId::new_v7(), now_minus(4)), &deep_text(5_000));
    let (status, body, _) = send(&router, request(too_deep)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        body["detail"].as_str().unwrap().contains("1,000 levels"),
        "{body}"
    );

    let multipart = Multipart::new()
        .json(&format!("post.{part}"), &run(part, now_minus(3)))
        .json(&format!("post.{part}.inputs"), &json!({"payload": deep}));
    let content_type = multipart.content_type();
    let request = Request::post("/langsmith/runs/multipart")
        .header("x-api-key", key)
        .header(header::CONTENT_TYPE, content_type)
        .body(Body::from(multipart.finish()))
        .unwrap();
    let (status, _, _) = send(&router, request).await;
    assert_eq!(status, StatusCode::ACCEPTED);

    for (id, field) in [(batched, "inputs"), (single, "outputs"), (part, "inputs")] {
        let (status, body) = get_run(&router, key, &id.to_string()).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(object_depth(&body[field]["payload"]), 300, "{id} {field}");
    }
    f.drop().await;
}
