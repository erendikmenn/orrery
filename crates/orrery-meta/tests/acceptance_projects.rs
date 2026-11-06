//! Workspace defaults are database-enforced, atomic and isolated.
#![allow(clippy::unwrap_used)]

mod common;

use common::TestDb;
use orrery_meta::{NewProject, PROJECT_NAME_CONSTRAINT};
use uuid::Uuid;

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_workspace_default_trigger_survives_bypass_and_rolls_back_atomically() {
    let db = TestDb::new().await;
    let owner = db.workspace().await;
    let projects = db.meta.projects();
    let original = projects
        .get_by_name(&owner.scope(), "default")
        .await
        .unwrap()
        .unwrap();
    let org = db.meta.organizations().create("direct-sql").await.unwrap();
    let id = Uuid::now_v7();
    for commit in [false, true] {
        let mut tx = db.pool().begin().await.unwrap();
        sqlx::query("INSERT INTO workspaces (id, organization_id, name) VALUES ($1, $2, 'direct')")
            .bind(id)
            .bind(org.id.as_uuid())
            .execute(&mut *tx)
            .await
            .unwrap();
        let defaults: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT id, kind FROM projects WHERE workspace_id = $1 AND name = 'default'",
        )
        .bind(id)
        .fetch_all(&mut *tx)
        .await
        .unwrap();
        assert_eq!(defaults.len(), 1);
        assert_eq!(defaults.first().unwrap().1, "tracing");
        assert_ne!(defaults.first().unwrap().0, original.id.as_uuid());
        if commit {
            tx.commit().await.unwrap();
        } else {
            tx.rollback().await.unwrap();
        }
        let counts: (i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM workspaces WHERE id = $1), \
             (SELECT count(*) FROM projects WHERE workspace_id = $1)",
        )
        .bind(id)
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(counts, if commit { (1, 1) } else { (0, 0) });
    }
    let refused = projects
        .create(&owner.scope(), NewProject::named("default"))
        .await
        .unwrap_err();
    assert!(refused.violates(PROJECT_NAME_CONSTRAINT));
    assert_eq!(
        projects
            .get_by_name(&owner.scope(), "default")
            .await
            .unwrap(),
        Some(original)
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM projects WHERE workspace_id = $1")
        .bind(owner.id.as_uuid())
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(count, 1);
    db.drop().await;
}
