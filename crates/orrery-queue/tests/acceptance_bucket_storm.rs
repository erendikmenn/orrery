//! QUE-008: overlapping rate buckets remain bounded under concurrent lease load.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use std::collections::BTreeSet;
use std::time::Duration;

use orrery_core::ids::CredentialId;
use orrery_core::job::{JobKind, JobStatus, RateLimit};
use orrery_meta::testing::TestDatabase;
use orrery_queue::{Holder, JobQueue, LeaseRequest, NewJob, QueueConfig};

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_overlapping_bucket_storm_never_deadlocks_or_overspends() {
    let db = TestDatabase::create().await;
    let tenant = db.meta.ensure_local_tenant().await.unwrap();
    #[allow(clippy::disallowed_methods)]
    let scope = tenant.workspace.scope();
    let q = JobQueue::new(db.meta.pool().clone(), QueueConfig::default());
    let credentials = [
        CredentialId::new_v7(),
        CredentialId::new_v7(),
        CredentialId::new_v7(),
    ];
    let limits: Vec<_> = credentials
        .into_iter()
        .map(|id| RateLimit::requests(id, 1))
        .collect();
    let jobs: Vec<_> = (0..128)
        .map(|index| {
            let mut job = NewJob::new(
                JobKind::new("credential_check").unwrap(),
                format!("storm-{index}"),
            );
            // Every pair overlaps, with deliberately opposing input key orders.
            let a = index % 3;
            let b = (index + 1) % 3;
            job.rate_limits = if index % 2 == 0 {
                vec![limits[a].clone(), limits[b].clone()]
            } else {
                vec![limits[b].clone(), limits[a].clone()]
            };
            job
        })
        .collect();
    let queued = q.enqueue(&scope, &jobs).await.unwrap();
    let before: i64 = sqlx::query_scalar(
        "SELECT deadlocks FROM pg_stat_database WHERE datname=current_database()",
    )
    .fetch_one(db.meta.pool())
    .await
    .unwrap();
    assert_eq!(before, 0);
    // Hold a real bucket lock while the storm starts; release before the lease
    // timeout. This injects contention without changing any production setting.
    let mut held = db.meta.pool().begin().await.unwrap();
    sqlx::query("SELECT key FROM rate_limit_buckets ORDER BY key FOR UPDATE")
        .execute(&mut *held)
        .await
        .unwrap();
    let mut tasks = tokio::task::JoinSet::new();
    for index in 0..32 {
        let queue = q.clone();
        tasks.spawn(async move {
            queue
                .lease(&LeaseRequest {
                    holder: Holder::new("acceptance", &format!("storm-{index}")).unwrap(),
                    kinds: vec![JobKind::new("credential_check").unwrap()],
                    max_jobs: 8,
                    lease_for: Duration::from_secs(60),
                    wait: Duration::ZERO,
                })
                .await
                .unwrap()
        });
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    held.rollback().await.unwrap();
    let mut seen = BTreeSet::new();
    tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(result) = tasks.join_next().await {
            for leased in result.unwrap() {
                assert!(seen.insert(leased.job.id), "one job leased twice");
                assert_eq!(leased.job.attempts, 1);
                assert_eq!(leased.job.status, JobStatus::Leased);
            }
        }
    })
    .await
    .unwrap();
    // All jobs need two of three one-request-per-minute buckets; only one can
    // be admitted before a full minute. The storm finishes within ten seconds.
    assert_eq!(seen.len(), 1);
    for result in queued {
        let job = q.get(&scope, result.id).await.unwrap().unwrap();
        if seen.contains(&result.id) {
            assert_eq!(job.status, JobStatus::Leased);
            assert_eq!(job.attempts, 1);
        } else {
            assert_eq!(job.status, JobStatus::Queued);
            assert_eq!(job.attempts, 0);
            assert!(job.locked_until.is_none());
        }
    }
    let after: i64 = sqlx::query_scalar(
        "SELECT deadlocks FROM pg_stat_database WHERE datname=current_database()",
    )
    .fetch_one(db.meta.pool())
    .await
    .unwrap();
    assert_eq!(after, before);
    db.drop().await;
}
