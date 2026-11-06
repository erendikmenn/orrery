//! Request ids and the metrics endpoint against a process of the `all`
//! role on real ClickHouse and Postgres (`docs/architecture.md` section
//! 15).

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

mod support;

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, Method, Request, StatusCode, header};
use orrery_api::ApiConfig;
use orrery_api::observe::{REQUEST_ID, metrics_router};
use orrery_core::ids::RunId;
use serde_json::json;
use support::{Fixture, ago, request, root_run, send};

/// The value of the sample `series` (a metric name with its labels) in the
/// exposition `text`.
fn sample(text: &str, series: &str) -> Option<f64> {
    text.lines()
        .find_map(|line| line.strip_prefix(series)?.strip_prefix(' '))
        .and_then(|value| value.parse().ok())
}

/// The headers `docs/architecture.md` section 11.1 puts on every response.
fn assert_hardened(headers: &HeaderMap, context: &str) {
    for (name, value) in [
        ("x-content-type-options", "nosniff"),
        ("cross-origin-resource-policy", "same-origin"),
        ("cross-origin-opener-policy", "same-origin"),
        ("cross-origin-embedder-policy", "require-corp"),
    ] {
        assert_eq!(headers.get(name).unwrap(), value, "{context}: {name}");
    }
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn responses_echo_a_safe_request_id_or_a_fresh_one() {
    let fixture = Fixture::new().await;
    let router = fixture.router();

    let mut sent = request(Method::GET, "/healthz", None, None);
    sent.headers_mut()
        .insert(REQUEST_ID, "client-id-1".parse().unwrap());
    let answer = send(&router, sent).await;
    assert_eq!(answer.headers[&REQUEST_ID], "client-id-1");

    // A value that could forge log lines is replaced.
    let mut sent = request(Method::GET, "/api/v1/workspaces", Some(&fixture.key), None);
    sent.headers_mut()
        .insert(REQUEST_ID, "a b\"c".parse().unwrap());
    let answer = send(&router, sent).await;
    assert_eq!(answer.status, StatusCode::OK);
    let id = answer.headers[&REQUEST_ID].to_str().unwrap();
    assert!(uuid::Uuid::parse_str(id).is_ok(), "{id}");

    // Errors and unknown paths carry one too.
    let answer = send(&router, request(Method::GET, "/nowhere", None, None)).await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
    assert!(answer.headers.contains_key(&REQUEST_ID));
    let answer = send(
        &router,
        request(Method::GET, "/api/v1/workspaces", None, None),
    )
    .await;
    assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
    assert!(answer.headers.contains_key(&REQUEST_ID));

    fixture.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn unmatched_requests_echo_the_request_id_for_any_method() {
    let fixture = Fixture::new().await;
    // The composition of a process serving /metrics on its main listener:
    // a merge must not drop the observed fallback.
    let state = fixture.state(ApiConfig::default());
    let router = orrery_api::router(state.clone()).merge(metrics_router(state));
    let custom = Method::from_bytes(b"CUSTOM").unwrap();
    for (method, path, status) in [
        (custom.clone(), "/nowhere", StatusCode::NOT_FOUND),
        (Method::GET, "/nowhere", StatusCode::NOT_FOUND),
        (Method::DELETE, "/nowhere/deeper", StatusCode::NOT_FOUND),
        (custom.clone(), "/healthz", StatusCode::METHOD_NOT_ALLOWED),
        (Method::POST, "/healthz", StatusCode::METHOD_NOT_ALLOWED),
        (custom.clone(), "/api/v1/nowhere", StatusCode::NOT_FOUND),
        (custom, "/langsmith/nowhere", StatusCode::NOT_IMPLEMENTED),
        (Method::GET, "/metrics", StatusCode::OK),
    ] {
        let mut sent = request(method.clone(), path, None, None);
        sent.headers_mut()
            .insert(REQUEST_ID, "fallback-id".parse().unwrap());
        let answer = send(&router, sent).await;
        assert_eq!(answer.status, status, "{method} {path}");
        assert_eq!(
            answer.headers.get(&REQUEST_ID).map(HeaderValue::as_bytes),
            Some(b"fallback-id".as_slice()),
            "{method} {path}"
        );
        assert_hardened(&answer.headers, &format!("{method} {path}"));
    }
    fixture.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn json_answers_and_errors_carry_the_hardening_headers() {
    let fixture = Fixture::new().await;
    let router = fixture.router();
    let key = Some(fixture.key.as_str());
    for (path, key, status) in [
        ("/api/v1/projects", key, StatusCode::OK),
        ("/api/v1/projects", None, StatusCode::UNAUTHORIZED),
        ("/langsmith/info", None, StatusCode::OK),
        ("/langsmith/sessions", None, StatusCode::UNAUTHORIZED),
        ("/healthz", None, StatusCode::OK),
    ] {
        let answer = send(&router, request(Method::GET, path, key, None)).await;
        assert_eq!(answer.status, status, "{path}");
        assert_hardened(&answer.headers, path);
    }
    fixture.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn metrics_count_requests_ingest_writes_and_reads() {
    let fixture = Fixture::new().await;
    let state = fixture.state(ApiConfig::default());
    let router = orrery_api::router(state.clone()).merge(metrics_router(state));

    let run = root_run(RunId::new_v7(), ago(5), "metrics", "root", "chain");
    fixture
        .ingest_batch(&router, &json!({"post": [run], "patch": []}))
        .await;
    let answer = send(
        &router,
        request(Method::GET, "/api/v1/projects", Some(&fixture.key), None),
    )
    .await;
    assert_eq!(answer.status, StatusCode::OK);

    let answer = send(
        &router,
        Request::get("/metrics").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(
        answer.headers[header::CONTENT_TYPE],
        orrery_core::metrics::CONTENT_TYPE
    );
    let text = String::from_utf8(answer.bytes).unwrap();
    let at_least_one = |series: &str| {
        let value = sample(&text, series).unwrap_or_else(|| panic!("{series} missing:\n{text}"));
        assert!(value >= 1.0, "{series} = {value}");
    };
    at_least_one(
        r#"orrery_http_requests_total{method="POST",route="/langsmith/runs/batch",status="202"}"#,
    );
    at_least_one(
        r#"orrery_http_requests_total{method="GET",route="/api/v1/projects",status="200"}"#,
    );
    at_least_one(
        r#"orrery_http_request_duration_seconds_count{method="GET",route="/api/v1/projects"}"#,
    );
    at_least_one(r#"orrery_ingest_requests_total{protocol="langsmith-batch",result="ok"}"#);
    at_least_one(r#"orrery_ingest_operations_total{protocol="langsmith-batch",result="accepted"}"#);
    at_least_one(r#"orrery_ingest_body_bytes_total{protocol="langsmith-batch"}"#);
    at_least_one(r#"orrery_writer_groups_total{outcome="ok"}"#);
    at_least_one("orrery_writer_group_rows_count");
    at_least_one(r#"orrery_archive_segments_total{outcome="ok"}"#);
    at_least_one(r#"orrery_blob_operations_total{operation="put",outcome="ok"}"#);
    at_least_one(r#"orrery_store_queries_total{operation="last_run_starts",outcome="ok"}"#);
    at_least_one(r#"orrery_memory_budget_bytes{budget="ingest"}"#);
    at_least_one(r#"orrery_memory_budget_bytes{budget="read"}"#);
    at_least_one("orrery_postgres_pool_max_connections");
    // No series is labelled with a workspace, project or run id.
    for id in [
        fixture.scope.workspace_id().to_string(),
        fixture.organization.to_string(),
    ] {
        assert!(!text.contains(&id), "{id} in the metrics");
    }
    assert!(text.ends_with("# EOF\n"));

    fixture.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn unresolved_project_fallback_is_exported_after_shutdown_flush() {
    let fixture = Fixture::new().await;
    let state = fixture.state(ApiConfig::default());
    let router = orrery_api::router(state.clone()).merge(metrics_router(state));
    let before = orrery_core::metrics::metrics()
        .ingest_unresolved_project
        .get();
    let id = RunId::new_v7();
    let start = ago(5);
    fixture
        .ingest_batch(
            &router,
            &json!({"post": [], "patch": [{
                "id": id, "trace_id": id, "start_time": start,
                "dotted_order": orrery_ingest::testing::dotted_order(None, start, id),
                "end_time": ago(1), "outputs": {"ok": true}
            }]}),
        )
        .await;
    assert_eq!(fixture.ingest.counters().unresolved_project, 0);
    fixture.ingest.shutdown().await;
    assert_eq!(fixture.ingest.counters().unresolved_project, 1);
    let answer = send(
        &router,
        Request::get("/metrics").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(answer.status, StatusCode::OK);
    let text = String::from_utf8(answer.bytes).unwrap();
    #[allow(clippy::cast_precision_loss)]
    let before = before as f64;
    assert!(sample(&text, "orrery_ingest_unresolved_project_total").unwrap() > before);
    fixture.drop().await;
}
