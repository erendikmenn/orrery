//! Organizations and workspaces against a real Postgres.

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

mod common;

use common::TestDb;
use orrery_core::ids::{OrganizationId, WorkspaceId, WorkspaceScope};
use orrery_meta::{MetaError, WORKSPACE_NAME_CONSTRAINT, WORKSPACE_ORGANIZATION_CONSTRAINT};

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn the_first_organization_and_workspace_are_the_defaults() {
    let db = TestDb::new().await;
    let orgs = db.meta.organizations();
    let workspaces = db.meta.workspaces();
    assert_eq!(orgs.get_default().await.unwrap(), None);

    let first = orgs.create("first").await.unwrap();
    let second = orgs.create("second").await.unwrap();
    assert!(first.is_default);
    assert!(!second.is_default);
    assert_eq!(orgs.get_default().await.unwrap(), Some(first.clone()));
    assert_eq!(orgs.get(second.id).await.unwrap(), Some(second.clone()));
    assert_eq!(orgs.get(OrganizationId::new_v7()).await.unwrap(), None);
    assert_eq!(orgs.list().await.unwrap(), [first.clone(), second.clone()]);

    assert_eq!(workspaces.get_default(first.id).await.unwrap(), None);
    let a = workspaces.create(first.id, "a").await.unwrap();
    let b = workspaces.create(first.id, "b").await.unwrap();
    let c = workspaces.create(second.id, "a").await.unwrap();
    assert!(a.is_default && !b.is_default && c.is_default);
    assert_eq!(a.organization_id, first.id);
    assert_eq!(
        workspaces.get_default(first.id).await.unwrap(),
        Some(a.clone())
    );
    assert_eq!(
        workspaces.list_in_organization(first.id).await.unwrap(),
        [a.clone(), b.clone()]
    );

    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn workspaces_are_found_only_where_they_belong() {
    let db = TestDb::new().await;
    let workspaces = db.meta.workspaces();
    let a = db.workspace().await;
    let b = db.workspace().await;

    assert_eq!(workspaces.get(&a.scope()).await.unwrap(), Some(a.clone()));
    assert_eq!(workspaces.find(b.id).await.unwrap(), Some(b.clone()));
    assert_eq!(
        workspaces
            .get(&WorkspaceScope::new(WorkspaceId::new_v7()))
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        workspaces
            .get_in_organization(a.organization_id, a.id)
            .await
            .unwrap(),
        Some(a.clone())
    );
    // b exists, but not in a's organization.
    assert_eq!(
        workspaces
            .get_in_organization(a.organization_id, b.id)
            .await
            .unwrap(),
        None
    );

    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn workspace_names_are_unique_per_organization() {
    let db = TestDb::new().await;
    let orgs = db.meta.organizations();
    let workspaces = db.meta.workspaces();
    let org = orgs.create("org").await.unwrap();
    let other = orgs.create("other").await.unwrap();
    let first = workspaces.create(org.id, "same").await.unwrap();
    workspaces.create(other.id, "same").await.unwrap();

    let err = workspaces.create(org.id, "same").await.unwrap_err();
    assert!(err.violates(WORKSPACE_NAME_CONSTRAINT), "{err}");
    assert!(matches!(err, MetaError::Conflict { .. }));

    let err = workspaces
        .create(OrganizationId::new_v7(), "x")
        .await
        .unwrap_err();
    assert!(err.violates(WORKSPACE_ORGANIZATION_CONSTRAINT), "{err}");

    let err = workspaces.create(org.id, "").await.unwrap_err();
    assert!(matches!(err, MetaError::Invalid { .. }), "{err}");

    // Renames keep the id and respect the same rule.
    let second = workspaces.create(org.id, "second").await.unwrap();
    let err = workspaces
        .rename(&second.scope(), "same")
        .await
        .unwrap_err();
    assert!(err.violates(WORKSPACE_NAME_CONSTRAINT), "{err}");
    let renamed = workspaces
        .rename(&first.scope(), "renamed")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(renamed.id, first.id);
    assert_eq!(renamed.name, "renamed");
    assert!(renamed.updated_at >= first.updated_at);
    assert_eq!(
        workspaces
            .rename(&WorkspaceScope::new(WorkspaceId::new_v7()), "x")
            .await
            .unwrap(),
        None
    );

    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn the_store_answers_pings() {
    let db = TestDb::new().await;
    db.meta.ping().await.unwrap();
    db.drop().await;
}
