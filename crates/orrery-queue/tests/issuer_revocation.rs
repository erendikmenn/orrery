//! The authority delegated to a job ends with its issuing worker token.
#![allow(clippy::unwrap_used)]
use orrery_core::job::JobKind;
use orrery_meta::testing::TestDatabase;
use orrery_queue::{Holder, JobQueue, LeaseRequest, NewJob, QueueConfig};
use std::time::Duration;

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn revoking_the_issuer_immediately_revokes_its_job_keys() {
    let db = TestDatabase::create().await;
    let tenant = db.meta.ensure_local_tenant().await.unwrap();
    #[allow(clippy::disallowed_methods)]
    let scope = tenant.workspace.scope();
    let queue = JobQueue::new(db.meta.pool().clone(), QueueConfig::default());
    let issuer = db
        .meta
        .worker_tokens()
        .create("revocable fleet")
        .await
        .unwrap();
    let kind = JobKind::new("credential_check").unwrap();
    queue
        .enqueue(&scope, &[NewJob::new(kind.clone(), "issuer-revocation")])
        .await
        .unwrap();
    let mut jobs = queue
        .lease(&LeaseRequest {
            holder: Holder::new(&issuer.record.id.to_string(), "worker").unwrap(),
            kinds: vec![kind],
            max_jobs: 1,
            lease_for: Duration::from_secs(60),
            wait: Duration::ZERO,
        })
        .await
        .unwrap();
    let job = jobs.pop().unwrap();
    assert!(queue.job_access(&job.key, None).await.unwrap().is_some());
    db.meta
        .worker_tokens()
        .revoke(issuer.record.id)
        .await
        .unwrap()
        .unwrap();
    let refused = queue.job_access(&job.key, None).await.unwrap().is_none();
    db.drop().await;
    assert!(refused, "revoked fleet still authorizes a live job key");
}
