//! LIM-025/047 default and lowered read admission, using real stores.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod support;
use axum::http::{Method, StatusCode};
use orrery_api::ApiConfig;
use orrery_core::ids::RunId;
use serde_json::json;
use std::time::{Duration, Instant};
use support::{Fixture, ago, request, root_run, send};

#[tokio::test]
#[ignore = "needs isolated containers: just security limits"]
async fn lim025_default_and_lowered_read_reservations_return_429_then_recover() {
    let f = Fixture::new().await;
    for (bytes, wait) in [
        (1 << 30, Duration::from_secs(5)),
        (1 << 20, Duration::from_millis(20)),
    ] {
        let state = f.state(ApiConfig {
            read_buffer_bytes: bytes,
            read_buffer_wait: wait,
            ..ApiConfig::default()
        });
        let router = orrery_api::router(state.clone());
        let id = RunId::new_v7();
        let mut run = root_run(id, ago(1), "limit", "payload", "chain");
        run["inputs"] = json!({"text": "a".repeat(65537)});
        f.ingest_batch(&router, &json!({"post": [run]})).await;
        let path = format!("/api/v1/runs/{id}/payloads/inputs");
        let before = send(&router, request(Method::GET, &path, Some(&f.key), None)).await;
        assert_eq!(before.status, StatusCode::OK);
        let mut held = state.read_budget().reservation();
        held.ensure(bytes).await.unwrap();
        assert_eq!(state.read_budget().available(), 0);
        let start = Instant::now();
        let answer = send(&router, request(Method::GET, &path, Some(&f.key), None)).await;
        assert_eq!(answer.status, StatusCode::TOO_MANY_REQUESTS);
        assert!(answer.headers.contains_key("retry-after"));
        assert!(start.elapsed() >= wait);
        assert_eq!(state.read_budget().available(), 0);
        drop(held);
        let after = send(&router, request(Method::GET, &path, Some(&f.key), None)).await;
        assert_eq!(after.status, StatusCode::OK);
        assert_eq!(before.body, after.body);
        assert_eq!(state.read_budget().available(), bytes);
    }
    f.drop().await;
}

#[test]
fn lim047_default_key_cache_and_touch_intervals() {
    let config = orrery_api::AuthConfig::default();
    assert_eq!(config.key_cache_ttl, Duration::from_secs(10));
    assert_eq!(config.touch_interval, Duration::from_secs(60));
}
