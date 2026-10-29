use super::*;
use axum::{Router, body::Body, http::StatusCode, response::Response, routing::post};
use serde_json::Value;

static NEXT_LEDGER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

async fn fixture(delay: Duration, status: StatusCode) -> (Options, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new().route(
        "/{*path}",
        post(move |request: axum::extract::Request| async move {
            tokio::time::sleep(delay).await;
            let body = if request.headers().get("content-type").unwrap() == "application/x-protobuf"
            {
                Vec::new()
            } else {
                b"{}".to_vec()
            };
            Response::builder()
                .status(status)
                .header("retry-after", "2")
                .body(Body::from(body))
                .unwrap()
        }),
    );
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../target/test-ledgers");
    tokio::fs::create_dir_all(&directory).await.unwrap();
    let ledger = directory.join(format!(
        "orrery-loadgen-{}-{}.jsonl",
        std::process::id(),
        NEXT_LEDGER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    (
        Options {
            endpoint,
            kind: Kind::Mixed,
            seed: 7,
            base_time_us: Some(1_793_232_000_123_456),
            requests: 10,
            concurrency: 2,
            rate: None,
            batch_size: 2,
            payload_bytes: 16,
            project: "loadgen-test".into(),
            ledger,
            timeout_ms: 2000,
        },
        server,
    )
}

#[tokio::test]
async fn every_attempt_has_a_ledger_row_and_existing_files_are_preserved() {
    let (options, server) = fixture(Duration::ZERO, StatusCode::ACCEPTED).await;
    let path = options.ledger.clone();
    let summary = run(options).await.unwrap();
    let ledger = tokio::fs::read_to_string(&path).await.unwrap();
    assert_eq!(summary.requests, 10);
    assert_eq!(summary.http_successes, 10);
    assert_eq!(summary.transport_errors, 0);
    assert_eq!(ledger.lines().count(), 10);
    let mut sequences = std::collections::BTreeSet::new();
    for line in ledger.lines() {
        let value: Value = serde_json::from_str(line).unwrap();
        assert_eq!(value["status"], 202);
        assert!(value["response_blake3"].is_string());
        assert_eq!(value["retry_after_s"], 2);
        assert!(
            value["ops"]
                .as_array()
                .unwrap()
                .iter()
                .all(|op| op["run"].is_string())
        );
        sequences.insert(value["sequence"].as_u64().unwrap());
        assert!(
            value["latency_us"].as_u64().unwrap() >= value["service_latency_us"].as_u64().unwrap()
        );
    }
    assert_eq!(sequences.len(), 10);
    let (mut duplicate, second) = fixture(Duration::ZERO, StatusCode::OK).await;
    duplicate.ledger = path.clone();
    assert!(run(duplicate).await.is_err());
    assert_eq!(tokio::fs::read_to_string(&path).await.unwrap(), ledger);
    tokio::fs::remove_file(path).await.unwrap();
    server.abort();
    second.abort();
}

#[tokio::test]
async fn rate_latency_includes_capacity_queue_delay() {
    let (mut options, server) =
        fixture(Duration::from_millis(40), StatusCode::SERVICE_UNAVAILABLE).await;
    options.requests = 5;
    options.concurrency = 1;
    options.rate = Some(1000.0);
    let path = options.ledger.clone();
    let summary = run(options).await.unwrap();
    assert_eq!(summary.http_successes, 0);
    assert_eq!(summary.transport_errors, 0);
    assert!(summary.p95_us > 150_000);
    let ledger = tokio::fs::read_to_string(&path).await.unwrap();
    let last: Value = serde_json::from_str(ledger.lines().last().unwrap()).unwrap();
    assert!(
        last["latency_us"].as_u64().unwrap()
            > last["service_latency_us"].as_u64().unwrap() + 100_000
    );
    tokio::fs::remove_file(path).await.unwrap();
    server.abort();
}

#[tokio::test]
async fn timeouts_and_connection_failures_are_ledgered_without_errors_leaking() {
    let (mut options, server) = fixture(Duration::from_millis(50), StatusCode::OK).await;
    options.requests = 2;
    options.timeout_ms = 1;
    let path = options.ledger.clone();
    let summary = run(options).await.unwrap();
    assert_eq!(summary.transport_errors, 2);
    let text = tokio::fs::read_to_string(&path).await.unwrap();
    for line in text.lines() {
        let value: Value = serde_json::from_str(line).unwrap();
        assert_eq!(value["error"], "timeout");
        assert!(value["status"].is_null());
    }
    tokio::fs::remove_file(path).await.unwrap();
    server.abort();
}

#[tokio::test]
async fn partial_success_is_distinct_from_http_success() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, Router::new().route("/v1/traces", post(|| async {
            r#"{"partialSuccess":{"rejectedSpans":"3","errorMessage":"do not copy server text"}}"#
        }))).await.unwrap();
    });
    let request = Request::post(format!("http://{address}/v1/traces"))
        .body(Full::new(Bytes::new()))
        .unwrap();
    let client = client(request.uri()).unwrap();
    let result = answer(&client, request, Kind::OtlpJson).await;
    assert!(result.http_success);
    assert_eq!(result.rejected_spans, Some(3));
    assert!(
        !serde_json::to_string(&result)
            .unwrap()
            .contains("do not copy")
    );
    server.abort();
}

#[tokio::test]
async fn invalid_rate_rejected_before_file_creation() {
    let (mut options, server) = fixture(Duration::ZERO, StatusCode::OK).await;
    options.rate = Some(f64::NAN);
    let path = options.ledger.clone();
    assert!(run(options).await.is_err());
    assert!(!path.exists());
    server.abort();
}
