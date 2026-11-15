//! What ending a lease does to its rate-limit reservation and result, the
//! lock a completion takes before its surrounding transaction, and a call
//! made with a lease that names an impossible attempt.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use std::time::Duration;

use orrery_core::ids::{CredentialId, WorkspaceScope};
use orrery_core::job::{JobKind, JobStatus, RateLimit};
use orrery_meta::testing::TestDatabase;
use orrery_queue::{
    CallUsage, Fence, Holder, JobQueue, LeaseRequest, NewJob, QueueConfig, QueueError,
};
use serde_json::{Value, json};

async fn setup() -> (TestDatabase, JobQueue, WorkspaceScope) {
    let db = TestDatabase::create().await;
    let org = db.meta.organizations().create("lease-end").await.unwrap();
    let workspace = db
        .meta
        .workspaces()
        .create(org.id, "lease-end")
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

fn request(max_jobs: u32) -> LeaseRequest {
    LeaseRequest {
        holder: Holder::new("token", "worker").unwrap(),
        kinds: vec![kind()],
        max_jobs,
        lease_for: Duration::from_secs(60),
        wait: Duration::ZERO,
    }
}

fn fence(job: &orrery_queue::Job) -> Fence {
    Fence {
        job_id: job.id,
        holder: Holder::new("token", "worker").unwrap(),
        attempt: job.attempts,
    }
}

/// A JSON string whose text form (quotes included) is `len` bytes.
fn json_of_len(len: usize) -> Value {
    json!("x".repeat(len - 2))
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_result_is_held_to_its_exact_size_limit() {
    let (db, q, ws) = setup().await;
    q.enqueue(
        &ws,
        &[NewJob::new(kind(), "exact"), NewJob::new(kind(), "over")],
    )
    .await
    .unwrap();
    let leased = q.lease(&request(2)).await.unwrap();
    let (exact, over) = (&leased[0].job, &leased[1].job);

    let refused = q
        .complete(
            &fence(over),
            &json_of_len(orrery_queue::MAX_RESULT_BYTES + 1),
        )
        .await;
    let after_refusal = q.get(&ws, over.id).await.unwrap().unwrap();
    let done = q
        .complete(&fence(exact), &json_of_len(orrery_queue::MAX_RESULT_BYTES))
        .await;
    db.drop().await;

    assert_eq!(orrery_queue::MAX_RESULT_BYTES, 65_536);
    assert!(
        matches!(refused, Err(QueueError::Invalid(_))),
        "{refused:?}"
    );
    assert_eq!(after_refusal.status, JobStatus::Leased);
    assert_eq!(done.unwrap().status, JobStatus::Succeeded);
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_lease_that_spent_its_reservation_gives_nothing_back() {
    let (db, q, ws) = setup().await;
    let limit = RateLimit::tokens(CredentialId::new_v7(), "m", 600);
    let mut new = NewJob::new(kind(), "spent");
    new.rate_limits = vec![limit.clone()];
    new.estimated_units = 300;
    q.enqueue(&ws, &[new]).await.unwrap();
    let leased = q.lease(&request(1)).await.unwrap().remove(0);
    let access = q
        .job_access(&leased.key, Some("token"))
        .await
        .unwrap()
        .unwrap();
    let call = q.begin_call(&access).await.unwrap();
    q.finish_call(
        &call,
        CallUsage::Reported {
            prompt_tokens: 150,
            completion_tokens: 150,
        },
    )
    .await
    .unwrap();
    // The settled call took the reservation: ending the lease must not
    // refund it (10 tokens a second refill; 300 would come back with a
    // refund).
    q.set_bucket(&limit.key, 100.0).await;
    q.complete(&fence(&leased.job), &json!({})).await.unwrap();
    let level = q.bucket_level(&limit.key).await.unwrap();
    db.drop().await;
    assert!(
        (100.0..250.0).contains(&level),
        "a spent reservation was refunded: {level}"
    );
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn preparing_a_completion_is_fenced_and_configures_new_limits() {
    let (db, q, ws) = setup().await;
    q.enqueue(&ws, &[NewJob::new(kind(), "completion")])
        .await
        .unwrap();
    let leased = q.lease(&request(1)).await.unwrap().remove(0);
    let new_limit = RateLimit::requests(CredentialId::new_v7(), 30);

    // The current lease: the new bucket exists after its transaction.
    let mut tx = db.meta.pool().begin().await.unwrap();
    q.prepare_completion_with(
        &mut tx,
        &ws,
        &fence(&leased.job),
        std::slice::from_ref(&new_limit),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let configured = q.bucket_level(&new_limit.key).await;

    // An ended lease: refused, and nothing new is configured.
    let later_limit = RateLimit::requests(CredentialId::new_v7(), 30);
    q.expire_lease(leased.job.id).await;
    let mut tx = db.meta.pool().begin().await.unwrap();
    let lost = q
        .prepare_completion_with(
            &mut tx,
            &ws,
            &fence(&leased.job),
            std::slice::from_ref(&later_limit),
        )
        .await;
    tx.rollback().await.unwrap();
    let not_configured = q.bucket_level(&later_limit.key).await;
    db.drop().await;

    assert!(
        configured.is_some_and(|level| level > 0.0),
        "the new limit's bucket was not created: {configured:?}"
    );
    assert!(matches!(lost, Err(QueueError::LeaseLost)), "{lost:?}");
    assert_eq!(not_configured, None);
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_call_for_an_attempt_past_the_column_is_refused() {
    let (db, q, ws) = setup().await;
    q.enqueue(&ws, &[NewJob::new(kind(), "huge-attempt")])
        .await
        .unwrap();
    let leased = q.lease(&request(1)).await.unwrap().remove(0);
    let mut access = q
        .job_access(&leased.key, Some("token"))
        .await
        .unwrap()
        .unwrap();
    // No lease reaches this attempt: it must not stand for attempt 1.
    access.attempt = u32::MAX;
    let result = q.begin_call(&access).await;
    db.drop().await;
    assert!(matches!(result, Err(QueueError::LeaseLost)), "{result:?}");
}
