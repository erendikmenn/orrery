//! LIM-041 boundaries against real Postgres, including the first item over a batch.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]
use orrery_core::ids::WorkspaceScope;
use orrery_core::job::{JobKind, JobStatus, retry_delay};
use orrery_meta::testing::TestDatabase;
use orrery_queue::{Holder, JobQueue, LeaseRequest, NewJob, QueueConfig, QueueError};
use std::time::{Duration, Instant};

async fn workspace(db: &TestDatabase) -> WorkspaceScope {
    let org = db.meta.organizations().create("limit").await.unwrap();
    let workspace = db.meta.workspaces().create(org.id, "limit").await.unwrap();
    #[allow(clippy::disallowed_methods)]
    workspace.scope()
}
fn job(i: usize) -> NewJob {
    NewJob::new(
        JobKind::new("credential_check").unwrap(),
        format!("boundary-{i}"),
    )
}
fn request() -> LeaseRequest {
    LeaseRequest {
        holder: Holder::new("fixture", "limit").unwrap(),
        kinds: vec![JobKind::new("credential_check").unwrap()],
        max_jobs: 32,
        lease_for: Duration::from_secs(60),
        wait: Duration::ZERO,
    }
}

#[tokio::test]
#[ignore = "needs isolated containers: just security limits"]
async fn lim041_enqueue_10000_and_10001_is_atomic() {
    let db = TestDatabase::create().await;
    let ws = workspace(&db).await;
    let q = JobQueue::new(db.meta.pool().clone(), QueueConfig::default());
    let accepted = q
        .enqueue(&ws, &(0..10000).map(job).collect::<Vec<_>>())
        .await
        .unwrap();
    assert_eq!(accepted.len(), 10000);
    assert!(accepted.iter().all(|entry| entry.created));
    assert!(matches!(
        q.enqueue(&ws, &(10000..20001).map(job).collect::<Vec<_>>())
            .await,
        Err(QueueError::Invalid(_))
    ));
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM jobs")
        .fetch_one(db.meta.pool())
        .await
        .unwrap();
    assert_eq!(count, 10000);
    for entry in accepted {
        assert_eq!(
            q.get(&ws, entry.id).await.unwrap().unwrap().status,
            JobStatus::Queued
        );
    }
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs isolated containers: just security limits"]
async fn lim041_reaper_and_retry_default_and_lowered_batches() {
    for (batch, added_attempts) in [(500, 3), (16, 1)] {
        let db = TestDatabase::create().await;
        let ws = workspace(&db).await;
        let q = JobQueue::new(
            db.meta.pool().clone(),
            QueueConfig {
                reap_batch: batch,
                manual_retry_attempts: added_attempts,
                ..QueueConfig::default()
            },
        );
        q.enqueue(&ws, &(0..=batch as usize).map(job).collect::<Vec<_>>())
            .await
            .unwrap();
        let mut leased = vec![];
        loop {
            let next = q.lease(&request()).await.unwrap();
            if next.is_empty() {
                break;
            }
            leased.extend(next);
        }
        assert_eq!(leased.len(), batch as usize + 1);
        for entry in &leased {
            q.expire_lease(entry.job.id).await;
        }
        assert_eq!(q.reap().await.unwrap(), batch as usize);
        let remaining: i64 =
            sqlx::query_scalar("SELECT count(*) FROM jobs WHERE status = 'leased'")
                .fetch_one(db.meta.pool())
                .await
                .unwrap();
        assert_eq!(remaining, 1);
        assert_eq!(q.reap().await.unwrap(), 1);
        assert_eq!(q.reap().await.unwrap(), 0);
        let id = leased[0].job.id;
        q.cancel(&ws, id).await.unwrap();
        let retried = q.retry(&ws, id).await.unwrap();
        assert_eq!(retried.max_attempts, retried.attempts + added_attempts);
        db.drop().await;
    }
}

#[tokio::test]
#[ignore = "needs isolated containers: just security limits"]
async fn lim041_missed_notification_fallback_default_and_lowered() {
    for interval in [Duration::from_secs(5), Duration::from_millis(50)] {
        let db = TestDatabase::create().await;
        let ws = workspace(&db).await;
        let q = JobQueue::new(
            db.meta.pool().clone(),
            QueueConfig {
                poll_interval: interval,
                ..QueueConfig::default()
            },
        );
        // Independent producer: no shared wake handle or notification listener.
        let producer = JobQueue::new(db.meta.pool().clone(), QueueConfig::default());
        let mut waiting = request();
        waiting.wait = Duration::from_secs(20);
        let start = Instant::now();
        let pending = tokio::spawn(async move { q.lease(&waiting).await.unwrap() });
        tokio::time::sleep(interval / 4).await;
        let entry = producer.enqueue(&ws, &[job(0)]).await.unwrap()[0].id;
        let leased = pending.await.unwrap();
        assert_eq!(leased.len(), 1);
        assert_eq!(leased[0].job.id, entry);
        assert!(start.elapsed() >= interval);
        assert!(start.elapsed() < interval + Duration::from_secs(5));
        db.drop().await;
    }
}

#[test]
fn lim041_backoff_and_retry_after_caps() {
    for attempt in 1..=12 {
        let maximum = Duration::from_secs((1_u64 << (attempt - 1)).min(900));
        assert_eq!(retry_delay(attempt, None, 1.0), maximum);
        assert_eq!(retry_delay(attempt, None, 0.0), maximum / 2);
    }
    for seconds in [3599, 3600, 3601] {
        assert_eq!(
            retry_delay(1, Some(Duration::from_secs(seconds)), 0.0),
            Duration::from_secs(seconds.min(3600))
        );
    }
}

#[tokio::test]
#[ignore = "needs isolated containers: just security limits"]
async fn lim041_throttled_siblings_500_and_501() {
    use orrery_core::ids::CredentialId;
    use orrery_core::job::RateLimit;
    for count in [500, 501] {
        let db = TestDatabase::create().await;
        let ws = workspace(&db).await;
        let q = JobQueue::new(db.meta.pool().clone(), QueueConfig::default());
        let limit = RateLimit::requests(CredentialId::new_v7(), 1);
        let jobs: Vec<_> = (0..count)
            .map(|i| {
                let mut new = job(i);
                new.rate_limits = vec![limit.clone()];
                new
            })
            .collect();
        q.enqueue(&ws, &jobs).await.unwrap();
        q.set_bucket(&limit.key, 0.0).await;
        let mut single = request();
        single.max_jobs = 1;
        assert!(q.lease(&single).await.unwrap().is_empty());
        let deferred: i64 = sqlx::query_scalar("SELECT count(*) FROM jobs WHERE run_after > now()")
            .fetch_one(db.meta.pool())
            .await
            .unwrap();
        assert_eq!(deferred, 500);
        let unchanged: i64 = sqlx::query_scalar("SELECT count(*) FROM jobs WHERE run_after <= now() AND status = 'queued' AND attempts = 0")
            .fetch_one(db.meta.pool()).await.unwrap();
        assert_eq!(unchanged, i64::try_from(count).unwrap() - 500);
        db.drop().await;
    }
}
