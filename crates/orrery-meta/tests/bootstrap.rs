//! Bootstrapping the first tenant against a real Postgres.

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

mod common;

use common::TestDb;
use orrery_core::api_key::ApiKey;
use orrery_core::time::Timestamp;
use orrery_meta::{BOOTSTRAP_KEY_NAME, BootstrappedTenant, DEFAULT_PROJECT_NAME, KeyBootstrap};

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn the_bootstrap_key_creates_the_first_tenant_once() {
    let db = TestDb::new().await;
    let key = ApiKey::generate().unwrap();

    let KeyBootstrap::Created(created) = db.meta.bootstrap_with_key(&key).await.unwrap() else {
        panic!("nothing was created");
    };
    let BootstrappedTenant {
        organization,
        workspace,
        key: record,
    } = *created;
    assert!(organization.is_default);
    assert_eq!(organization.name, "default");
    assert!(workspace.is_default);
    assert_eq!(workspace.name, "default");
    assert_eq!(workspace.organization_id, organization.id);
    assert_eq!(record.name, BOOTSTRAP_KEY_NAME);
    assert_eq!(record.workspace_id, workspace.id);
    let stored = db
        .meta
        .api_keys()
        .lookup(key.prefix())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.check(&key, Timestamp::now()), Ok(()));
    assert!(
        db.meta
            .projects()
            .get_by_name(&workspace.scope(), DEFAULT_PROJECT_NAME)
            .await
            .unwrap()
            .is_some()
    );

    // Once an organization exists, the key is ignored, even a new one.
    assert_eq!(
        db.meta.bootstrap_with_key(&key).await.unwrap(),
        KeyBootstrap::Ignored
    );
    let other = ApiKey::generate().unwrap();
    assert_eq!(
        db.meta.bootstrap_with_key(&other).await.unwrap(),
        KeyBootstrap::Ignored
    );
    assert_eq!(
        db.meta.api_keys().lookup(other.prefix()).await.unwrap(),
        None
    );
    assert_eq!(db.meta.organizations().list().await.unwrap().len(), 1);

    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn concurrent_bootstraps_create_one_tenant() {
    let db = TestDb::new().await;
    let tasks = (0..6).map(|i| {
        let meta = db.meta.clone();
        tokio::spawn(async move {
            if i % 2 == 0 {
                let key = ApiKey::generate().unwrap();
                matches!(
                    meta.bootstrap_with_key(&key).await.unwrap(),
                    KeyBootstrap::Created(_)
                )
            } else {
                meta.ensure_local_tenant().await.unwrap();
                false
            }
        })
    });
    let mut created = 0;
    for task in tasks {
        created += usize::from(task.await.unwrap());
    }
    let organizations = db.meta.organizations().list().await.unwrap();
    assert_eq!(organizations.len(), 1, "{organizations:?}");
    let workspaces = db
        .meta
        .workspaces()
        .list_in_organization(organizations[0].id)
        .await
        .unwrap();
    assert_eq!(workspaces.len(), 1, "{workspaces:?}");
    // Either a key bootstrap came first, or local mode did and every key
    // bootstrap was ignored.
    assert!(created <= 1);

    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn local_mode_uses_the_default_tenant_and_fills_in_what_is_missing() {
    let db = TestDb::new().await;

    let first = db.meta.ensure_local_tenant().await.unwrap();
    assert!(first.organization.is_default && first.workspace.is_default);
    assert_eq!(db.meta.ensure_local_tenant().await.unwrap(), first);
    // Later organizations and workspaces do not change it.
    let org = db.meta.organizations().create("later").await.unwrap();
    db.meta.workspaces().create(org.id, "w").await.unwrap();
    db.meta
        .workspaces()
        .create(first.organization.id, "second")
        .await
        .unwrap();
    assert_eq!(db.meta.ensure_local_tenant().await.unwrap(), first);
    db.drop().await;

    // An organization created by an admin command without a workspace
    // gets its default workspace.
    let db = TestDb::new().await;
    let org = db.meta.organizations().create("acme").await.unwrap();
    let tenant = db.meta.ensure_local_tenant().await.unwrap();
    assert_eq!(tenant.organization, org);
    assert_eq!(tenant.workspace.name, "default");
    assert!(tenant.workspace.is_default);
    db.drop().await;
}
