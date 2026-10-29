//! Expired leases must never be revived by their former holder.
#![allow(clippy::unwrap_used)]
use orrery_core::job::JobKind;
use orrery_meta::testing::TestDatabase;
use orrery_queue::{
    Failure, Fence, Holder, JobQueue, LeaseRequest, NewJob, QueueConfig, QueueError,
};
use serde_json::json;
use std::time::Duration;

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn expired_leases_reject_every_holder_mutation() {
    let db = TestDatabase::create().await;
    let org = db.meta.organizations().create("org").await.unwrap();
    let ws = db.meta.workspaces().create(org.id, "ws").await.unwrap();
    #[allow(clippy::disallowed_methods)]
    let scope = ws.scope();
    let q = JobQueue::new(db.meta.pool().clone(), QueueConfig::default());
    let kind = JobKind::new("credential_check").unwrap();
    q.enqueue(&scope, &[NewJob::new(kind.clone(), "expired")])
        .await
        .unwrap();
    let holder = Holder::new("token", "worker").unwrap();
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
    q.expire_lease(leased.job.id).await;
    let heartbeat = q.heartbeat(&fence, Duration::from_secs(60)).await;
    q.expire_lease(leased.job.id).await;
    let complete = q.complete(&fence, &json!({})).await;
    let fail = q
        .fail(
            &fence,
            &Failure {
                error: "late".to_owned(),
                retryable: false,
                retry_after: None,
            },
        )
        .await;
    db.drop().await;
    assert!(
        matches!(heartbeat, Err(QueueError::LeaseLost)),
        "expired heartbeat revived the lease"
    );
    assert!(
        matches!(complete, Err(QueueError::LeaseLost)),
        "expired completion accepted"
    );
    assert!(
        matches!(fail, Err(QueueError::LeaseLost)),
        "expired failure accepted"
    );
}
