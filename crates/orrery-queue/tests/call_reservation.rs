//! A lease's reservation stays the lease's until its call settles, so a
//! proxy that dies between the provider's answer and the settlement (chaos
//! C-OR-02, failpoint `proxy.provider_answered_before_settle`) loses only
//! the correction: the lease's end returns the reservation (RB H5).
#![allow(clippy::unwrap_used)]
use orrery_core::ids::CredentialId;
use orrery_core::job::{JobKind, RateLimit};
use orrery_meta::testing::TestDatabase;
use orrery_queue::{
    CallUsage, Fence, Holder, JobQueue, LeaseRequest, LeasedJob, NewJob, QueueConfig, QueueError,
    Requeue,
};
use serde_json::json;
use std::time::Duration;

/// Six tokens a minute (a tenth a second), so refills stay within the
/// tolerance of these checks; a job reserves three.
async fn setup() -> (TestDatabase, JobQueue, LeasedJob, Fence, String) {
    let db = TestDatabase::create().await;
    let org = db.meta.organizations().create("org").await.unwrap();
    let ws = db.meta.workspaces().create(org.id, "ws").await.unwrap();
    #[allow(clippy::disallowed_methods)]
    let scope = ws.scope();
    let q = JobQueue::new(db.meta.pool().clone(), QueueConfig::default());
    let kind = JobKind::new("credential_check").unwrap();
    let limit = RateLimit::tokens(CredentialId::new_v7(), "m", 6);
    let mut job = NewJob::new(kind.clone(), "reservation");
    job.rate_limits = vec![limit.clone()];
    job.estimated_units = 3;
    q.enqueue(&scope, &[job]).await.unwrap();
    let holder = Holder::new("token", "w").unwrap();
    let leased = q
        .lease(&LeaseRequest {
            holder: holder.clone(),
            kinds: vec![kind],
            max_jobs: 1,
            lease_for: Duration::from_secs(60),
            wait: Duration::ZERO,
        })
        .await
        .unwrap()
        .remove(0);
    let fence = Fence {
        job_id: leased.job.id,
        holder,
        attempt: leased.job.attempts,
    };
    (db, q, leased, fence, limit.key)
}

fn near(level: f64, expected: f64) -> bool {
    (level - expected).abs() < 0.5
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_call_that_never_settles_has_its_reservation_returned_when_the_lease_ends() {
    let (db, q, leased, fence, key) = setup().await;
    let level = q.bucket_level(&key).await.unwrap();
    assert!(near(level, 3.0), "the lease reserved three: {level}");
    let access = q
        .job_access(&leased.key, Some("token"))
        .await
        .unwrap()
        .unwrap();
    let reservation = q.begin_call(&access).await.unwrap();
    // The provider answered; the proxy died before it settled the call.
    assert!(
        q.holds_reservation(leased.job.id).await,
        "still the lease's"
    );
    let requeue = Requeue {
        error: "the LLM proxy is unreachable (RemoteProtocolError)".to_owned(),
        retry_after: None,
    };
    q.requeue(&fence, &requeue).await.unwrap();
    let level = q.bucket_level(&key).await.unwrap();
    assert!(near(level, 6.0), "the lease's end returned it: {level}");
    assert!(!q.holds_reservation(leased.job.id).await);
    // A settlement that still arrives debits what the call used.
    q.finish_call(
        &reservation,
        CallUsage::Reported {
            prompt_tokens: 1,
            completion_tokens: 1,
        },
    )
    .await
    .unwrap();
    let level = q.bucket_level(&key).await.unwrap();
    assert!(near(level, 4.0), "two tokens used: {level}");
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_settled_call_takes_the_reservation_from_the_lease() {
    let (db, q, leased, fence, key) = setup().await;
    let access = q
        .job_access(&leased.key, Some("token"))
        .await
        .unwrap()
        .unwrap();
    let reservation = q.begin_call(&access).await.unwrap();
    q.finish_call(
        &reservation,
        CallUsage::Reported {
            prompt_tokens: 1,
            completion_tokens: 1,
        },
    )
    .await
    .unwrap();
    assert!(!q.holds_reservation(leased.job.id).await, "the call's now");
    let level = q.bucket_level(&key).await.unwrap();
    assert!(near(level, 4.0), "three reserved, one back: {level}");
    q.complete(&fence, &json!({})).await.unwrap();
    let level = q.bucket_level(&key).await.unwrap();
    assert!(near(level, 4.0), "nothing returned twice: {level}");
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_call_made_while_the_first_is_open_reserves_anew() {
    let (db, q, leased, fence, key) = setup().await;
    let access = q
        .job_access(&leased.key, Some("token"))
        .await
        .unwrap()
        .unwrap();
    let first = q.begin_call(&access).await.unwrap();
    // The first call has the lease's reservation and is not settled yet:
    // a second call must not use the same reservation.
    let second = q.begin_call(&access).await.unwrap();
    let level = q.bucket_level(&key).await.unwrap();
    assert!(near(level, 0.0), "the second call reserved three: {level}");
    // Without room, a third call is refused while both are open.
    assert!(matches!(
        q.begin_call(&access).await,
        Err(QueueError::RateLimited { .. })
    ));
    for call in [&second, &first] {
        q.finish_call(
            call,
            CallUsage::Reported {
                prompt_tokens: 1,
                completion_tokens: 1,
            },
        )
        .await
        .unwrap();
    }
    let level = q.bucket_level(&key).await.unwrap();
    assert!(near(level, 2.0), "two tokens each: {level}");
    assert!(!q.holds_reservation(leased.job.id).await);
    q.complete(&fence, &json!({})).await.unwrap();
    let level = q.bucket_level(&key).await.unwrap();
    assert!(near(level, 2.0), "nothing returned twice: {level}");
    db.drop().await;
}
