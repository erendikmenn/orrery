//! How one lease treats rate-limit buckets across fairness groups, against
//! real Postgres row locks: it waits for the first group's buckets, and,
//! once it holds some, leaves a further group whose bucket another
//! transaction holds for later instead of waiting.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use std::time::Duration;

use orrery_core::ids::{CredentialId, WorkspaceScope};
use orrery_core::job::{JobKind, JobStatus, RateLimit};
use orrery_meta::testing::TestDatabase;
use orrery_queue::{Holder, JobQueue, LeaseRequest, NewJob, QueueConfig};
use sqlx::Postgres;

async fn setup() -> (TestDatabase, JobQueue, WorkspaceScope) {
    let db = TestDatabase::create().await;
    let org = db.meta.organizations().create("contention").await.unwrap();
    let workspace = db
        .meta
        .workspaces()
        .create(org.id, "contention")
        .await
        .unwrap();
    #[allow(clippy::disallowed_methods)]
    let scope = workspace.scope();
    let q = JobQueue::new(db.meta.pool().clone(), QueueConfig::default());
    (db, q, scope)
}

fn kind() -> JobKind {
    JobKind::new("credential_check").unwrap()
}

/// A job of fairness group `group` that draws from `limits`.
fn job(key: &str, group: &str, limits: &[RateLimit]) -> NewJob {
    let mut new = NewJob::new(kind(), key);
    new.fairness_key = Some(group.to_owned());
    new.rate_limits = limits.to_vec();
    new
}

fn request(max_jobs: u32) -> LeaseRequest {
    LeaseRequest {
        holder: Holder::new("token", "worker").unwrap(),
        kinds: vec![kind()],
        max_jobs,
        lease_for: Duration::from_secs(60),
        wait: Duration::ZERO,
    }
}

/// A transaction of its own holding bucket `key`, and its backend pid.
async fn hold_bucket(db: &TestDatabase, key: &str) -> (sqlx::Transaction<'static, Postgres>, i32) {
    let mut holder = db.meta.pool().begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *holder)
        .await
        .unwrap();
    sqlx::query("SELECT key FROM rate_limit_buckets WHERE key = $1 FOR UPDATE")
        .bind(key)
        .execute(&mut *holder)
        .await
        .unwrap();
    (holder, pid)
}

async fn wait_for_waiter(db: &TestDatabase, blocker: i32) -> bool {
    let waiting = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let found: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pg_stat_activity \
                 WHERE $1 = ANY(pg_blocking_pids(pid)))",
            )
            .bind(blocker)
            .fetch_one(db.meta.pool())
            .await
            .unwrap();
            if found {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    waiting.is_ok()
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_later_group_whose_bucket_is_held_is_left_without_waiting() {
    let (db, q, ws) = setup().await;
    let first = RateLimit::requests(CredentialId::new_v7(), 60);
    let busy = RateLimit::requests(CredentialId::new_v7(), 60);
    let enqueued = q
        .enqueue(
            &ws,
            &[
                job("first", "group-a", std::slice::from_ref(&first)),
                job("second", "group-b", std::slice::from_ref(&busy)),
            ],
        )
        .await
        .unwrap();
    let (first_id, second_id) = (enqueued[0].id, enqueued[1].id);

    let (holder, _) = hold_bucket(&db, &busy.key).await;
    let started = q.bucket_level(&busy.key).await.unwrap();
    // The lease holds group-a's bucket when it reaches group-b, so it must
    // not wait for the row another transaction holds.
    let leased = tokio::time::timeout(Duration::from_secs(10), q.lease(&request(2)))
        .await
        .expect("a lease holding buckets must not wait for another")
        .unwrap();
    let leased_ids: Vec<_> = leased.iter().map(|l| l.job.id).collect();
    let first_reserved = q.holds_reservation(first_id).await;
    let second = q.get(&ws, second_id).await.unwrap().unwrap();
    let eligible_in = q.seconds_until_eligible(second_id).await;
    holder.rollback().await.unwrap();
    let after = q.bucket_level(&busy.key).await.unwrap();

    assert_eq!(leased_ids, vec![first_id], "only group-a's job is leased");
    assert!(first_reserved, "group-a's job took its reservation");
    assert_eq!(second.status, JobStatus::Queued);
    assert!(eligible_in <= 0.0, "left, not deferred: {eligible_in}");
    assert!(after >= started, "the busy bucket is untouched");

    // Once the row is free, group-b's job is served and charged.
    let next = q.lease(&request(2)).await.unwrap();
    let second_reserved = q.holds_reservation(second_id).await;
    let level = q.bucket_level(&busy.key).await.unwrap();
    db.drop().await;
    assert_eq!(next.len(), 1);
    assert_eq!(next[0].job.id, second_id);
    assert!(second_reserved, "group-b's job took its reservation");
    assert!(level < 60.0, "the bucket was charged: {level}");
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_later_groups_free_bucket_is_taken_from() {
    let (db, q, ws) = setup().await;
    let first = RateLimit::requests(CredentialId::new_v7(), 60);
    let second = RateLimit::requests(CredentialId::new_v7(), 60);
    let enqueued = q
        .enqueue(
            &ws,
            &[
                job("first", "group-a", std::slice::from_ref(&first)),
                job("second", "group-b", std::slice::from_ref(&second)),
            ],
        )
        .await
        .unwrap();
    // Not held by anyone: the lease reaches group-b holding group-a's
    // bucket and takes group-b's without waiting.
    let leased = q.lease(&request(2)).await.unwrap();
    let reservation = q.holds_reservation(enqueued[1].id).await;
    let level = q.bucket_level(&second.key).await.unwrap();
    db.drop().await;
    assert_eq!(leased.len(), 2);
    assert!(reservation, "the second group's job holds a reservation");
    assert!(
        level < 60.0,
        "the second group's bucket was charged: {level}"
    );
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_lease_waits_for_its_first_groups_bucket() {
    let (db, q, ws) = setup().await;
    let limit = RateLimit::requests(CredentialId::new_v7(), 60);
    let enqueued = q
        .enqueue(
            &ws,
            &[job("waits", "group-a", std::slice::from_ref(&limit))],
        )
        .await
        .unwrap();
    let (holder, pid) = hold_bucket(&db, &limit.key).await;
    let pending = {
        let q = q.clone();
        tokio::spawn(async move { q.lease(&request(1)).await })
    };
    let waited = wait_for_waiter(&db, pid).await;
    let done_early = pending.is_finished();
    holder.rollback().await.unwrap();
    let leased = tokio::time::timeout(Duration::from_secs(30), pending)
        .await
        .expect("the lease ends once the bucket is free")
        .unwrap()
        .unwrap();
    db.drop().await;
    assert!(waited, "the lease did not wait on the bucket row");
    assert!(!done_early, "the lease returned before the bucket was free");
    assert_eq!(leased.len(), 1);
    assert_eq!(leased[0].job.id, enqueued[0].id);
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_lease_takes_no_more_than_max_jobs_across_groups() {
    let (db, q, ws) = setup().await;
    q.enqueue(
        &ws,
        &[
            job("a-0", "group-a", &[]),
            job("b-0", "group-b", &[]),
            job("b-1", "group-b", &[]),
            job("b-2", "group-b", &[]),
        ],
    )
    .await
    .unwrap();
    let leased = q.lease(&request(2)).await.unwrap();
    db.drop().await;
    let keys: Vec<_> = leased
        .iter()
        .map(|l| l.job.idempotency_key.clone())
        .collect();
    assert_eq!(keys.len(), 2, "{keys:?}");
    assert_eq!(keys[0], "a-0");
}
