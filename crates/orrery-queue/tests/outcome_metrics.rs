//! The outcome counters a job's end adds to, against real Postgres.
//!
//! One test in this binary: the counters are process-wide, and a second
//! test sharing the process would change them under this one's deltas.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use std::time::Duration;

use orrery_core::job::{JobKind, JobStatus};
use orrery_core::metrics::{JobOutcomeLabels, metrics};
use orrery_meta::testing::TestDatabase;
use orrery_queue::{Failure, Fence, Holder, JobQueue, LeaseRequest, NewJob, QueueConfig};
use serde_json::json;

fn kind() -> JobKind {
    JobKind::new("credential_check").unwrap()
}

fn outcome(label: &'static str) -> u64 {
    metrics()
        .queue_job_outcomes
        .get_or_create(&JobOutcomeLabels {
            kind: kind().metric_label(),
            outcome: label,
        })
        .get()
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

fn failure(retryable: bool) -> Failure {
    Failure {
        error: "boom".to_owned(),
        retryable,
        retry_after: None,
    }
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn each_end_of_a_job_counts_as_its_own_outcome() {
    let db = TestDatabase::create().await;
    let org = db.meta.organizations().create("outcomes").await.unwrap();
    let workspace = db
        .meta
        .workspaces()
        .create(org.id, "outcomes")
        .await
        .unwrap();
    #[allow(clippy::disallowed_methods)]
    let ws = workspace.scope();
    let q = JobQueue::new(db.meta.pool().clone(), QueueConfig::default());
    let mut once = NewJob::new(kind(), "once");
    once.max_attempts = 1;
    q.enqueue(
        &ws,
        &[
            NewJob::new(kind(), "done"),
            NewJob::new(kind(), "retried"),
            NewJob::new(kind(), "failed"),
            NewJob::new(kind(), "cancelled"),
            NewJob::new(kind(), "expired"),
            once,
        ],
    )
    .await
    .unwrap();
    let leased = q.lease(&request(6)).await.unwrap();
    let by_key = |key: &str| {
        leased
            .iter()
            .find(|l| l.job.idempotency_key == key)
            .unwrap()
            .job
            .clone()
    };

    let succeeded_before = outcome("succeeded");
    q.complete(&fence(&by_key("done")), &json!({}))
        .await
        .unwrap();
    let (retried_before, failed_before) = (outcome("retried"), outcome("failed"));
    let retried = q
        .fail(&fence(&by_key("retried")), &failure(true))
        .await
        .unwrap();
    let retried_after = outcome("retried");
    let failed_mid = outcome("failed");
    let failed = q
        .fail(&fence(&by_key("failed")), &failure(false))
        .await
        .unwrap();
    let failed_after = outcome("failed");
    let cancelled_before = outcome("cancelled");
    q.cancel(&ws, by_key("cancelled").id).await.unwrap();

    // The reaper, one job at a time: a job with attempts left, then one
    // without, so swapped outcomes would not cancel out in the totals.
    let (expired_before, reaped_failed_before) = (outcome("expired"), outcome("failed"));
    q.expire_lease(by_key("expired").id).await;
    let first_reaped = q.reap().await.unwrap();
    let (expired_after_first, failed_after_first) = (outcome("expired"), outcome("failed"));
    q.expire_lease(by_key("once").id).await;
    let second_reaped = q.reap().await.unwrap();
    let results = (
        outcome("succeeded") - succeeded_before,
        retried_after - retried_before,
        failed_mid - failed_before,
        failed_after - failed_mid,
        outcome("cancelled") - cancelled_before,
        expired_after_first - expired_before,
        failed_after_first - reaped_failed_before,
        outcome("expired") - expired_after_first,
        outcome("failed") - failed_after_first,
    );
    db.drop().await;

    assert_eq!(retried.status, JobStatus::Queued);
    assert_eq!(failed.status, JobStatus::Failed);
    assert_eq!((first_reaped, second_reaped), (1, 1));
    assert_eq!(
        results,
        (1, 1, 0, 1, 1, 1, 0, 0, 1),
        "succeeded, retried, failed by the retry, failed, cancelled, expired by the first \
         reap, failed by the first reap, expired by the second reap, failed by the second reap"
    );
}
