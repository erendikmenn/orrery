//! Settlement under concurrent row locks, against real Postgres.
#![allow(clippy::unwrap_used)]
use orrery_core::ids::CredentialId;
use orrery_core::job::{JobKind, RateLimit};
use orrery_meta::testing::TestDatabase;
use orrery_queue::{
    CallReservation, CallUsage, Holder, JobQueue, LeaseRequest, NewJob, QueueConfig,
};
use std::time::Duration;

async fn setup() -> (TestDatabase, JobQueue, CallReservation, String) {
    let db = TestDatabase::create().await;
    let org = db.meta.organizations().create("org").await.unwrap();
    let ws = db.meta.workspaces().create(org.id, "ws").await.unwrap();
    #[allow(clippy::disallowed_methods)]
    let scope = ws.scope();
    let q = JobQueue::new(db.meta.pool().clone(), QueueConfig::default());
    let kind = JobKind::new("credential_check").unwrap();
    let limit = RateLimit::tokens(CredentialId::new_v7(), "m", 600);
    let mut job = NewJob::new(kind.clone(), "settlement");
    job.rate_limits = vec![limit.clone()];
    job.estimated_units = 30;
    q.enqueue(&scope, &[job]).await.unwrap();
    let leased = q
        .lease(&LeaseRequest {
            holder: Holder::new("token", "w").unwrap(),
            kinds: vec![kind],
            max_jobs: 1,
            lease_for: Duration::from_secs(60),
            wait: Duration::ZERO,
        })
        .await
        .unwrap()
        .remove(0);
    let access = q.job_access(&leased.key).await.unwrap().unwrap();
    let reservation = q.begin_call(&access).await.unwrap();
    (db, q, reservation, limit.key)
}

async fn wait_for_waiter(db: &TestDatabase, blocker: i32) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let waiting: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid)))"
            ).bind(blocker).fetch_one(db.meta.pool()).await.unwrap();
            if waiting { break; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn settlement_reads_the_clock_after_waiting_for_the_bucket() {
    let (db, q, reservation, key) = setup().await;
    let mut holder = db.meta.pool().begin().await.unwrap();
    let blocker: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *holder)
        .await
        .unwrap();
    sqlx::query("SELECT key FROM rate_limit_buckets WHERE key = $1 FOR UPDATE")
        .bind(&key)
        .execute(&mut *holder)
        .await
        .unwrap();
    let settle = tokio::spawn(async move { q.finish_call(&reservation, CallUsage::None).await });
    wait_for_waiter(&db, blocker).await;
    let updated: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
        "UPDATE rate_limit_buckets SET tokens = 0, updated_at = clock_timestamp() WHERE key = $1 RETURNING updated_at"
    ).bind(&key).fetch_one(&mut *holder).await.unwrap();
    holder.commit().await.unwrap();
    settle.await.unwrap().unwrap();
    let after: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT updated_at FROM rate_limit_buckets WHERE key = $1")
            .bind(&key)
            .fetch_one(db.meta.pool())
            .await
            .unwrap();
    db.drop().await;
    assert!(
        after >= updated,
        "settlement moved time backwards: {updated} -> {after}"
    );
}
