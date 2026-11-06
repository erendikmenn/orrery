//! Retention against real Postgres; exact cutoffs avoid wall-clock sleeps.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use orrery_core::ids::WorkspaceScope;
use orrery_core::job::JobKind;
use orrery_core::time::Timestamp;
use orrery_meta::testing::TestDatabase;
use orrery_queue::{JobQueue, NewJob, QueueConfig, QueueError};

async fn workspace(db: &TestDatabase, name: &str) -> WorkspaceScope {
    let org = db.meta.organizations().create(name).await.unwrap();
    #[allow(clippy::disallowed_methods)]
    db.meta
        .workspaces()
        .create(org.id, name)
        .await
        .unwrap()
        .scope()
}
fn job(key: &str) -> NewJob {
    NewJob::new(JobKind::new("credential_check").unwrap(), key)
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn strict_cutoff_preserves_identity_outcome_and_tenant_isolation() {
    let db = TestDatabase::create().await;
    let q = JobQueue::new(db.meta.pool().clone(), QueueConfig::default());
    let a = workspace(&db, "a").await;
    let b = workspace(&db, "b").await;
    let before = Timestamp::parse("2026-10-29T00:00:00Z").unwrap();
    let jobs = q
        .enqueue(
            &a,
            &[job("minus"), job("equal"), job("plus"), job("active")],
        )
        .await
        .unwrap();
    for (enqueued, offset) in jobs.iter().zip([-1, 0, 1]) {
        q.cancel(&a, enqueued.id).await.unwrap();
        sqlx::query("UPDATE jobs SET finished_at = $2 WHERE id = $1")
            .bind(enqueued.id.as_uuid())
            .bind(before.saturating_add_micros(offset).to_datetime())
            .execute(db.meta.pool())
            .await
            .unwrap();
    }
    assert_eq!(q.compact_before(before, 500).await.unwrap(), 1);
    assert!(q.get(&a, jobs[0].id).await.unwrap().is_none());
    for enqueued in &jobs[1..] {
        assert!(q.get(&a, enqueued.id).await.unwrap().is_some());
    }
    let again = q.enqueue(&a, &[job("minus")]).await.unwrap();
    assert_eq!(again[0].id, jobs[0].id);
    assert!(!again[0].created);
    assert!(matches!(
        q.retry(&a, jobs[0].id).await,
        Err(QueueError::Conflict(_))
    ));
    assert!(matches!(
        q.retry(&b, jobs[0].id).await,
        Err(QueueError::NotFound)
    ));
    assert!(q.enqueue(&b, &[job("minus")]).await.unwrap()[0].created);
    let receipt: (String, bool, bool) = sqlx::query_as(
        "SELECT status, compacted, to_jsonb(r) ? 'payload' OR to_jsonb(r) ? 'result' \
         FROM job_receipts r WHERE job_id = $1",
    )
    .bind(jobs[0].id.as_uuid())
    .fetch_one(db.meta.pool())
    .await
    .unwrap();
    assert_eq!(receipt, ("cancelled".into(), true, false));
    sqlx::query("DELETE FROM workspaces WHERE id = $1")
        .bind(a.workspace_id().as_uuid())
        .execute(db.meta.pool())
        .await
        .unwrap();
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM job_receipts WHERE workspace_id = $1")
            .bind(a.workspace_id().as_uuid())
            .fetch_one(db.meta.pool())
            .await
            .unwrap();
    assert_eq!(count, 0);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_compactor_run_drains_a_backlog_past_one_batch() {
    let db = TestDatabase::create().await;
    let q = JobQueue::new(db.meta.pool().clone(), QueueConfig::default());
    let scope = workspace(&db, "backlog").await;
    let jobs: Vec<NewJob> = (0..1_201).map(|n| job(&format!("old-{n}"))).collect();
    for chunk in jobs.chunks(200) {
        q.enqueue(&scope, chunk).await.unwrap();
    }
    let finish = |status: &'static str, ago: &'static str| {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE jobs SET status = '{status}', finished_at = now() - interval '{ago}' \
             WHERE status = 'queued'"
        )))
    };
    finish("succeeded", "2 hours")
        .execute(db.meta.pool())
        .await
        .unwrap();
    let hour = std::time::Duration::from_secs(3_600);

    // A spent budget still makes one pass, and reports what it left.
    assert_eq!(
        q.compact_backlog(hour, std::time::Duration::ZERO)
            .await
            .unwrap(),
        500
    );
    assert_eq!(
        orrery_core::metrics::metrics()
            .queue_compaction_backlog
            .get(),
        701
    );

    assert_eq!(
        q.compact_backlog(hour, std::time::Duration::from_secs(60))
            .await
            .unwrap(),
        701
    );
    assert_eq!(
        orrery_core::metrics::metrics()
            .queue_compaction_backlog
            .get(),
        0
    );

    // Jobs inside the horizon stay.
    let recent = q.enqueue(&scope, &[job("recent")]).await.unwrap();
    finish("cancelled", "1 minute")
        .execute(db.meta.pool())
        .await
        .unwrap();
    assert_eq!(
        q.compact_backlog(hour, std::time::Duration::from_secs(60))
            .await
            .unwrap(),
        0
    );
    assert!(q.get(&scope, recent[0].id).await.unwrap().is_some());
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn compaction_and_duplicate_enqueue_never_reexecute_or_lose_identity() {
    let db = TestDatabase::create().await;
    let q = JobQueue::new(db.meta.pool().clone(), QueueConfig::default());
    let scope = workspace(&db, "concurrent").await;
    let requests: Vec<_> = (0..32).map(|i| job(&format!("job-{i}"))).collect();
    let first = q.enqueue(&scope, &requests).await.unwrap();
    for enqueued in &first {
        q.cancel(&scope, enqueued.id).await.unwrap();
    }
    let before = Timestamp::parse("2100-01-01T00:00:00Z").unwrap();
    let (pruned, duplicate, second_sweep) = tokio::join!(
        q.compact_before(before, 500),
        q.enqueue(&scope, &requests),
        q.compact_before(before, 500),
    );
    assert_eq!(pruned.unwrap() + second_sweep.unwrap(), 32);
    for (old, new) in first.iter().zip(duplicate.unwrap()) {
        assert_eq!(old.id, new.id);
        assert!(!new.created);
        assert!(q.get(&scope, new.id).await.unwrap().is_none());
    }
    // Repeated passes leave the receipt population stable.
    assert_eq!(q.compact_before(before, 500).await.unwrap(), 0);
    let counts: (i64, i64) =
        sqlx::query_as("SELECT (SELECT count(*) FROM jobs), (SELECT count(*) FROM job_receipts)")
            .fetch_one(db.meta.pool())
            .await
            .unwrap();
    assert_eq!(counts, (0, 32));
    db.drop().await;
}
