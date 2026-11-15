//! Attempts are consumed only by a job's own failures (ADR 0039, decision K3
//! of the robustness campaign, chaos C-PG-03): a lease that ends because
//! orrery could not answer requeues the job without consuming one, the lease
//! epoch keeps fencing, and an age deadline bounds the requeues.
#![allow(clippy::unwrap_used)]
use std::time::Duration;

use orrery_core::ids::WorkspaceScope;
use orrery_core::job::{JobKind, JobStatus};
use orrery_meta::testing::TestDatabase;
use orrery_queue::{
    Failure, Fence, Holder, Job, JobQueue, LeaseRequest, NewJob, QueueConfig, QueueError, Requeue,
};
use serde_json::json;

struct Setup {
    db: TestDatabase,
    scope: WorkspaceScope,
    kind: JobKind,
    holder: Holder,
}

async fn setup() -> Setup {
    let db = TestDatabase::create().await;
    let org = db.meta.organizations().create("org").await.unwrap();
    let ws = db.meta.workspaces().create(org.id, "ws").await.unwrap();
    #[allow(clippy::disallowed_methods)]
    let scope = ws.scope();
    Setup {
        db,
        scope,
        kind: JobKind::new("credential_check").unwrap(),
        holder: Holder::new("token", "worker").unwrap(),
    }
}

/// Leases the one eligible job, making it eligible first.
async fn lease(q: &JobQueue, s: &Setup, job: Option<&Job>) -> (Job, Fence) {
    if let Some(job) = job {
        q.make_eligible(job.id).await;
    }
    let leased = q
        .lease(&LeaseRequest {
            holder: s.holder.clone(),
            kinds: vec![s.kind.clone()],
            max_jobs: 1,
            lease_for: Duration::from_secs(60),
            wait: Duration::ZERO,
        })
        .await
        .unwrap()
        .remove(0)
        .job;
    let fence = Fence {
        job_id: leased.id,
        holder: s.holder.clone(),
        attempt: leased.attempts,
    };
    (leased, fence)
}

fn unavailable() -> Requeue {
    Requeue {
        error: "orrery answered 503 (unavailable) to writing feedback".to_owned(),
        retry_after: Some(Duration::from_secs(1)),
    }
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn orrery_side_endings_consume_no_attempt_and_the_epoch_still_fences() {
    let s = setup().await;
    let q = JobQueue::new(s.db.meta.pool().clone(), QueueConfig::default());
    let mut new = NewJob::new(s.kind.clone(), "budget");
    new.max_attempts = 2;
    q.enqueue(&s.scope, &[new]).await.unwrap();

    // Five leases end because orrery could not answer: more than the job's
    // two attempts, and the job is still queued with none consumed.
    let mut last = None;
    let mut fences = Vec::new();
    for round in 1..=5_u32 {
        let (leased, fence) = lease(&q, &s, last.as_ref()).await;
        assert_eq!(leased.attempts, round, "the lease epoch grows");
        assert_eq!(leased.charged_attempts(), 1, "only the lease in progress");
        let job = q.requeue(&fence, &unavailable()).await.unwrap();
        assert_eq!(job.status, JobStatus::Queued, "round {round}");
        assert_eq!(job.requeues, round);
        assert_eq!(job.charged_attempts(), 0);
        assert!(job.run_after > job.updated_at, "requeues back off");
        fences.push(fence);
        last = Some(job);
    }
    let (leased, fence) = lease(&q, &s, last.as_ref()).await;
    // A stale fence of an earlier lease never reaches the current one,
    // though the consumed attempts are the same.
    for stale in &fences {
        assert!(matches!(
            q.heartbeat(stale, Duration::from_secs(60)).await,
            Err(QueueError::LeaseLost)
        ));
    }
    assert_eq!(leased.attempts, 6);
    let done = q.complete(&fence, &json!({"ok": true})).await.unwrap();
    assert_eq!(done.status, JobStatus::Succeeded);
    assert_eq!(
        (done.attempts, done.requeues, done.charged_attempts()),
        (6, 5, 1)
    );
    s.db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn the_jobs_own_failures_still_exhaust_its_attempts() {
    let s = setup().await;
    let q = JobQueue::new(s.db.meta.pool().clone(), QueueConfig::default());
    let mut new = NewJob::new(s.kind.clone(), "own");
    new.max_attempts = 2;
    q.enqueue(&s.scope, &[new]).await.unwrap();
    let failure = Failure {
        error: "the provider answered 500".to_owned(),
        retryable: true,
        retry_after: None,
    };
    let (_, fence) = lease(&q, &s, None).await;
    let job = q.requeue(&fence, &unavailable()).await.unwrap();
    let (_, fence) = lease(&q, &s, Some(&job)).await;
    let job = q.fail(&fence, &failure).await.unwrap();
    assert_eq!(
        job.status,
        JobStatus::Queued,
        "one of two attempts consumed"
    );
    let (_, fence) = lease(&q, &s, Some(&job)).await;
    let job = q.fail(&fence, &failure).await.unwrap();
    assert_eq!(job.status, JobStatus::Failed, "both attempts consumed");
    assert_eq!(
        (job.attempts, job.requeues, job.charged_attempts()),
        (3, 1, 2)
    );
    s.db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn the_age_deadline_ends_the_requeues() {
    let s = setup().await;
    let config = QueueConfig {
        max_job_age: Duration::from_secs(1),
        ..QueueConfig::default()
    };
    let q = JobQueue::new(s.db.meta.pool().clone(), config);
    q.enqueue(&s.scope, &[NewJob::new(s.kind.clone(), "old")])
        .await
        .unwrap();
    let (_, fence) = lease(&q, &s, None).await;
    let job = q.requeue(&fence, &unavailable()).await.unwrap();
    assert_eq!(job.status, JobStatus::Queued, "young enough");
    tokio::time::sleep(Duration::from_millis(1_100)).await;
    let (_, fence) = lease(&q, &s, Some(&job)).await;
    let job = q.requeue(&fence, &unavailable()).await.unwrap();
    assert_eq!(job.status, JobStatus::Failed, "past its age deadline");
    assert!(
        job.last_error.as_deref().unwrap().contains("age deadline"),
        "{:?}",
        job.last_error
    );
    s.db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn an_expiry_under_a_postgres_restart_is_requeued_without_consuming_an_attempt() {
    let s = setup().await;
    let q = JobQueue::new(s.db.meta.pool().clone(), QueueConfig::default());
    let mut new = NewJob::new(s.kind.clone(), "restart");
    new.max_attempts = 1;
    q.enqueue(&s.scope, &[new]).await.unwrap();
    let mut new = NewJob::new(s.kind.clone(), "vanished");
    new.max_attempts = 1;
    q.enqueue(&s.scope, &[new]).await.unwrap();
    let (restarted, _) = lease(&q, &s, None).await;
    let (vanished, _) = lease(&q, &s, None).await;
    // The first lease was last renewed before Postgres started (as after a
    // restart); the second after, as when its worker went away.
    sqlx::query(
        "UPDATE jobs SET renewed_at = pg_postmaster_start_time() - interval '1 second' \
         WHERE id = $1",
    )
    .bind(restarted.id.as_uuid())
    .execute(s.db.meta.pool())
    .await
    .unwrap();
    q.expire_lease(restarted.id).await;
    q.expire_lease(vanished.id).await;
    assert_eq!(q.reap().await.unwrap(), 2);
    let restarted = q.get(&s.scope, restarted.id).await.unwrap().unwrap();
    assert_eq!(restarted.status, JobStatus::Queued, "no attempt consumed");
    assert_eq!((restarted.requeues, restarted.charged_attempts()), (1, 0));
    let vanished = q.get(&s.scope, vanished.id).await.unwrap().unwrap();
    assert_eq!(
        vanished.status,
        JobStatus::Failed,
        "its one attempt consumed"
    );
    assert_eq!((vanished.requeues, vanished.charged_attempts()), (0, 1));
    s.db.drop().await;
}
