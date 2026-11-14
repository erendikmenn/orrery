//! OPS-003: a connected dependency that never replies cannot hang readiness.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use axum::http::{Method, StatusCode};
use orrery_api::{AppParts, AppState};
use orrery_storage::{ClickHouseConfig, ClickHouseStorage, Storage};
use serde_json::json;
use support::{Fixture, request, send};

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_readiness_deadline_bounds_an_accepted_blackholed_connection() {
    let f = Fixture::new().await;
    let healthy = send(&f.router(), request(Method::GET, "/readyz", None, None)).await;
    assert_eq!(healthy.status, StatusCode::OK);
    // The fixture's router serves ingest, so it probes the blob root too (K2).
    assert_eq!(
        healthy.body,
        json!({"status":"ready", "checks": {
            "trace_store":"ok", "postgres":"ok", "blob_store":"ok", "blob_store_writable":"ok"
        }})
    );

    // This transport accepts TCP and holds connections open without a response.
    // Real Postgres and blob storage remain available; this is no database mock.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let accepted = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&accepted);
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let blackhole = tokio::spawn(async move {
        tokio::pin!(stopped);
        let mut connections = Vec::new();
        loop {
            tokio::select! {
                () = async { let _ = (&mut stopped).await; } => break,
                connection = listener.accept() => {
                    connections.push(connection.unwrap().0);
                    observed.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    });
    let stalled = ClickHouseStorage::new(ClickHouseConfig {
        url,
        query_timeout: Duration::from_secs(30),
        ..ClickHouseConfig::local()
    })
    .unwrap();
    let state = AppState::new(AppParts {
        storage: Arc::new(stalled.clone()),
        meta: f.pg.meta.clone(),
        blob: f.blob.clone(),
        archive: Arc::clone(&f.archive),
        auth: Arc::clone(&f.auth),
        api: None,
        ingest: None,
        url_signer: None,
        public_url: None,
    });
    let app = orrery_api::router(state);
    let start = Instant::now();
    let refused = tokio::time::timeout(
        Duration::from_secs(5),
        send(&app, request(Method::GET, "/readyz", None, None)),
    )
    .await
    .unwrap();
    let elapsed = start.elapsed();
    assert!(accepted.load(Ordering::Relaxed) > 0);
    assert!(elapsed >= Duration::from_millis(1_800));
    assert!(elapsed < Duration::from_millis(3_500));
    assert_eq!(refused.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        refused.body,
        json!({"status":"unavailable", "checks": {
            "trace_store":"unavailable", "postgres":"ok", "blob_store":"ok"
        }})
    );
    let live = send(&app, request(Method::GET, "/healthz", None, None)).await;
    assert_eq!(live.status, StatusCode::OK);
    assert_eq!(live.bytes, b"ok");
    stop.send(()).unwrap();
    blackhole.await.unwrap();
    stalled.shutdown().await;
    f.drop().await;
}
