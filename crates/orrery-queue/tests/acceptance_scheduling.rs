//! B-2 queue refusal controls against real Postgres row locks.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use std::collections::BTreeSet;
use std::time::Duration;

use orrery_core::ids::WorkspaceScope;
use orrery_core::job::{JobKind, JobStatus, Priority};
use orrery_meta::testing::TestDatabase;
use orrery_queue::{Holder, JobQueue, LeaseRequest, NewJob, QueueConfig};
use serde_json::json;

async fn workspace(db: &TestDatabase) -> WorkspaceScope {
    let org = db.meta.organizations().create("acceptance").await.unwrap();
    #[allow(clippy::disallowed_methods)]
    db.meta
        .workspaces()
        .create(org.id, "acceptance")
        .await
        .unwrap()
        .scope()
}

fn job(key: &str) -> NewJob {
    NewJob::new(JobKind::new("credential_check").unwrap(), key)
}

fn lease(worker: &str) -> LeaseRequest {
    LeaseRequest {
        holder: Holder::new("acceptance-token", worker).unwrap(),
        kinds: vec![JobKind::new("credential_check").unwrap()],
        max_jobs: 1,
        lease_for: Duration::from_secs(60),
        wait: Duration::ZERO,
    }
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_locked_jobs_and_groups_cannot_block_or_duplicate_other_leases() {
    let db = TestDatabase::create().await;
    let q = JobQueue::new(db.meta.pool().clone(), QueueConfig::default());
    let ws = workspace(&db).await;
    let jobs: Vec<_> = (0..17).map(|i| job(&format!("locked-{i}"))).collect();
    let queued = q.enqueue(&ws, &jobs).await.unwrap();
    let mut lock = db.meta.pool().begin().await.unwrap();
    sqlx::query("SELECT id FROM jobs WHERE id = $1 FOR UPDATE")
        .bind(queued[0].id.as_uuid())
        .execute(&mut *lock)
        .await
        .unwrap();
    // A locked group must not serialize otherwise independent job leases.
    sqlx::query("SELECT fairness_key FROM job_groups FOR UPDATE")
        .execute(&mut *lock)
        .await
        .unwrap();
    let mut seen = BTreeSet::new();
    for wave in 0..2 {
        let mut tasks = tokio::task::JoinSet::new();
        for worker in 0..8 {
            let q = q.clone();
            tasks.spawn(async move {
                q.lease(&lease(&format!("worker-{wave}-{worker}")))
                    .await
                    .unwrap()
            });
        }
        while let Some(result) = tokio::time::timeout(Duration::from_secs(5), tasks.join_next())
            .await
            .unwrap()
        {
            let leased = result.unwrap();
            assert_eq!(leased.len(), 1);
            let item = &leased[0];
            assert!(seen.insert(item.job.id), "attempt leased twice");
            assert_ne!(item.job.id, queued[0].id);
            assert_eq!(item.job.attempts, 1);
            let stored: (String, i32, bool, bool) = sqlx::query_as(
                "SELECT locked_by, attempts, lease_key_sha256 IS NOT NULL, locked_until > now() FROM jobs WHERE id=$1")
                .bind(item.job.id.as_uuid()).fetch_one(db.meta.pool()).await.unwrap();
            assert!(stored.0.starts_with("acceptance-token/worker-"));
            assert_eq!((stored.1, stored.2, stored.3), (1, true, true));
        }
    }
    assert_eq!(seen.len(), 16);
    assert!(q.lease(&lease("no-duplicate")).await.unwrap().is_empty());
    let untouched = q.get(&ws, queued[0].id).await.unwrap().unwrap();
    assert_eq!(untouched.status, JobStatus::Queued);
    assert_eq!(untouched.attempts, 0);
    let unchanged: (bool, bool) =
        sqlx::query_as("SELECT locked_by IS NULL, lease_key_sha256 IS NULL FROM jobs WHERE id=$1")
            .bind(queued[0].id.as_uuid())
            .fetch_one(db.meta.pool())
            .await
            .unwrap();
    assert_eq!(unchanged, (true, true));
    let group_unchanged: bool =
        sqlx::query_scalar("SELECT last_leased_at = '-infinity'::timestamptz FROM job_groups")
            .fetch_one(db.meta.pool())
            .await
            .unwrap();
    assert!(group_unchanged);
    lock.rollback().await.unwrap();
    let final_job = q.lease(&lease("after-unlock")).await.unwrap();
    assert_eq!(final_job[0].job.id, queued[0].id);
    let group_updated: bool = sqlx::query_scalar("SELECT isfinite(last_leased_at) FROM job_groups")
        .fetch_one(db.meta.pool())
        .await
        .unwrap();
    assert!(group_updated);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_interactive_backlog_cannot_starve_a_foreign_backfill_or_replace_its_job() {
    let db = TestDatabase::create().await;
    let q = JobQueue::new(db.meta.pool().clone(), QueueConfig::default());
    let a = workspace(&db).await;
    let b = workspace(&db).await;
    let backlog: Vec<_> = (0..32).map(|i| job(&format!("shared-{i}"))).collect();
    let a_ids = q.enqueue(&a, &backlog).await.unwrap();
    let mut backfills: Vec<_> = (0..4).map(|i| job(&format!("shared-{i}"))).collect();
    for new in &mut backfills {
        new.priority = Priority::Backfill;
        new.payload.insert("owner".into(), json!("b"));
    }
    let b_ids = q.enqueue(&b, &backfills).await.unwrap();
    assert!(b_ids.iter().all(|result| result.created));
    for i in 0..4 {
        assert_ne!(a_ids[i].id, b_ids[i].id);
        assert!(q.get(&a, b_ids[i].id).await.unwrap().is_none());
        assert_eq!(
            q.get(&b, b_ids[i].id).await.unwrap().unwrap().payload["owner"],
            "b"
        );
        assert!(
            !q.get(&a, a_ids[i].id)
                .await
                .unwrap()
                .unwrap()
                .payload
                .contains_key("owner")
        );
    }
    let mut owners = Vec::new();
    for i in 0..8 {
        // Keep interactive work arriving while the small tenant drains.
        q.enqueue(&a, &[job(&format!("new-interactive-{i}"))])
            .await
            .unwrap();
        let leased = q.lease(&lease("fairness")).await.unwrap();
        assert_eq!(leased.len(), 1);
        owners.push(leased[0].job.workspace_id);
        if leased[0].job.workspace_id == b.workspace_id() {
            assert_eq!(leased[0].job.priority, Priority::Backfill);
            assert_eq!(leased[0].job.payload["owner"], "b");
        }
    }
    assert_eq!(
        owners.iter().filter(|id| **id == b.workspace_id()).count(),
        4
    );
    assert!(owners.windows(2).all(|pair| pair[0] != pair[1]));
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_shutdown_ends_existing_long_polls_without_leasing_unrequested_jobs() {
    let db = TestDatabase::create().await;
    let q = JobQueue::new(
        db.meta.pool().clone(),
        QueueConfig {
            poll_interval: Duration::from_secs(60),
            ..QueueConfig::default()
        },
    );
    let ws = workspace(&db).await;
    let unrelated = NewJob::new(JobKind::new("code_evaluator").unwrap(), "not-requested");
    let queued = q.enqueue(&ws, &[unrelated]).await.unwrap();
    let mut tasks = tokio::task::JoinSet::new();
    for i in 0..8 {
        let q = q.clone();
        tasks.spawn(async move {
            let mut request = lease(&format!("waiting-{i}"));
            request.wait = Duration::from_secs(20);
            q.lease(&request).await.unwrap()
        });
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(tasks.try_join_next().is_none());
    q.close();
    while let Some(result) = tokio::time::timeout(Duration::from_secs(2), tasks.join_next())
        .await
        .unwrap()
    {
        assert!(result.unwrap().is_empty());
    }
    let untouched = q.get(&ws, queued[0].id).await.unwrap().unwrap();
    assert_eq!(untouched.status, JobStatus::Queued);
    assert_eq!(untouched.attempts, 0);
    assert_eq!(untouched.locked_until, None);
    db.drop().await;
}
