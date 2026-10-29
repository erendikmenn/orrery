//! Caches kept in step across processes (`orrery_api::caches`): what
//! another process changes in Postgres is forgotten here when its
//! notification arrives, well within the caches' lifetimes.

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

mod support;

use std::time::{Duration, Instant};

use axum::http::{Method, StatusCode};
use orrery_api::ApiConfig;
use orrery_core::ids::RunId;
use orrery_meta::{Notice, Notifications};
use support::{Fixture, ago, request, root_run, send};

/// Starts following the notifications, as the server does, and waits
/// until the listener is subscribed.
async fn follow(fixture: &Fixture) -> Notifications {
    let notifications = Notifications::start(fixture.pg.meta.pool().clone());
    let mut started = notifications.subscribe();
    tokio::spawn(orrery_api::caches::follow_cache_notices(
        fixture.state(ApiConfig::default()),
        notifications.subscribe(),
    ));
    let first = tokio::time::timeout(Duration::from_secs(5), started.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first, Notice::Lost);
    notifications
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_key_revoked_by_another_process_is_refused_at_once() {
    let fixture = Fixture::new().await;
    let notifications = follow(&fixture).await;
    let router = fixture.router();
    let projects = || request(Method::GET, "/api/v1/projects", Some(&fixture.key), None);
    // The key's record is cached here for 10 s.
    assert_eq!(send(&router, projects()).await.status, StatusCode::OK);

    // Another process revokes it (straight in Postgres: this process's
    // authenticator is not told).
    let keys = fixture
        .pg
        .meta
        .api_keys()
        .list(&fixture.scope)
        .await
        .unwrap();
    let record = keys.iter().find(|key| key.name == "test").unwrap();
    fixture
        .pg
        .meta
        .api_keys()
        .revoke(&fixture.scope, record.id)
        .await
        .unwrap();
    let revoked = Instant::now();
    loop {
        let status = send(&router, projects()).await.status;
        if status == StatusCode::UNAUTHORIZED {
            break;
        }
        assert_eq!(status, StatusCode::OK);
        assert!(
            revoked.elapsed() < Duration::from_secs(3),
            "the revoked key still works"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    notifications.shutdown().await;
    fixture.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn runs_never_land_in_a_project_another_process_deleted() {
    let fixture = Fixture::new().await;
    let notifications = follow(&fixture).await;
    let router = fixture.router();
    let projects = fixture.pg.meta.projects();
    let run = || root_run(RunId::new_v7(), ago(1), "moving", "step", "chain");
    // Ingest caches the name's project for 60 s.
    fixture
        .ingest_batch(&router, &serde_json::json!({"post": [run()]}))
        .await;
    let first = projects
        .get_by_name(&fixture.scope, "moving")
        .await
        .unwrap()
        .unwrap();

    // Another process deletes the project.
    assert!(projects.delete(&fixture.scope, first.id).await.unwrap());
    let deleted = Instant::now();
    // The next run naming it creates the project anew instead of landing
    // in the deleted one.
    loop {
        fixture
            .ingest_batch(&router, &serde_json::json!({"post": [run()]}))
            .await;
        let current = projects
            .get_by_name(&fixture.scope, "moving")
            .await
            .unwrap();
        if let Some(current) = current {
            assert_ne!(current.id, first.id);
            break;
        }
        assert!(
            deleted.elapsed() < Duration::from_secs(3),
            "runs still go to the deleted project"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    notifications.shutdown().await;
    fixture.drop().await;
}
