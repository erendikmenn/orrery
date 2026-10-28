//! OTLP/HTTP and OTLP/gRPC ingest over the wire, against real ClickHouse
//! and Postgres (`docs/architecture.md` sections 5.2 and 11.3).

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]
// Each test is one scenario over the wire, which reads best as one
// function.
#![allow(clippy::too_many_lines)]

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use orrery_api::{AppParts, AppState, AuthConfig, AuthMode, Authenticator};
use orrery_blob::{ArchiveConfig, ArchiveWriter, BlobStore};
use orrery_core::ids::{WorkspaceId, WorkspaceScope};
use orrery_core::time::Timestamp;
use orrery_ingest::otlp::proto::{ExportTraceServiceResponse, RpcStatus};
use orrery_ingest::testing::gzip;
use orrery_ingest::testing::otlp::{attributes, encode, request, run_id, span, span_id, trace_id};
use orrery_ingest::{Ingest, IngestConfig, IngestStores};
use orrery_meta::testing::TestDatabase;
use orrery_storage::Storage as _;
use orrery_storage::testing::TestClickHouse;
use prost::Message as _;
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
    organization: orrery_core::ids::OrganizationId,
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
            .create(&scope, "otlp", None)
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
            organization: tenant.organization.id,
            key,
            _dir: dir,
        }
    }

    fn router(&self, mode: AuthMode, with_ingest: bool) -> Router {
        orrery_api::router(AppState::new(AppParts {
            storage: Arc::new(self.ch.storage.clone()),
            meta: self.pg.meta.clone(),
            blob: self.blob.clone(),
            archive: Arc::clone(&self.archive),
            auth: Arc::new(Authenticator::new(
                self.pg.meta.clone(),
                mode,
                AuthConfig::default(),
            )),
            api: None,
            ingest: with_ingest.then(|| self.ingest.clone()),
            url_signer: None,
            public_url: None,
        }))
    }

    fn local(&self) -> AuthMode {
        AuthMode::Local {
            organization_id: self.organization,
            workspace_id: self.scope.workspace_id(),
        }
    }

    async fn drop(self) {
        self.ingest.shutdown().await;
        self.archive.shutdown().await;
        self.ch.drop().await;
        self.pg.drop().await;
    }
}

struct Reply {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    body: Vec<u8>,
}

async fn send(router: &Router, request: Request<Body>) -> Reply {
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let body = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap()
        .to_vec();
    Reply {
        status,
        headers,
        body,
    }
}

fn post(path: &str, content_type: &str) -> axum::http::request::Builder {
    Request::post(path).header(header::CONTENT_TYPE, content_type)
}

fn now_minus(seconds: i64) -> Timestamp {
    Timestamp::now().saturating_add_micros(-seconds * 1_000_000)
}

fn one_span() -> (Vec<u8>, orrery_core::ids::RunId) {
    let (trace, id) = (trace_id(), span_id());
    let request = request(
        vec![],
        vec![span(
            trace,
            id,
            None,
            "work",
            now_minus(5),
            Some(now_minus(1)),
            attributes(&[("gen_ai.operation.name", json!("execute_tool"))]),
        )],
    );
    (encode(&request), run_id(trace, id))
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn protobuf_and_json_exports_are_acknowledged_in_their_encoding() {
    let f = Fixture::new().await;
    let router = f.router(f.local(), true);

    let (body, run) = one_span();
    let reply = send(
        &router,
        post("/v1/traces", "application/x-protobuf")
            .body(Body::from(body))
            .unwrap(),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(
        reply.headers[header::CONTENT_TYPE],
        "application/x-protobuf"
    );
    let response = ExportTraceServiceResponse::decode(reply.body.as_slice()).unwrap();
    assert_eq!(response.partial_success, None);
    let stored =
        f.ch.storage
            .get_run(&f.scope, run, None)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(stored.summary.run_type.unwrap().as_str(), "tool");

    // JSON, gzip, one span of two rejected: partial success.
    let start = (now_minus(5).as_micros() * 1_000).to_string();
    let end = (now_minus(1).as_micros() * 1_000).to_string();
    let json_body = json!({"resourceSpans": [{"scopeSpans": [{"spans": [
        {"traceId": "5b8efff798038103d269b633813fc60c", "spanId": "eee19b7ec3c1b174",
         "name": "ok", "startTimeUnixNano": start, "endTimeUnixNano": end},
        {"traceId": "", "spanId": "eee19b7ec3c1b175", "name": "bad",
         "startTimeUnixNano": start, "endTimeUnixNano": end},
    ]}]}]});
    let reply = send(
        &router,
        post("/v1/traces", "application/json")
            .header(header::CONTENT_ENCODING, "gzip")
            .header("langsmith-project", "otlp-json")
            .body(Body::from(gzip(json_body.to_string().as_bytes())))
            .unwrap(),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.headers[header::CONTENT_TYPE], "application/json");
    let answer: Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(answer["partialSuccess"]["rejectedSpans"], "1");
    assert!(
        answer["partialSuccess"]["errorMessage"]
            .as_str()
            .unwrap()
            .contains("invalid trace id")
    );
    assert!(
        f.pg.meta
            .projects()
            .get_by_name(&f.scope, "otlp-json")
            .await
            .unwrap()
            .is_some()
    );
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn bad_requests_get_otlp_statuses() {
    let f = Fixture::new().await;
    let router = f.router(f.local(), true);
    let reply = send(
        &router,
        post("/v1/traces", "text/plain")
            .body(Body::from("x"))
            .unwrap(),
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    let reply = send(
        &router,
        post("/v1/traces", "application/x-protobuf")
            .body(Body::from(vec![0xff, 0xff, 0xff]))
            .unwrap(),
    )
    .await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    let status = RpcStatus::decode(reply.body.as_slice()).unwrap();
    assert_eq!(status.code, 3);
    assert!(status.message.contains("not an OTLP protobuf request"));
    let reply = send(
        &router,
        post("/v1/traces", "application/json")
            .body(Body::from("{not json"))
            .unwrap(),
    )
    .await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    let status: Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(status["code"], 3);
    let reply = send(
        &router,
        post("/v1/traces", "application/x-protobuf")
            .header(header::CONTENT_ENCODING, "br")
            .body(Body::from("x"))
            .unwrap(),
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    let reply = send(
        &router,
        Request::get("/v1/traces").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(reply.status, StatusCode::METHOD_NOT_ALLOWED);

    // A Langsmith-Project header in UTF-8 names its project (exporters
    // send OTEL_EXPORTER_OTLP_HEADERS values as they are); one that is
    // not UTF-8 is refused, never read as absent.
    let utf8_name = "проект-é";
    let (body, run) = one_span();
    let reply = send(
        &router,
        post("/v1/traces", "application/x-protobuf")
            .header(
                "langsmith-project",
                header::HeaderValue::from_bytes(utf8_name.as_bytes()).unwrap(),
            )
            .body(Body::from(body))
            .unwrap(),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    let project =
        f.pg.meta
            .projects()
            .get_by_name(&f.scope, utf8_name)
            .await
            .unwrap()
            .unwrap();
    let stored =
        f.ch.storage
            .get_run(&f.scope, run, None)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(stored.summary.project_id, project.id);
    let (body, run) = one_span();
    let reply = send(
        &router,
        post("/v1/traces", "application/x-protobuf")
            .header(
                "langsmith-project",
                header::HeaderValue::from_bytes(b"caf\xe9").unwrap(),
            )
            .body(Body::from(body))
            .unwrap(),
    )
    .await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    let status = RpcStatus::decode(reply.body.as_slice()).unwrap();
    assert!(
        status.message.contains("Langsmith-Project"),
        "{}",
        status.message
    );
    assert!(
        f.ch.storage
            .get_run(&f.scope, run, None)
            .await
            .unwrap()
            .is_none()
    );

    // Without ingest (the api role), /v1/traces and the LangSmith OTel
    // path answer 501 like other paths of another role.
    let api = f.router(f.local(), false);
    let (body, _) = one_span();
    let reply = send(
        &api,
        post("/v1/traces", "application/x-protobuf")
            .body(Body::from(body.clone()))
            .unwrap(),
    )
    .await;
    assert_eq!(reply.status, StatusCode::NOT_IMPLEMENTED);
    assert_eq!(
        reply.headers[axum::http::header::CONTENT_TYPE],
        "application/x-protobuf"
    );
    let reply = send(
        &api,
        post("/langsmith/otel/v1/traces", "application/x-protobuf")
            .body(Body::from(body))
            .unwrap(),
    )
    .await;
    assert_eq!(reply.status, StatusCode::NOT_IMPLEMENTED);
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn api_keys_come_as_x_api_key_or_bearer() {
    let f = Fixture::new().await;
    let router = f.router(AuthMode::ApiKey, true);
    let (body, run) = one_span();
    let export = |path: &str| post(path, "application/x-protobuf");

    let reply = send(
        &router,
        export("/v1/traces").body(Body::from(body.clone())).unwrap(),
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    assert_eq!(RpcStatus::decode(reply.body.as_slice()).unwrap().code, 16);
    let reply = send(
        &router,
        export("/v1/traces")
            .header(header::AUTHORIZATION, format!("Bearer {}", f.key))
            .body(Body::from(body.clone()))
            .unwrap(),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    assert!(
        f.ch.storage
            .get_run(&f.scope, run, None)
            .await
            .unwrap()
            .is_some()
    );

    // The LangSmith exporter's path takes x-api-key and X-Tenant-Id; a
    // tenant other than the key's is 403.
    let reply = send(
        &router,
        export("/langsmith/otel/v1/traces")
            .header("x-api-key", &f.key)
            .header("x-tenant-id", WorkspaceId::new_v7().to_string())
            .body(Body::from(body.clone()))
            .unwrap(),
    )
    .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    assert_eq!(RpcStatus::decode(reply.body.as_slice()).unwrap().code, 7);
    let (body, run) = one_span();
    let reply = send(
        &router,
        export("/langsmith/otel/v1/traces")
            .header("x-api-key", &f.key)
            .header("x-tenant-id", f.scope.workspace_id().to_string())
            .header("langsmith-project", "ls-otel")
            .body(Body::from(body))
            .unwrap(),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    let stored =
        f.ch.storage
            .get_run(&f.scope, run, None)
            .await
            .unwrap()
            .unwrap();
    let project =
        f.pg.meta
            .projects()
            .get_by_name(&f.scope, "ls-otel")
            .await
            .unwrap()
            .unwrap();
    assert_eq!(stored.summary.project_id, project.id);

    // In local mode the exporter's empty x-api-key is no key.
    let local = f.router(f.local(), true);
    let (body, _) = one_span();
    let reply = send(
        &local,
        export("/langsmith/otel/v1/traces")
            .header("x-api-key", "")
            .body(Body::from(body))
            .unwrap(),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    f.drop().await;
}

/// A gRPC call's outcome: the HTTP status, `grpc-status` (from the
/// trailers, or the headers of a trailers-only answer) and the message.
struct GrpcReply {
    http: StatusCode,
    grpc_status: String,
    message: Option<Vec<u8>>,
    details: Option<String>,
}

async fn grpc_call(
    addr: std::net::SocketAddr,
    path: &str,
    headers: &[(&str, &str)],
    frame: Vec<u8>,
) -> GrpcReply {
    let headers: Vec<(&str, &[u8])> = headers
        .iter()
        .map(|(name, value)| (*name, value.as_bytes()))
        .collect();
    grpc_call_bytes(addr, path, &headers, frame).await
}

/// A gRPC call whose metadata values are bytes, not necessarily text.
async fn grpc_call_bytes(
    addr: std::net::SocketAddr,
    path: &str,
    headers: &[(&str, &[u8])],
    frame: Vec<u8>,
) -> GrpcReply {
    use http_body_util::BodyExt as _;
    let client = hyper_util::client::legacy::Client::builder(hyper_util::rt::TokioExecutor::new())
        .http2_only(true)
        .build_http::<http_body_util::Full<bytes::Bytes>>();
    let mut request = Request::post(format!("http://{addr}{path}"))
        .header(header::CONTENT_TYPE, "application/grpc")
        .header("te", "trailers");
    for (name, value) in headers {
        request = request.header(*name, header::HeaderValue::from_bytes(value).unwrap());
    }
    let request = request
        .body(http_body_util::Full::new(bytes::Bytes::from(frame)))
        .unwrap();
    let response = client.request(request).await.unwrap();
    let http = response.status();
    let head = response.headers().clone();
    let collected = response.into_body().collect().await.unwrap();
    let trailers = collected.trailers().cloned().unwrap_or_default();
    let body = collected.to_bytes();
    let field = |name: &str| {
        trailers
            .get(name)
            .or_else(|| head.get(name))
            .map(|v| v.to_str().unwrap().to_owned())
    };
    let message = (body.len() >= 5).then(|| body[5..].to_vec());
    GrpcReply {
        http,
        grpc_status: field("grpc-status").unwrap_or_default(),
        message,
        details: field("grpc-status-details-bin"),
    }
}

async fn grpc_server(
    router_state: AppState,
) -> (std::net::SocketAddr, tokio::sync::oneshot::Sender<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(orrery_api::otlp::grpc::serve(
        listener,
        router_state,
        async {
            let _ = stopped.await;
        },
    ));
    (addr, stop)
}

impl Fixture {
    fn state(&self, mode: AuthMode) -> AppState {
        AppState::new(AppParts {
            storage: Arc::new(self.ch.storage.clone()),
            meta: self.pg.meta.clone(),
            blob: self.blob.clone(),
            archive: Arc::clone(&self.archive),
            auth: Arc::new(Authenticator::new(
                self.pg.meta.clone(),
                mode,
                AuthConfig::default(),
            )),
            api: None,
            ingest: Some(self.ingest.clone()),
            url_signer: None,
            public_url: None,
        })
    }
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn grpc_exports_are_answered_with_grpc_statuses() {
    use orrery_ingest::testing::otlp::grpc_frame;
    const EXPORT: &str = "/opentelemetry.proto.collector.trace.v1.TraceService/Export";

    let f = Fixture::new().await;
    let (addr, stop) = grpc_server(f.state(f.local())).await;

    // A gzip-compressed message, with one valid and one invalid span.
    let (trace, good, bad) = (trace_id(), span_id(), span_id());
    let mut invalid = span(
        trace,
        bad,
        None,
        "bad",
        now_minus(5),
        Some(now_minus(1)),
        vec![],
    );
    invalid.trace_id = bytes::Bytes::from_static(&[0; 16]);
    let message = encode(&request(
        vec![],
        vec![
            span(
                trace,
                good,
                None,
                "good",
                now_minus(5),
                Some(now_minus(1)),
                vec![],
            ),
            invalid,
        ],
    ));
    let reply = grpc_call(
        addr,
        EXPORT,
        &[
            ("grpc-encoding", "gzip"),
            ("langsmith-project", "grpc-project"),
        ],
        grpc_frame(&gzip(&message), true),
    )
    .await;
    assert_eq!(
        (reply.http, reply.grpc_status.as_str()),
        (StatusCode::OK, "0")
    );
    let response = ExportTraceServiceResponse::decode(reply.message.unwrap().as_slice()).unwrap();
    assert_eq!(response.partial_success.unwrap().rejected_spans, 1);
    let stored =
        f.ch.storage
            .get_run(&f.scope, run_id(trace, good), None)
            .await
            .unwrap()
            .unwrap();
    let project =
        f.pg.meta
            .projects()
            .get_by_name(&f.scope, "grpc-project")
            .await
            .unwrap()
            .unwrap();
    assert_eq!(stored.summary.project_id, project.id);

    // Errors are gRPC statuses.
    let reply = grpc_call(
        addr,
        "/opentelemetry.proto.collector.trace.v1.TraceService/Other",
        &[],
        grpc_frame(b"", false),
    )
    .await;
    assert_eq!(reply.grpc_status, "12");
    let reply = grpc_call(addr, EXPORT, &[], grpc_frame(b"\xff\xff", false)).await;
    assert_eq!(reply.grpc_status, "3");
    let reply = grpc_call(
        addr,
        EXPORT,
        &[("grpc-encoding", "snappy")],
        grpc_frame(b"x", true),
    )
    .await;
    assert_eq!(reply.grpc_status, "12");
    // Metadata that is not text is refused, never read as absent: a
    // project name not in UTF-8, a workspace that is not text.
    let (body, run) = one_span();
    let reply = grpc_call_bytes(
        addr,
        EXPORT,
        &[("langsmith-project", b"caf\xe9")],
        grpc_frame(&body, false),
    )
    .await;
    assert_eq!(reply.grpc_status, "3");
    let reply = grpc_call_bytes(
        addr,
        EXPORT,
        &[("x-workspace-id", b"\xff")],
        grpc_frame(&body, false),
    )
    .await;
    assert_eq!(reply.grpc_status, "3");
    assert!(
        f.ch.storage
            .get_run(&f.scope, run, None)
            .await
            .unwrap()
            .is_none()
    );
    let utf8_name = "grpc-проект";
    let reply = grpc_call_bytes(
        addr,
        EXPORT,
        &[("langsmith-project", utf8_name.as_bytes())],
        grpc_frame(&body, false),
    )
    .await;
    assert_eq!(reply.grpc_status, "0");
    let project =
        f.pg.meta
            .projects()
            .get_by_name(&f.scope, utf8_name)
            .await
            .unwrap()
            .unwrap();
    let stored =
        f.ch.storage
            .get_run(&f.scope, run, None)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(stored.summary.project_id, project.id);
    let _ = stop.send(());

    // With API keys, a call without one is UNAUTHENTICATED; with one as
    // Bearer metadata it is stored.
    let (addr, stop) = grpc_server(f.state(AuthMode::ApiKey)).await;
    let (body, run) = one_span();
    let reply = grpc_call(addr, EXPORT, &[], grpc_frame(&body, false)).await;
    assert_eq!(reply.grpc_status, "16");
    assert!(reply.details.is_some());
    let bearer = format!("Bearer {}", f.key);
    let reply = grpc_call(
        addr,
        EXPORT,
        &[("authorization", bearer.as_str())],
        grpc_frame(&body, false),
    )
    .await;
    assert_eq!(reply.grpc_status, "0");
    assert!(
        f.ch.storage
            .get_run(&f.scope, run, None)
            .await
            .unwrap()
            .is_some()
    );
    let _ = stop.send(());
    f.drop().await;
}
