//! Notifications between processes against a real Postgres: the cache
//! notices of migration 0013's triggers.

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

mod common;

use std::time::Duration;

use common::TestDb;
use orrery_core::time::Timestamp;
use orrery_meta::{NewProject, Notice, Notifications, ProjectUpdate};
use tokio::sync::broadcast;

/// The next notice that is not [`Notice::Lost`] (each listener session
/// starts with one), within a few seconds; `None` when none came.
async fn next(notices: &mut broadcast::Receiver<Notice>) -> Option<Notice> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        match tokio::time::timeout_at(deadline, notices.recv()).await {
            Ok(Ok(Notice::Lost)) => {}
            Ok(Ok(notice)) => return Some(notice),
            Ok(Err(err)) => panic!("{err}"),
            Err(_) => return None,
        }
    }
}

/// Nothing but [`Notice::Lost`] arrives within half a second.
async fn quiet(notices: &mut broadcast::Receiver<Notice>) {
    let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
    loop {
        match tokio::time::timeout_at(deadline, notices.recv()).await {
            Ok(Ok(Notice::Lost)) => {}
            Ok(other) => panic!("unexpected {other:?}"),
            Err(_) => return,
        }
    }
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn renamed_and_deleted_projects_and_revoked_credentials_are_announced() {
    let db = TestDb::new().await;
    let notifications = Notifications::start(db.pool().clone());
    let mut notices = notifications.subscribe();
    let workspace = db.workspace().await;
    let scope = workspace.scope();
    // The listener's first session announces itself with Lost.
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), notices.recv())
            .await
            .unwrap()
            .unwrap(),
        Notice::Lost
    );

    let project = db
        .meta
        .projects()
        .create(&scope, NewProject::named("p1"))
        .await
        .unwrap();
    // Creating, and changing what no cache holds, announce nothing.
    let described = ProjectUpdate {
        description: orrery_core::patch::Patch::Set("about".to_owned()),
        ..ProjectUpdate::default()
    };
    db.meta
        .projects()
        .update(&scope, project.id, described)
        .await
        .unwrap();
    quiet(&mut notices).await;

    let expected = Some(Notice::Project {
        workspace_id: workspace.id,
        project_id: project.id,
    });
    let renamed = ProjectUpdate {
        name: Some("p2".to_owned()),
        ..ProjectUpdate::default()
    };
    db.meta
        .projects()
        .update(&scope, project.id, renamed)
        .await
        .unwrap();
    assert_eq!(next(&mut notices).await, expected);
    assert!(db.meta.projects().delete(&scope, project.id).await.unwrap());
    assert_eq!(next(&mut notices).await, expected);

    let key = db.meta.api_keys().create(&scope, "k", None).await.unwrap();
    db.meta
        .api_keys()
        .touch(key.record.id, Timestamp::now())
        .await
        .unwrap();
    quiet(&mut notices).await;
    db.meta
        .api_keys()
        .revoke(&scope, key.record.id)
        .await
        .unwrap();
    assert_eq!(
        next(&mut notices).await,
        Some(Notice::ApiKey {
            prefix: key.record.prefix.clone()
        })
    );

    let token = db.meta.worker_tokens().create("fleet").await.unwrap();
    db.meta
        .worker_tokens()
        .touch(token.record.id, Timestamp::now())
        .await
        .unwrap();
    quiet(&mut notices).await;
    db.meta
        .worker_tokens()
        .revoke(token.record.id)
        .await
        .unwrap();
    assert_eq!(
        next(&mut notices).await,
        Some(Notice::WorkerToken {
            prefix: token.record.prefix.clone()
        })
    );

    notifications.shutdown().await;
    db.drop().await;
}
