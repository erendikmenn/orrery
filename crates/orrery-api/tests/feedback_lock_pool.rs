//! A feedback write holds one connection of the feedback lock pool, its
//! stripe lock, and reads the deletion fence on that same connection: it
//! never waits for a second one. Before, the fence read took another
//! connection of the lock pool, so as many concurrent writers as the pool
//! has connections each held one and waited for a second until the pool's
//! acquire timeout, and every one of them failed as unavailable (chaos
//! C-PG-03: the lease storm after a Postgres restart).
#![allow(
    clippy::expect_used,
    clippy::disallowed_methods,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]
mod support;

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::http::{Method, StatusCode};
use orrery_api::{ApiConfig, AppParts, AppState};
use orrery_core::ids::RunId;
use serde_json::{Value, json};
use support::{Fixture, ago, ended, request, root_run, send};

/// Well below the pool's acquire timeout (10 s): a write that waits for a
/// second lock connection runs into it.
const BOUND: Duration = Duration::from_secs(6);

/// A router whose feedback writers have `connections` lock connections.
async fn router_with_lock_connections(
    f: &Fixture,
    connections: u32,
) -> (Router, orrery_meta::MetaStore) {
    let pool = orrery_meta::connect(&f.pg.config).await.unwrap();
    let meta = orrery_meta::MetaStore::with_lock_connections(pool, connections);
    let router = orrery_api::router(AppState::new(AppParts {
        storage: Arc::new(f.ch.storage.clone()),
        meta: meta.clone(),
        blob: f.blob.clone(),
        archive: Arc::clone(&f.archive),
        auth: Arc::clone(&f.auth),
        api: Some(ApiConfig::default()),
        ingest: Some(f.ingest.clone()),
        url_signer: None,
        public_url: None,
    }));
    (router, meta)
}

async fn call(
    f: &Fixture,
    router: &Router,
    method: Method,
    uri: &str,
    body: Option<&Value>,
) -> (StatusCode, Value) {
    let answer = tokio::time::timeout(
        BOUND,
        send(router, request(method, uri, Some(&f.key), body)),
    )
    .await
    .unwrap_or_else(|_| panic!("{uri} waited past {BOUND:?}"));
    (answer.status, answer.body)
}

async fn root(f: &Fixture, router: &Router, name: &str) -> RunId {
    let id = RunId::new_v7();
    f.ingest_batch(
        router,
        &json!({"post":[ended(root_run(id, ago(10), name, "answer", "chain"), 5, &json!({"answer":"yes"}), None)]}),
    )
    .await;
    id
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn every_feedback_write_needs_only_the_lock_connection_it_holds() {
    let f = Fixture::new().await;
    let (router, meta) = router_with_lock_connections(&f, 1).await;
    let run = root(&f, &router, "one-lock-connection").await;

    let (status, created) = call(
        &f,
        &router,
        Method::POST,
        "/api/v1/feedback",
        Some(&json!({"run_id": run, "key": "quality", "score": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let id = created["id"].as_str().unwrap().to_owned();
    let (status, updated) = call(
        &f,
        &router,
        Method::PATCH,
        &format!("/api/v1/feedback/{id}"),
        Some(&json!({"comment": "checked"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    let (status, langsmith) = call(
        &f,
        &router,
        Method::POST,
        "/langsmith/feedback",
        Some(&json!({"run_id": run, "key": "notes", "score": 0.5})),
    )
    .await;
    assert!(status.is_success(), "{status}: {langsmith}");
    let (status, body) = call(
        &f,
        &router,
        Method::DELETE,
        &format!("/api/v1/feedback/{id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    drop(router);
    meta.close().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn concurrent_feedback_writes_beyond_the_lock_pool_all_succeed() {
    let f = Fixture::new().await;
    let (router, meta) = router_with_lock_connections(&f, 2).await;
    let run = root(&f, &router, "lock-storm").await;
    let writes = (0..16).map(|i| {
        let (f, router) = (&f, &router);
        async move {
            call(
                f,
                router,
                Method::POST,
                "/api/v1/feedback",
                Some(&json!({"run_id": run, "key": format!("storm-{i}"), "score": 1})),
            )
            .await
        }
    });
    for (status, body) in futures_util::future::join_all(writes).await {
        assert_eq!(status, StatusCode::CREATED, "{body}");
    }
    drop(router);
    meta.close().await;
}
