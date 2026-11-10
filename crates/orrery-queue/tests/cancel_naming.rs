//! A trace deletion's cancellation of queued jobs counts in the job outcome
//! metric. This is the only test of this binary, so the process-wide
//! metrics change only here.

#![allow(clippy::unwrap_used)]

use orrery_core::ids::{RunId, TraceId};
use orrery_core::job::{JobGrants, JobKind};
use orrery_core::metrics::{JobOutcomeLabels, metrics};
use orrery_meta::testing::TestDatabase;
use orrery_queue::{JobQueue, NewJob, QueueConfig};

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_job_cancelled_by_a_trace_delete_counts_as_cancelled() {
    let db = TestDatabase::create().await;
    let tenant = db.meta.ensure_local_tenant().await.unwrap();
    #[allow(clippy::disallowed_methods)]
    let scope = tenant.workspace.scope();
    let queue = JobQueue::new(db.meta.pool().clone(), QueueConfig::default());
    let run = RunId::new_v7();
    let trace = TraceId::from_uuid(run.as_uuid());
    let kind = JobKind::new("evaluate_run").unwrap();
    let mut job = NewJob::new(kind.clone(), "cancel:metric");
    job.grants = JobGrants {
        runs: vec![run],
        traces: vec![trace],
        ..JobGrants::default()
    };
    queue.enqueue(&scope, &[job]).await.unwrap();

    let counter = metrics()
        .queue_job_outcomes
        .get_or_create(&JobOutcomeLabels {
            kind: kind.metric_label(),
            outcome: "cancelled",
        })
        .clone();
    let before = counter.get();
    let (cancelled, _) = queue
        .cancel_jobs_naming(&scope, &[trace], &[run])
        .await
        .unwrap();
    assert_eq!(cancelled, 1);
    assert_eq!(counter.get(), before + 1);
    db.drop().await;
}
