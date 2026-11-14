//! The job queue against the real Postgres from
//! `deploy/docker-compose.yml` (`just test-integration`): enqueue, lease
//! order and fairness, fencing, failures and backoff, the reaper, user
//! actions, rate limits and their corrections, job keys, and wake-ups.

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::too_many_lines
)]

use std::collections::HashSet;
use std::time::{Duration, Instant};

use orrery_core::ids::{CredentialId, JobId, WorkspaceScope};
use orrery_core::job::{JobGrants, JobKey, JobKind, JobStatus, LlmGrant, Priority, RateLimit};
use orrery_meta::testing::TestDatabase;
use orrery_meta::{MetaStore, Notifications};
use orrery_queue::{
    CallUsage, Failure, Fence, Holder, JobFilter, JobQueue, LeaseRequest, NewJob, QueueConfig,
    QueueError,
};
use serde_json::json;

/// A workspace of a fresh organization.
async fn workspace(meta: &MetaStore) -> WorkspaceScope {
    let name = format!("ws-{}", uuid::Uuid::now_v7().simple());
    let org = meta.organizations().create(&name).await.unwrap();
    let workspace = meta.workspaces().create(org.id, &name).await.unwrap();
    #[allow(clippy::disallowed_methods)]
    workspace.scope()
}

fn kind() -> JobKind {
    JobKind::new("credential_check").unwrap()
}

fn job(key: &str) -> NewJob {
    NewJob::new(kind(), key)
}

fn lease(worker: &str, max_jobs: u32) -> LeaseRequest {
    LeaseRequest {
        holder: Holder::new("token", worker).unwrap(),
        kinds: vec![kind()],
        max_jobs,
        lease_for: Duration::from_secs(60),
        wait: Duration::ZERO,
    }
}

fn fence(worker: &str, job: &orrery_queue::Job) -> Fence {
    Fence {
        job_id: job.id,
        holder: Holder::new("token", worker).unwrap(),
        attempt: job.attempts,
    }
}

fn queue(db: &TestDatabase) -> JobQueue {
    JobQueue::new(db.meta.pool().clone(), QueueConfig::default())
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn enqueue_is_idempotent_per_workspace() {
    let db = TestDatabase::create().await;
    let q = queue(&db);
    let (a, b) = (workspace(&db.meta).await, workspace(&db.meta).await);
    let first = q.enqueue(&a, &[job("k1"), job("k2")]).await.unwrap();
    assert!(first.iter().all(|e| e.created));
    let again = q.enqueue(&a, &[job("k2"), job("k3")]).await.unwrap();
    assert_eq!(again[0].id, first[1].id);
    assert!(!again[0].created);
    assert!(again[1].created);
    // Another workspace's key is its own.
    let other = q.enqueue(&b, &[job("k1")]).await.unwrap();
    assert!(other[0].created);
    assert_ne!(other[0].id, first[0].id);
    // Jobs of another workspace are not found.
    assert!(q.get(&b, first[0].id).await.unwrap().is_none());
    let stored = q.get(&a, first[0].id).await.unwrap().unwrap();
    assert_eq!(stored.status, JobStatus::Queued);
    assert_eq!(stored.priority, Priority::Interactive);
    assert_eq!(stored.attempts, 0);
    // Invalid jobs are refused before Postgres sees them.
    let mut bad = job("");
    assert!(matches!(
        q.enqueue(&a, &[bad.clone()]).await,
        Err(QueueError::Invalid(_))
    ));
    bad.idempotency_key = "x".to_owned();
    bad.max_attempts = 0;
    assert!(q.enqueue(&a, &[bad]).await.is_err());
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn leases_follow_priority_then_age_with_fresh_keys() {
    let db = TestDatabase::create().await;
    let q = queue(&db);
    let ws = workspace(&db.meta).await;
    let mut jobs = Vec::new();
    for (key, priority) in [
        ("backfill", Priority::Backfill),
        ("experiment", Priority::Experiment),
        ("online-1", Priority::Interactive),
        ("online-2", Priority::Interactive),
    ] {
        let mut new = job(key);
        new.priority = priority;
        new.payload.insert("n".to_owned(), json!(key));
        jobs.push(new);
    }
    q.enqueue(&ws, &jobs).await.unwrap();
    let mut order = Vec::new();
    for _ in 0..4 {
        let leased = q.lease(&lease("w", 1)).await.unwrap();
        assert_eq!(leased.len(), 1);
        let leased = &leased[0];
        assert_eq!(leased.job.status, JobStatus::Leased);
        assert_eq!(leased.job.attempts, 1);
        assert!(leased.job.locked_until.is_some());
        // The key works while the lease is current, and names it.
        let access = q
            .job_access(&leased.key, Some("token"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(access.job_id, leased.job.id);
        assert_eq!(access.workspace_id, ws.workspace_id());
        order.push(leased.job.idempotency_key.clone());
    }
    assert_eq!(order, ["online-1", "online-2", "experiment", "backfill"]);
    assert!(q.lease(&lease("w", 1)).await.unwrap().is_empty());
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn leases_rotate_between_workspaces() {
    let db = TestDatabase::create().await;
    let q = queue(&db);
    let (a, b) = (workspace(&db.meta).await, workspace(&db.meta).await);
    // A large backlog in one workspace, a few online jobs in the other.
    let backlog: Vec<NewJob> = (0..50).map(|i| job(&format!("a-{i}"))).collect();
    q.enqueue(&a, &backlog).await.unwrap();
    q.enqueue(&b, &[job("b-0"), job("b-1"), job("b-2")])
        .await
        .unwrap();
    let mut owners = Vec::new();
    for _ in 0..6 {
        let leased = q.lease(&lease("w", 1)).await.unwrap();
        owners.push(leased[0].job.workspace_id);
    }
    // b's jobs are served every other lease, not after a's backlog.
    let from_b = owners.iter().filter(|ws| **ws == b.workspace_id()).count();
    assert_eq!(from_b, 3, "{owners:?}");
    for pair in owners.windows(2) {
        assert_ne!(pair[0], pair[1], "{owners:?}");
    }
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn heartbeats_and_completions_are_fenced_by_holder_and_attempt() {
    let db = TestDatabase::create().await;
    let q = queue(&db);
    let ws = workspace(&db.meta).await;
    q.enqueue(&ws, &[job("fenced")]).await.unwrap();
    let leased = q.lease(&lease("w1", 1)).await.unwrap().remove(0);
    let mine = fence("w1", &leased.job);
    let until = q.heartbeat(&mine, Duration::from_secs(300)).await.unwrap();
    assert!(until > leased.job.locked_until.unwrap());
    // Another worker, another token or another attempt is not the lease.
    let mut other = mine.clone();
    other.holder = Holder::new("token", "w2").unwrap();
    assert!(matches!(
        q.heartbeat(&other, Duration::from_secs(60)).await,
        Err(QueueError::LeaseLost)
    ));
    other.holder = Holder::new("other-token", "w1").unwrap();
    assert!(matches!(
        q.complete(&other, &json!({})).await,
        Err(QueueError::LeaseLost)
    ));
    let mut stale = mine.clone();
    stale.attempt = 2;
    assert!(matches!(
        q.heartbeat(&stale, Duration::from_secs(60)).await,
        Err(QueueError::LeaseLost)
    ));
    let mut unknown = mine.clone();
    unknown.job_id = JobId::new_v7();
    assert!(matches!(
        q.heartbeat(&unknown, Duration::from_secs(60)).await,
        Err(QueueError::NotFound)
    ));
    // The expired lease is requeued; the late attempt changes nothing.
    q.expire_lease(leased.job.id).await;
    assert!(
        q.job_access(&leased.key, Some("token"))
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(q.reap().await.unwrap(), 1);
    q.make_eligible(leased.job.id).await;
    let again = q.lease(&lease("w1", 1)).await.unwrap().remove(0);
    assert_eq!(again.job.attempts, 2);
    assert!(matches!(
        q.complete(&mine, &json!({"late": true})).await,
        Err(QueueError::LeaseLost)
    ));
    assert!(
        q.job_access(&leased.key, Some("token"))
            .await
            .unwrap()
            .is_none()
    );
    let done = q
        .complete(&fence("w1", &again.job), &json!({"ok": true}))
        .await
        .unwrap();
    assert_eq!(done.status, JobStatus::Succeeded);
    assert_eq!(done.result, Some(json!({"ok": true})));
    assert!(done.finished_at.is_some());
    // A key of an ended lease no longer works.
    assert!(
        q.job_access(&again.key, Some("token"))
            .await
            .unwrap()
            .is_none()
    );
    // Neither does a forged one for the job.
    let forged = JobKey::generate(again.job.id, 2).unwrap();
    assert!(
        q.job_access(&forged, Some("token"))
            .await
            .unwrap()
            .is_none()
    );
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_job_key_needs_the_secret_and_the_attempt_of_a_live_lease() {
    let db = TestDatabase::create().await;
    let q = queue(&db);
    let ws = workspace(&db.meta).await;
    q.enqueue(&ws, &[job("k")]).await.unwrap();
    let leased = q.lease(&lease("w", 1)).await.unwrap().pop().unwrap();

    // Another secret for the lease that is current right now.
    let wrong_secret = JobKey::generate(leased.job.id, leased.job.attempts).unwrap();
    let wrong_secret = q.job_access(&wrong_secret, Some("token")).await.unwrap();
    // The right secret with an attempt no job can reach: the column holds an
    // i32, and a number past it must not stand for some attempt that exists.
    let text = leased.key.to_key_string();
    let huge = format!("_{}_", u32::MAX);
    let huge = JobKey::parse_str(&text.expose().replacen("_1_", &huge, 1)).unwrap();
    let wrong_attempt = q.job_access(&huge, Some("token")).await.unwrap();
    // The key itself still works, so the refusals above were not the lease's.
    let current = q.job_access(&leased.key, Some("token")).await.unwrap();
    db.drop().await;
    assert!(wrong_secret.is_none());
    assert!(wrong_attempt.is_none());
    assert!(current.is_some());
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn failures_back_off_honor_retry_after_and_run_out() {
    let db = TestDatabase::create().await;
    let q = queue(&db);
    let ws = workspace(&db.meta).await;
    let mut limited = job("retry");
    limited.max_attempts = 2;
    let id = q.enqueue(&ws, &[limited, job("final")]).await.unwrap()[0].id;

    let first = q.lease(&lease("w", 1)).await.unwrap().remove(0);
    assert_eq!(first.job.id, id);
    let failure = Failure {
        error: "provider 429".to_owned(),
        retryable: true,
        retry_after: Some(Duration::from_secs(30)),
    };
    let queued = q.fail(&fence("w", &first.job), &failure).await.unwrap();
    assert_eq!(queued.status, JobStatus::Queued);
    assert_eq!(queued.last_error.as_deref(), Some("provider 429"));
    let wait = q.seconds_until_eligible(id).await;
    assert!((29.0..=31.0).contains(&wait), "{wait}");

    // The second (last) attempt fails retryably: no attempts left.
    q.make_eligible(id).await;
    let second = q.lease(&lease("w", 2)).await.unwrap();
    let second = second.into_iter().find(|l| l.job.id == id).unwrap();
    let failed = q.fail(&fence("w", &second.job), &failure).await.unwrap();
    assert_eq!(failed.status, JobStatus::Failed);
    assert!(failed.finished_at.is_some());

    // A non-retryable failure ends a job with attempts left.
    let other = q
        .list(&ws, &JobFilter::default(), 10, None)
        .await
        .unwrap()
        .items
        .into_iter()
        .find(|j| j.idempotency_key == "final")
        .unwrap();
    assert_eq!(other.status, JobStatus::Leased);
    let hard = Failure {
        error: "invalid request".to_owned(),
        retryable: false,
        retry_after: None,
    };
    let ended = q.fail(&fence("w", &other), &hard).await.unwrap();
    assert_eq!(ended.status, JobStatus::Failed);
    assert_eq!(ended.attempts, 1);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn users_cancel_and_retry_jobs_of_their_workspace() {
    let db = TestDatabase::create().await;
    let q = queue(&db);
    let (ws, other) = (workspace(&db.meta).await, workspace(&db.meta).await);
    let ids: Vec<JobId> = q
        .enqueue(&ws, &[job("a"), job("b")])
        .await
        .unwrap()
        .iter()
        .map(|e| e.id)
        .collect();
    let leased = q.lease(&lease("w", 1)).await.unwrap().remove(0);
    // Another workspace cannot see or touch them.
    assert!(matches!(
        q.cancel(&other, leased.job.id).await,
        Err(QueueError::NotFound)
    ));
    assert!(matches!(
        q.retry(&other, leased.job.id).await,
        Err(QueueError::NotFound)
    ));
    // Cancelling a leased job ends its lease and its key.
    let cancelled = q.cancel(&ws, leased.job.id).await.unwrap();
    assert_eq!(cancelled.status, JobStatus::Cancelled);
    assert!(matches!(
        q.heartbeat(&fence("w", &leased.job), Duration::from_secs(60))
            .await,
        Err(QueueError::LeaseLost)
    ));
    assert!(
        q.job_access(&leased.key, Some("token"))
            .await
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        q.cancel(&ws, leased.job.id).await,
        Err(QueueError::Conflict(_))
    ));
    // Only failed or cancelled jobs can be retried, with more attempts.
    let queued = ids.iter().find(|id| **id != leased.job.id).unwrap();
    assert!(matches!(
        q.retry(&ws, *queued).await,
        Err(QueueError::Conflict(_))
    ));
    let retried = q.retry(&ws, leased.job.id).await.unwrap();
    assert_eq!(retried.status, JobStatus::Queued);
    assert_eq!(retried.max_attempts, retried.attempts + 3);
    assert_eq!(retried.finished_at, None);
    let again = q.lease(&lease("w", 2)).await.unwrap();
    assert_eq!(again.len(), 2);
    assert!(
        again
            .iter()
            .any(|l| l.job.id == leased.job.id && l.job.attempts == 2)
    );
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn the_reaper_requeues_expired_leases_and_fails_exhausted_ones() {
    let db = TestDatabase::create().await;
    let q = queue(&db);
    let ws = workspace(&db.meta).await;
    let mut once = job("once");
    once.max_attempts = 1;
    q.enqueue(&ws, &[once, job("twice")]).await.unwrap();
    let leased = q.lease(&lease("w", 2)).await.unwrap();
    assert_eq!(q.reap().await.unwrap(), 0);
    for job in &leased {
        q.expire_lease(job.job.id).await;
    }
    assert_eq!(q.reap().await.unwrap(), 2);
    for job in &leased {
        let stored = q.get(&ws, job.job.id).await.unwrap().unwrap();
        let expected = if job.job.idempotency_key == "once" {
            JobStatus::Failed
        } else {
            JobStatus::Queued
        };
        assert_eq!(stored.status, expected, "{}", job.job.idempotency_key);
        assert_eq!(
            stored.last_error.as_deref(),
            Some("the lease expired before the job finished")
        );
        assert_eq!(stored.locked_until, None);
    }
    assert_eq!(q.reap().await.unwrap(), 0);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn request_limits_defer_jobs_until_the_bucket_refills() {
    let db = TestDatabase::create().await;
    let q = queue(&db);
    let ws = workspace(&db.meta).await;
    let credential = CredentialId::new_v7();
    let limited = |key: &str| {
        let mut new = job(key);
        new.rate_limits = vec![RateLimit::requests(credential, 2)];
        new
    };
    let ids: Vec<JobId> = q
        .enqueue(&ws, &[limited("1"), limited("2"), limited("3")])
        .await
        .unwrap()
        .iter()
        .map(|e| e.id)
        .collect();
    let key = format!("cred:{credential}:requests");
    assert!((q.bucket_level(&key).await.unwrap() - 2.0).abs() < 0.01);
    // Two calls a minute: two leases now, the third deferred about 30 s
    // (one request refills every 30 s).
    let leased = q.lease(&lease("w", 3)).await.unwrap();
    assert_eq!(leased.len(), 2);
    let deferred = ids[2];
    assert!(leased.iter().all(|l| l.job.id != deferred));
    let wait = q.seconds_until_eligible(deferred).await;
    assert!((28.0..=31.0).contains(&wait), "{wait}");
    assert!(q.lease(&lease("w", 3)).await.unwrap().is_empty());
    // A lease that ends without a call gives its request back.
    assert!(q.holds_reservation(leased[0].job.id).await);
    q.complete(&fence("w", &leased[0].job), &json!({}))
        .await
        .unwrap();
    assert!((q.bucket_level(&key).await.unwrap() - 1.0).abs() < 0.05);
    q.make_eligible(deferred).await;
    let third = q.lease(&lease("w", 3)).await.unwrap();
    assert_eq!(third.len(), 1);
    assert_eq!(third[0].job.id, deferred);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_throttled_workspace_never_holds_up_another() {
    let db = TestDatabase::create().await;
    let q = queue(&db);
    let (a, b) = (workspace(&db.meta).await, workspace(&db.meta).await);
    let credential = CredentialId::new_v7();
    let limited: Vec<NewJob> = (0..20)
        .map(|i| {
            let mut new = job(&format!("a{i}"));
            new.rate_limits = vec![RateLimit::requests(credential, 1)];
            new
        })
        .collect();
    let a_ids: HashSet<JobId> = q
        .enqueue(&a, &limited)
        .await
        .unwrap()
        .iter()
        .map(|e| e.id)
        .collect();
    // A is least recently served: every lease looks at it first.
    let b_jobs: Vec<NewJob> = (0..5).map(|i| job(&format!("b{i}"))).collect();
    q.enqueue(&b, &b_jobs).await.unwrap();

    // One request a minute for A: its first job, then B's five, one
    // lease at a time; A's throttled jobs are deferred together, not one
    // per lease.
    let mut leased = Vec::new();
    for _ in 0..6 {
        let got = q.lease(&lease("w", 1)).await.unwrap();
        assert_eq!(got.len(), 1, "a lease came back empty");
        leased.push(got[0].job.id);
    }
    assert_eq!(leased.iter().filter(|id| a_ids.contains(id)).count(), 1);
    assert!(q.lease(&lease("w", 1)).await.unwrap().is_empty());
    for id in a_ids.iter().filter(|id| !leased.contains(id)) {
        let wait = q.seconds_until_eligible(*id).await;
        assert!((55.0..=61.0).contains(&wait), "{wait}");
    }
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn calls_use_the_lease_reservation_and_correct_tokens() {
    let db = TestDatabase::create().await;
    let q = queue(&db);
    let ws = workspace(&db.meta).await;
    let credential = CredentialId::new_v7();
    let mut new = job("call");
    // Six calls a minute (0.1 a second) and 1,000 tokens a minute (about
    // 17 a second): levels are checked with room for the refill of a slow
    // test run, far below the differences that matter.
    new.rate_limits = vec![
        RateLimit::requests(credential, 6),
        RateLimit::tokens(credential, "m", 1_000),
    ];
    new.estimated_units = 400;
    new.grants = JobGrants {
        llm: Some(LlmGrant {
            credential_id: credential,
            model: "m".to_owned(),
        }),
        ..JobGrants::default()
    };
    q.enqueue(&ws, &[new]).await.unwrap();
    let tokens = format!("cred:{credential}:model:m:tokens");
    let requests = format!("cred:{credential}:requests");
    let leased = q.lease(&lease("w", 1)).await.unwrap().remove(0);
    // The lease reserved one request and the estimate.
    let level = |key: String| {
        let q = q.clone();
        async move { q.bucket_level(&key).await.unwrap() }
    };
    // Between the expected level and the refill of a few seconds more.
    let near = |level: f64, expected: f64, slack: f64| {
        assert!(
            (expected - 0.01..=expected + slack).contains(&level),
            "{level} is not about {expected}"
        );
    };
    near(level(tokens.clone()).await, 600.0, 60.0);
    near(level(requests.clone()).await, 5.0, 0.4);
    let access = q
        .job_access(&leased.key, Some("token"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(access.grants.llm.as_ref().unwrap().model, "m");

    // The first call uses the reservation: nothing more is taken, and it
    // stays the lease's until the call settles.
    let first = q.begin_call(&access).await.unwrap();
    assert_eq!(first.tokens, 400);
    assert!(q.holds_reservation(leased.job.id).await);
    near(level(tokens.clone()).await, 600.0, 60.0);
    // It used 30 tokens: 370 come back.
    q.finish_call(
        &first,
        CallUsage::Reported {
            prompt_tokens: 10,
            completion_tokens: 20,
        },
    )
    .await
    .unwrap();
    assert!(!q.holds_reservation(leased.job.id).await);
    near(level(tokens.clone()).await, 970.0, 30.0);
    // A second call reserves anew; one that never reached the provider
    // gives everything back (the token bucket is full again after it).
    q.set_bucket(&tokens, 970.0).await;
    q.set_bucket(&requests, 5.0).await;
    let second = q.begin_call(&access).await.unwrap();
    near(level(tokens.clone()).await, 570.0, 60.0);
    near(level(requests.clone()).await, 4.0, 0.4);
    q.finish_call(&second, CallUsage::None).await.unwrap();
    near(level(tokens.clone()).await, 970.0, 30.0);
    near(level(requests.clone()).await, 5.0, 0.4);
    // Without room, a call is refused with the time until there is.
    q.set_bucket(&tokens, 100.0).await;
    match q.begin_call(&access).await {
        Err(QueueError::RateLimited { retry_after }) => {
            // 300 tokens at 1,000 a minute: about 18 s.
            assert!(
                (14.0..=18.5).contains(&retry_after.as_secs_f64()),
                "{retry_after:?}"
            );
        }
        other => panic!("{other:?}"),
    }
    // A provider that overspends puts the bucket into debt.
    q.set_bucket(&tokens, 1_000.0).await;
    let third = q.begin_call(&access).await.unwrap();
    q.finish_call(
        &third,
        CallUsage::Reported {
            prompt_tokens: 1_000,
            completion_tokens: 500,
        },
    )
    .await
    .unwrap();
    near(level(tokens.clone()).await, -500.0, 60.0);
    let job = q.get(&ws, leased.job.id).await.unwrap().unwrap();
    assert_eq!(job.usage.prompt_tokens, 1_010);
    assert_eq!(job.usage.completion_tokens, 520);
    assert_eq!(job.usage.llm_calls, 2);
    // A call of an ended lease is refused.
    q.complete(&fence("w", &leased.job), &json!({}))
        .await
        .unwrap();
    assert!(matches!(
        q.begin_call(&access).await,
        Err(QueueError::LeaseLost)
    ));
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn concurrent_workers_lease_every_job_exactly_once() {
    const WORKERS: usize = 8;
    let db = TestDatabase::create().await;
    let q = queue(&db);
    let (a, b) = (workspace(&db.meta).await, workspace(&db.meta).await);
    let jobs: Vec<NewJob> = (0..300).map(|i| job(&format!("j-{i}"))).collect();
    q.enqueue(&a, &jobs).await.unwrap();
    q.enqueue(&b, &jobs[..100]).await.unwrap();
    let mut tasks = Vec::new();
    for worker in 0..WORKERS {
        let q = q.clone();
        tasks.push(tokio::spawn(async move {
            let name = format!("w{worker}");
            let mut mine = Vec::new();
            loop {
                let leased = q.lease(&lease(&name, 4)).await.unwrap();
                if leased.is_empty() {
                    return mine;
                }
                for job in leased {
                    q.complete(&fence(&name, &job.job), &json!({}))
                        .await
                        .unwrap();
                    mine.push(job.job.id);
                }
            }
        }));
    }
    let mut all = Vec::new();
    for task in tasks {
        all.extend(task.await.unwrap());
    }
    assert_eq!(all.len(), 400);
    assert_eq!(all.iter().collect::<HashSet<_>>().len(), 400);
    let left = q
        .list(
            &a,
            &JobFilter {
                statuses: vec![JobStatus::Queued, JobStatus::Leased],
                ..JobFilter::default()
            },
            10,
            None,
        )
        .await
        .unwrap();
    assert!(left.items.is_empty());
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn lists_filter_and_page_newest_first() {
    let db = TestDatabase::create().await;
    let q = queue(&db);
    let (ws, other) = (workspace(&db.meta).await, workspace(&db.meta).await);
    let jobs: Vec<NewJob> = (0..5).map(|i| job(&format!("j-{i}"))).collect();
    q.enqueue(&ws, &jobs).await.unwrap();
    q.enqueue(&other, &jobs).await.unwrap();
    let leased = q.lease(&lease("w", 1)).await.unwrap().remove(0);
    let mut seen = Vec::new();
    let mut cursor = None;
    loop {
        let page = q
            .list(&ws, &JobFilter::default(), 2, cursor.as_deref())
            .await
            .unwrap();
        seen.extend(page.items.iter().map(|j| j.idempotency_key.clone()));
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    assert_eq!(seen, ["j-4", "j-3", "j-2", "j-1", "j-0"]);
    let leased_only = q
        .list(
            &ws,
            &JobFilter {
                statuses: vec![JobStatus::Leased],
                ..JobFilter::default()
            },
            50,
            None,
        )
        .await
        .unwrap();
    assert_eq!(leased_only.items.len(), 1);
    assert_eq!(leased_only.items[0].id, leased.job.id);
    let other_kind = q
        .list(
            &ws,
            &JobFilter {
                kinds: vec![JobKind::new("evaluate_run").unwrap()],
                ..JobFilter::default()
            },
            50,
            None,
        )
        .await
        .unwrap();
    assert!(other_kind.items.is_empty());
    assert!(matches!(
        q.list(&ws, &JobFilter::default(), 2, Some("bogus")).await,
        Err(QueueError::Store(_))
    ));
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn waiting_leases_wake_on_notifications_and_deferred_jobs() {
    let db = TestDatabase::create().await;
    // A poll interval longer than the test: only a notification, or the
    // earliest deferred job, can end a wait early.
    let config = QueueConfig {
        poll_interval: Duration::from_secs(60),
        ..QueueConfig::default()
    };
    let q = JobQueue::new(db.meta.pool().clone(), config);
    let notifications = Notifications::start(db.meta.pool().clone());
    tokio::spawn(q.clone().follow(notifications.subscribe()));
    let ws = workspace(&db.meta).await;
    // Give the listener a moment to subscribe.
    tokio::time::sleep(Duration::from_millis(300)).await;

    let mut waiting = lease("w", 1);
    waiting.wait = Duration::from_secs(15);
    let pending = {
        let q = q.clone();
        let waiting = waiting.clone();
        tokio::spawn(async move {
            let started = Instant::now();
            let leased = q.lease(&waiting).await.unwrap();
            (leased, started.elapsed())
        })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    // Another process enqueues (its own pool and connection).
    let other_pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(
            db.config
                .url
                .expose()
                .parse::<sqlx::postgres::PgConnectOptions>()
                .unwrap(),
        )
        .await
        .unwrap();
    let producer = JobQueue::new(other_pool.clone(), QueueConfig::default());
    producer.enqueue(&ws, &[job("wake")]).await.unwrap();
    let (leased, waited) = pending.await.unwrap();
    assert_eq!(leased.len(), 1);
    assert!(waited < Duration::from_secs(5), "{waited:?}");

    // A job eligible in a second ends the wait then.
    let mut later = job("later");
    later.run_after =
        Some(orrery_core::time::Timestamp::now().saturating_add(Duration::from_millis(1_500)));
    producer.enqueue(&ws, &[later]).await.unwrap();
    let started = Instant::now();
    let leased = q.lease(&waiting).await.unwrap();
    assert_eq!(leased.len(), 1);
    let waited = started.elapsed();
    assert!(
        (Duration::from_millis(500)..Duration::from_secs(5)).contains(&waited),
        "{waited:?}"
    );

    // A closed queue answers at once.
    q.close();
    let started = Instant::now();
    assert!(q.lease(&waiting).await.unwrap().is_empty());
    assert!(started.elapsed() < Duration::from_secs(1));

    other_pool.close().await;
    notifications.shutdown().await;
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_job_keeps_its_first_lease_and_a_rule_sees_its_jobs() {
    let db = TestDatabase::create().await;
    let q = queue(&db);
    let ws = workspace(&db.meta).await;

    // The first lease's time is kept by later leases.
    let [enqueued] = q.enqueue(&ws, &[job("first")]).await.unwrap()[..] else {
        panic!("one job")
    };
    let queued = q.get(&ws, enqueued.id).await.unwrap().unwrap();
    assert_eq!(queued.first_leased_at, None);
    let leased = q.lease(&lease("w", 1)).await.unwrap();
    let first = leased[0].job.first_leased_at.expect("set by the lease");
    q.expire_lease(enqueued.id).await;
    assert_eq!(q.reap().await.unwrap(), 1);
    q.make_eligible(enqueued.id).await;
    let again = q.lease(&lease("w", 1)).await.unwrap();
    assert_eq!(again[0].job.attempts, 2);
    assert_eq!(again[0].job.first_leased_at, Some(first));

    // A rule's jobs: counted by status, its backfill's depth, cancelled.
    let config: orrery_core::evaluator::EvaluatorConfig =
        serde_json::from_value(json!({"kind": "code", "config": {
            "source": "def evaluate(run, example):\n    return {}\n"}}))
        .unwrap();
    let evaluator = db
        .meta
        .evaluators()
        .create(
            &ws,
            &orrery_meta::EvaluatorWrite {
                name: "e".to_owned(),
                description: None,
                config,
                provider_credential_id: None,
                feedback_keys: vec!["k".to_owned()],
            },
        )
        .await
        .unwrap();
    let project = db
        .meta
        .projects()
        .create(&ws, orrery_meta::NewProject::named("p"))
        .await
        .unwrap();
    let rule = db
        .meta
        .evaluator_rules()
        .create(
            &ws,
            &orrery_meta::RuleWrite {
                name: "r".to_owned(),
                evaluator_id: evaluator.id,
                enabled: true,
                target: orrery_core::rule::RuleTarget::Project(project.id),
                filter: None,
                sampling_rate: 1.0,
                grace_seconds: 10,
            },
        )
        .await
        .unwrap();
    let ruled = |key: &str, priority: Priority| {
        let mut job = job(key);
        job.rule_id = Some(rule.id);
        job.priority = priority;
        job
    };
    q.enqueue(
        &ws,
        &[
            ruled("online", Priority::Interactive),
            ruled("old-1", Priority::Backfill),
            ruled("old-2", Priority::Backfill),
        ],
    )
    .await
    .unwrap();
    let failing = q.lease(&lease("w", 1)).await.unwrap();
    assert_eq!(failing[0].job.idempotency_key, "online");
    q.fail(
        &fence("w", &failing[0].job),
        &Failure {
            error: "evaluator error: the judge's answer is not valid JSON".to_owned(),
            retryable: false,
            retry_after: None,
        },
    )
    .await
    .unwrap();
    let stats = q.rule_stats(&ws, rule.id).await.unwrap();
    assert_eq!(
        (stats.queued, stats.queued_backfill, stats.failed),
        (2, 2, 1)
    );
    assert_eq!(
        stats.last_error.as_deref(),
        Some("evaluator error: the judge's answer is not valid JSON")
    );
    assert!(stats.last_error_at.is_some());
    assert_eq!(
        q.queued_rule_jobs(&ws, rule.id, Priority::Backfill)
            .await
            .unwrap(),
        2
    );
    let other = workspace(&db.meta).await;
    assert_eq!(q.rule_stats(&other, rule.id).await.unwrap().failed, 0);

    let mut tx = db.meta.pool().begin().await.unwrap();
    assert_eq!(
        orrery_queue::cancel_rule_jobs_with(&mut tx, &other, &[rule.id])
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        orrery_queue::cancel_rule_jobs_with(&mut tx, &ws, &[rule.id])
            .await
            .unwrap(),
        2
    );
    tx.commit().await.unwrap();
    let stats = q.rule_stats(&ws, rule.id).await.unwrap();
    assert_eq!((stats.queued, stats.cancelled, stats.failed), (0, 2, 1));

    // Leased and succeeded jobs count too, once each.
    q.enqueue(
        &ws,
        &[
            ruled("leased", Priority::Interactive),
            ruled("succeeded", Priority::Interactive),
        ],
    )
    .await
    .unwrap();
    let running = q.lease(&lease("w", 2)).await.unwrap();
    let done = running
        .iter()
        .find(|l| l.job.idempotency_key == "succeeded")
        .unwrap();
    q.complete(&fence("w", &done.job), &json!({}))
        .await
        .unwrap();
    let stats = q.rule_stats(&ws, rule.id).await.unwrap();
    assert_eq!((stats.leased, stats.succeeded), (1, 1));
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_large_estimate_does_not_defer_an_affordable_sibling() {
    let db = TestDatabase::create().await;
    let q = queue(&db);
    let ws = workspace(&db.meta).await;
    let limit = RateLimit::tokens(CredentialId::new_v7(), "m", 600);
    let mut large = job("large");
    large.estimated_units = 300;
    large.rate_limits = vec![limit.clone()];
    let mut small = job("small");
    small.estimated_units = 10;
    small.rate_limits = vec![limit.clone()];
    let ids = q.enqueue(&ws, &[large, small]).await.unwrap();
    q.set_bucket(&limit.key, 100.0).await;
    assert!(q.lease(&lease("w", 1)).await.unwrap().is_empty());
    let wait = q.seconds_until_eligible(ids[1].id).await;
    let next = q.lease(&lease("w", 1)).await.unwrap();
    db.drop().await;
    assert!(wait <= 0.0, "affordable sibling deferred for {wait}s");
    assert_eq!(next.len(), 1);
    assert_eq!(next[0].job.id, ids[1].id);
}

/// Whether job `id` is free of row locks, asked on a connection, a thread
/// and a runtime of its own while the caller's single-threaded runtime is
/// blocked: no task of the caller's pool can send anything meanwhile, so a
/// lock this sees is one the caller's last call left held.
fn unlocked(url: &str, id: JobId) -> bool {
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                runtime.block_on(async {
                    use sqlx::Connection as _;
                    let mut conn = sqlx::PgConnection::connect(url).await.unwrap();
                    let free: Option<uuid::Uuid> = sqlx::query_scalar(
                        "SELECT id FROM jobs WHERE id = $1 FOR UPDATE SKIP LOCKED",
                    )
                    .bind(id.as_uuid())
                    .fetch_optional(&mut conn)
                    .await
                    .unwrap();
                    conn.close().await.unwrap();
                    free.is_some()
                })
            })
            .join()
            .unwrap()
    })
}

// A single-threaded runtime (the default), so a rollback left to the pool's
// own task cannot run before `unlocked` looks.
#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_refused_call_releases_the_job_row_before_it_returns() {
    let db = TestDatabase::create().await;
    let q = queue(&db);
    let scope = workspace(&db.meta).await;
    let url = db.config.url.expose().clone();
    let id = q.enqueue(&scope, &[job("refused")]).await.unwrap()[0].id;
    let leased = q.lease(&lease("w1", 1)).await.unwrap().remove(0);
    let access = q
        .job_access(&leased.key, Some("token"))
        .await
        .unwrap()
        .unwrap();
    let stale = Fence {
        attempt: 0,
        ..fence("w1", &leased.job)
    };
    let failure = Failure {
        error: "refused".into(),
        retryable: true,
        retry_after: None,
    };

    // Each call locks the job row, then refuses.
    assert!(matches!(
        q.heartbeat(&stale, Duration::from_secs(60)).await,
        Err(QueueError::LeaseLost)
    ));
    assert!(unlocked(&url, id), "heartbeat");
    assert!(matches!(
        q.complete(&stale, &json!({})).await,
        Err(QueueError::LeaseLost)
    ));
    assert!(unlocked(&url, id), "complete");
    assert!(matches!(
        q.fail(&stale, &failure).await,
        Err(QueueError::LeaseLost)
    ));
    assert!(unlocked(&url, id), "fail");
    assert!(matches!(
        q.retry(&scope, id).await,
        Err(QueueError::Conflict(_))
    ));
    assert!(unlocked(&url, id), "retry");
    q.complete(&fence("w1", &leased.job), &json!({}))
        .await
        .unwrap();
    assert!(matches!(
        q.cancel(&scope, id).await,
        Err(QueueError::Conflict(_))
    ));
    assert!(unlocked(&url, id), "cancel");
    assert!(matches!(
        q.begin_call(&access).await,
        Err(QueueError::LeaseLost)
    ));
    assert!(unlocked(&url, id), "begin_call");
    db.drop().await;
}
