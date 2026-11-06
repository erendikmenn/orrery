//! Read deadlines must survive an unanswering transport on both HTTP surfaces.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

mod support;

use axum::http::{Method, StatusCode};
use orrery_api::{ApiConfig, AppParts, AppState};
use orrery_core::ids::RunId;
use orrery_storage::{ClickHouseStorage, Storage as _};
use serde_json::json;
use std::{sync::Arc, time::Duration};
use support::{Fixture, ago, request, root_run, send};

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn unanswering_trace_transport_returns_503_and_retry_after_on_both_surfaces() {
    let f = Fixture::new().await;
    let run = RunId::new_v7();
    f.ingest_batch(
        &f.router(),
        &json!({"post": [root_run(run, ago(10), "deadline", "r", "chain")]}),
    )
    .await;
    let project =
        f.pg.meta
            .projects()
            .get_by_name(&f.scope, "deadline")
            .await
            .unwrap()
            .unwrap();

    // Fault injection at the transport boundary, after writing to real stores:
    // accept and hold TCP connections, like a paused backend. No database
    // response or data is fabricated.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let held = tokio::spawn(async move {
        let mut sockets = Vec::new();
        while let Ok((socket, _)) = listener.accept().await {
            sockets.push(socket);
        }
    });
    let mut config = f.ch.storage.config().clone();
    config.url = format!("http://{addr}");
    config.reads.deadline = Duration::from_millis(100);
    config.query_timeout = Duration::from_secs(30);
    let storage = ClickHouseStorage::new(config).unwrap();
    let router = orrery_api::router(AppState::new(AppParts {
        storage: Arc::new(storage.clone()),
        meta: f.pg.meta.clone(),
        blob: f.blob.clone(),
        archive: Arc::clone(&f.archive),
        auth: Arc::clone(&f.auth),
        api: Some(ApiConfig::default()),
        ingest: Some(f.ingest.clone()),
        url_signer: None,
        public_url: None,
    }));
    let cases = [
        (Method::GET, format!("/api/v1/runs/{run}"), None),
        (Method::GET, format!("/api/v1/traces/{run}"), None),
        (Method::GET, format!("/langsmith/runs/{run}"), None),
        (
            Method::POST,
            "/api/v1/runs/query".into(),
            Some(
                json!({"project_ids": [project.id], "time_range": {"from": ago(20), "to": ago(0)}}),
            ),
        ),
        (
            Method::POST,
            "/langsmith/runs/query".into(),
            Some(json!({"session": [project.id]})),
        ),
    ];
    for (method, path, body) in cases {
        let answer = tokio::time::timeout(
            Duration::from_secs(2),
            send(&router, request(method, &path, Some(&f.key), body.as_ref())),
        )
        .await
        .unwrap();
        assert_eq!(
            answer.status,
            StatusCode::SERVICE_UNAVAILABLE,
            "{path}: {}",
            answer.body
        );
        assert_eq!(answer.headers["retry-after"], "1");
        if path.starts_with("/api/v1") {
            assert_eq!(answer.body["error"]["code"], "unavailable");
        } else {
            assert!(answer.body["detail"].is_string());
        }
    }
    storage.shutdown().await;
    held.abort();
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn feedback_stuck_on_the_trace_store_leaves_postgres_routes_alone() {
    let f = Fixture::new().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let held = tokio::spawn(async move {
        let mut sockets = Vec::new();
        while let Ok((socket, _)) = listener.accept().await {
            sockets.push(socket);
        }
    });
    let mut config = f.ch.storage.config().clone();
    config.url = format!("http://{addr}");
    let storage = ClickHouseStorage::new(config).unwrap();
    let router = orrery_api::router(AppState::new(AppParts {
        storage: Arc::new(storage.clone()),
        meta: f.pg.meta.clone(),
        blob: f.blob.clone(),
        archive: Arc::clone(&f.archive),
        auth: Arc::clone(&f.auth),
        api: Some(ApiConfig::default()),
        ingest: Some(f.ingest.clone()),
        url_signer: None,
        public_url: None,
    }));
    // More writers than the metadata pool has connections, all stuck
    // preparing their rows against a store that does not answer.
    let mut writers = Vec::new();
    for _ in 0..48 {
        let (router, key) = (router.clone(), f.key.clone());
        writers.push(tokio::spawn(async move {
            let body = json!({"run_id": RunId::new_v7(), "key": "stuck", "score": 1});
            send(
                &router,
                request(Method::POST, "/langsmith/feedback", Some(&key), Some(&body)),
            )
            .await
        }));
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    for _ in 0..20 {
        let read = tokio::time::timeout(
            Duration::from_millis(500),
            send(
                &router,
                request(Method::GET, "/api/v1/datasets", Some(&f.key), None),
            ),
        )
        .await
        .expect("a Postgres route waited behind feedback writers");
        assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    }
    for writer in &writers {
        writer.abort();
    }
    storage.shutdown().await;
    held.abort();
    f.drop().await;
}
