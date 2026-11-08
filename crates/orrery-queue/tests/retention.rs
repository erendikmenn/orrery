//! Retention against real Postgres; exact cutoffs avoid wall-clock sleeps.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use orrery_core::ids::WorkspaceScope;
use orrery_core::job::JobKind;
use orrery_core::time::Timestamp;
use orrery_meta::testing::TestDatabase;
use orrery_queue::{CompactionOutcome, JobQueue, NewJob, QueueConfig, QueueError};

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

    // A held run compacts nothing and still reports the backlog.
    let held = q.hold_compaction(hour).await;
    assert_eq!(held.outcome, CompactionOutcome::Held);
    assert_eq!((held.compacted, held.backlog), (0, Some(1_201)));

    // A spent budget still makes one pass, and reports what it left.
    let partial = q.compact_backlog(hour, std::time::Duration::ZERO).await;
    assert_eq!(partial.outcome, CompactionOutcome::Partial);
    assert_eq!((partial.compacted, partial.backlog), (500, Some(701)));

    let ok = q
        .compact_backlog(hour, std::time::Duration::from_secs(60))
        .await;
    assert_eq!(ok.outcome, CompactionOutcome::Ok);
    assert_eq!((ok.compacted, ok.backlog), (701, Some(0)));
    assert!(ok.cutoff.is_some() && ok.error.is_none());

    // Jobs inside the horizon stay.
    let recent = q.enqueue(&scope, &[job("recent")]).await.unwrap();
    finish("cancelled", "1 minute")
        .execute(db.meta.pool())
        .await
        .unwrap();
    let ok = q
        .compact_backlog(hour, std::time::Duration::from_secs(60))
        .await;
    assert_eq!(
        (ok.outcome, ok.compacted, ok.backlog),
        (CompactionOutcome::Ok, 0, Some(0))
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

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_locked_row_does_not_end_a_compactor_run() {
    let db = TestDatabase::create().await;
    let q = JobQueue::new(db.meta.pool().clone(), QueueConfig::default());
    let scope = workspace(&db, "locked").await;
    let jobs: Vec<NewJob> = (0..600).map(|n| job(&format!("old-{n}"))).collect();
    for chunk in jobs.chunks(200) {
        q.enqueue(&scope, chunk).await.unwrap();
    }
    sqlx::query("UPDATE jobs SET status = 'succeeded', finished_at = now() - interval '2 hours'")
        .execute(db.meta.pool())
        .await
        .unwrap();
    // Another transaction holds the first candidate of the first pass.
    let mut holder = db.meta.pool().begin().await.unwrap();
    let held: uuid::Uuid =
        sqlx::query_scalar("SELECT id FROM jobs ORDER BY finished_at, id LIMIT 1 FOR UPDATE")
            .fetch_one(&mut *holder)
            .await
            .unwrap();
    let hour = std::time::Duration::from_secs(3_600);
    let budget = std::time::Duration::from_secs(60);

    // The first pass compacts 499 of a full batch and the run goes on; the
    // held row is what it leaves.
    let run = q.compact_backlog(hour, budget).await;
    assert_eq!(
        (run.outcome, run.compacted, run.backlog),
        (CompactionOutcome::Partial, 599, Some(1))
    );
    let left: Vec<uuid::Uuid> = sqlx::query_scalar("SELECT id FROM jobs")
        .fetch_all(db.meta.pool())
        .await
        .unwrap();
    assert_eq!(left, vec![held]);

    holder.rollback().await.unwrap();
    let run = q.compact_backlog(hour, budget).await;
    assert_eq!(
        (run.outcome, run.compacted, run.backlog),
        (CompactionOutcome::Ok, 1, Some(0))
    );
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn compaction_repairs_a_missing_or_misattributed_receipt() {
    let db = TestDatabase::create().await;
    let q = JobQueue::new(db.meta.pool().clone(), QueueConfig::default());
    let scope = workspace(&db, "repair").await;
    let requests = [job("missing"), job("phantom"), job("taken")];
    let jobs = q.enqueue(&scope, &requests).await.unwrap();
    for enqueued in &jobs {
        q.cancel(&scope, enqueued.id).await.unwrap();
    }
    let pool = db.meta.pool();
    // No receipt at all, as an enqueuer older than the receipts could leave.
    sqlx::query("DELETE FROM job_receipts WHERE job_id = $1")
        .bind(jobs[0].id.as_uuid())
        .execute(pool)
        .await
        .unwrap();
    // The key claimed under an id no row has (a duplicate enqueue whose
    // insert the receipt trigger let through but the conflict dropped).
    sqlx::query("UPDATE job_receipts SET job_id = gen_random_uuid() WHERE job_id = $1")
        .bind(jobs[1].id.as_uuid())
        .execute(pool)
        .await
        .unwrap();
    // The job id already names another key's receipt: no receipt of its own
    // can be written, so the row must stay.
    sqlx::query("UPDATE job_receipts SET idempotency_key = 'elsewhere' WHERE job_id = $1")
        .bind(jobs[2].id.as_uuid())
        .execute(pool)
        .await
        .unwrap();
    let before = Timestamp::parse("2100-01-01T00:00:00Z").unwrap();

    assert_eq!(q.compact_before(before, 2).await.unwrap(), 2);
    for enqueued in &jobs[..2] {
        assert!(q.get(&scope, enqueued.id).await.unwrap().is_none());
        assert!(matches!(
            q.retry(&scope, enqueued.id).await,
            Err(QueueError::Conflict(_))
        ));
    }
    let again = q.enqueue(&scope, &requests[..2]).await.unwrap();
    for (old, new) in jobs.iter().zip(&again) {
        assert_eq!(old.id, new.id);
        assert!(!new.created);
    }
    let receipts: (i64, i64) = sqlx::query_as(
        "SELECT count(*), count(*) FILTER (WHERE compacted AND status = 'cancelled') \
         FROM job_receipts WHERE idempotency_key IN ('missing', 'phantom')",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(receipts, (2, 2));

    assert!(matches!(
        q.compact_before(before, 500).await,
        Err(QueueError::Store(_))
    ));
    assert!(q.get(&scope, jobs[2].id).await.unwrap().is_some());
    // A run that fails reports it, with the backlog it left.
    let run = q
        .compact_backlog(
            std::time::Duration::ZERO,
            std::time::Duration::from_secs(60),
        )
        .await;
    assert_eq!(
        (run.outcome, run.compacted, run.backlog),
        (CompactionOutcome::Error, 0, Some(1))
    );
    assert!(matches!(run.error, Some(QueueError::Store(_))));
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_job_that_cannot_be_compacted_does_not_hold_back_the_others() {
    let db = TestDatabase::create().await;
    let q = JobQueue::new(db.meta.pool().clone(), QueueConfig::default());
    let scope = workspace(&db, "stuck").await;
    let jobs = q
        .enqueue(&scope, &[job("stuck"), job("next"), job("last")])
        .await
        .unwrap();
    let pool = db.meta.pool();
    for (enqueued, hours) in jobs.iter().zip([3, 2, 1]) {
        q.cancel(&scope, enqueued.id).await.unwrap();
        sqlx::query(
            "UPDATE jobs SET finished_at = now() - make_interval(hours => $2) WHERE id = $1",
        )
        .bind(enqueued.id.as_uuid())
        .bind(hours)
        .execute(pool)
        .await
        .unwrap();
    }
    // The oldest job, first in every run's order, can never be compacted:
    // its id already names another key's receipt.
    sqlx::query("UPDATE job_receipts SET idempotency_key = 'elsewhere' WHERE job_id = $1")
        .bind(jobs[0].id.as_uuid())
        .execute(pool)
        .await
        .unwrap();
    let budget = std::time::Duration::from_secs(60);

    // The run skips it, compacts the jobs behind it, and still fails.
    let run = q.compact_backlog(std::time::Duration::ZERO, budget).await;
    assert_eq!(
        (run.outcome, run.compacted, run.backlog),
        (CompactionOutcome::Error, 2, Some(1))
    );
    assert!(matches!(run.error, Some(QueueError::Store(_))));
    assert!(q.get(&scope, jobs[0].id).await.unwrap().is_some());
    for enqueued in &jobs[1..] {
        assert!(q.get(&scope, enqueued.id).await.unwrap().is_none());
    }
    // Every later run reports it again.
    let run = q.compact_backlog(std::time::Duration::ZERO, budget).await;
    assert_eq!(
        (run.outcome, run.compacted, run.backlog),
        (CompactionOutcome::Error, 0, Some(1))
    );
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn rule_and_experiment_stats_read_receipts_from_the_index_alone() {
    let db = TestDatabase::create().await;
    let q = JobQueue::new(db.meta.pool().clone(), QueueConfig::default());
    let scope = workspace(&db, "stats").await;
    // Compacted receipts of fifty rules and fifty experiments, vacuumed so
    // that an index-only scan need not visit the table.
    sqlx::query(
        "INSERT INTO job_receipts (workspace_id, idempotency_key, job_id, compacted, kind, \
             status, priority, runner_owned, origin_rule_id, origin_experiment_id, \
             prompt_tokens, completion_tokens, llm_calls, created_at, finished_at) \
         SELECT $1, 'key-' || g, gen_random_uuid(), true, 'evaluate_run', \
             (ARRAY['succeeded', 'failed', 'cancelled'])[g % 3 + 1], (g % 3)::smallint, \
             g % 2 = 0, md5('rule-' || g % 50)::uuid, md5('experiment-' || g % 50)::uuid, \
             1, 1, 1, now(), now() FROM generate_series(1, 5000) AS g",
    )
    .bind(scope.workspace_id().as_uuid())
    .execute(db.meta.pool())
    .await
    .unwrap();
    for table in ["job_receipts", "jobs"] {
        sqlx::query(sqlx::AssertSqlSafe(format!("VACUUM ANALYZE {table}")))
            .execute(db.meta.pool())
            .await
            .unwrap();
    }
    let (rule, experiment): (uuid::Uuid, uuid::Uuid) =
        sqlx::query_as("SELECT md5('rule-7')::uuid, md5('experiment-7')::uuid")
            .fetch_one(db.meta.pool())
            .await
            .unwrap();
    let (rule, experiment) = q
        .explain_stats_reads(scope.workspace_id().as_uuid(), rule, experiment)
        .await;
    for (plan, index) in [
        (&rule, "Index Only Scan using job_receipts_rule_stats_idx"),
        (&rule, "Index Only Scan using jobs_rule_status_idx"),
        (
            &experiment,
            "Index Only Scan using job_receipts_experiment_stats_idx",
        ),
    ] {
        assert!(plan.contains(index), "{index}:\n{plan}");
    }
    db.drop().await;
}
