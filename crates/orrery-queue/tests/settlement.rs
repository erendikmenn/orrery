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
    let access = q
        .job_access(&leased.key, Some("token"))
        .await
        .unwrap()
        .unwrap();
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

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn settlement_and_completion_lock_jobs_before_buckets() {
    let (db, q, reservation, key) = setup().await;
    // Completion/refill already owns the job and next needs its buckets.
    let mut completion = db.meta.pool().begin().await.unwrap();
    let blocker: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *completion)
        .await
        .unwrap();
    sqlx::query("SELECT id FROM jobs WHERE id = $1 FOR UPDATE")
        .bind(reservation.job_id.as_uuid())
        .execute(&mut *completion)
        .await
        .unwrap();
    let settle = tokio::spawn(async move {
        q.finish_call(
            &reservation,
            CallUsage::Reported {
                prompt_tokens: 20,
                completion_tokens: 5,
            },
        )
        .await
    });
    wait_for_waiter(&db, blocker).await;
    sqlx::query("SAVEPOINT lock_order_probe")
        .execute(&mut *completion)
        .await
        .unwrap();
    let ordered =
        sqlx::query("SELECT key FROM rate_limit_buckets WHERE key = $1 FOR UPDATE NOWAIT")
            .bind(&key)
            .execute(&mut *completion)
            .await;
    if ordered.is_err() {
        sqlx::query("ROLLBACK TO SAVEPOINT lock_order_probe")
            .execute(&mut *completion)
            .await
            .unwrap();
    }
    // On the old order settlement holds this bucket while waiting for
    // our job, so this real lock acquisition forces a Postgres deadlock.
    let acquired = sqlx::query("SELECT key FROM rate_limit_buckets WHERE key = $1 FOR UPDATE")
        .bind(&key)
        .execute(&mut *completion)
        .await;
    completion.rollback().await.unwrap();
    let settled = settle.await.unwrap();
    db.drop().await;
    assert!(
        ordered.is_ok(),
        "settlement held buckets while waiting for the job: {ordered:?}"
    );
    assert!(acquired.is_ok(), "completion deadlocked: {acquired:?}");
    assert!(settled.is_ok(), "settlement deadlocked: {settled:?}");
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn settlement_retries_only_definitely_aborted_transactions() {
    let (db, q, reservation, _) = setup().await;
    // Sequences survive transaction rollback, making exactly one
    // serialization failure deterministic, after the bucket correction.
    sqlx::raw_sql(
        "CREATE SEQUENCE settlement_failure;
        CREATE FUNCTION fail_first_settlement() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN
            IF NEW.llm_calls > OLD.llm_calls AND nextval('settlement_failure') = 1 THEN
                RAISE EXCEPTION USING ERRCODE = '40001', MESSAGE = 'injected serialization failure';
            END IF;
            RETURN NEW;
        END $$;
        CREATE TRIGGER fail_first_settlement BEFORE UPDATE ON jobs
            FOR EACH ROW EXECUTE FUNCTION fail_first_settlement();",
    )
    .execute(db.meta.pool())
    .await
    .unwrap();
    let settled = q
        .finish_call(
            &reservation,
            CallUsage::Reported {
                prompt_tokens: 20,
                completion_tokens: 5,
            },
        )
        .await;
    let totals: (i64, i64, i32) = sqlx::query_as(
        "SELECT prompt_tokens, completion_tokens, llm_calls FROM jobs WHERE id = $1",
    )
    .bind(reservation.job_id.as_uuid())
    .fetch_one(db.meta.pool())
    .await
    .unwrap();
    db.drop().await;
    assert!(settled.is_ok(), "aborted settlement was lost: {settled:?}");
    assert_eq!(totals, (20, 5, 1));
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn settlement_pauses_longer_before_each_retry() {
    let (db, q, reservation, _) = setup().await;
    // Each attempt leaves its clock_timestamp in a sequence of its own, which
    // survives the abort. A sleep is a lower bound, so on a busy machine a gap
    // can only grow: the assertions below cannot fail on correct code.
    sqlx::raw_sql(
        "CREATE SEQUENCE settlement_attempts;
        CREATE SEQUENCE settlement_attempt_at_1;
        CREATE SEQUENCE settlement_attempt_at_2;
        CREATE SEQUENCE settlement_attempt_at_3;
        CREATE FUNCTION fail_settlement() RETURNS trigger LANGUAGE plpgsql AS $$
        DECLARE attempt bigint;
        BEGIN
            IF NEW.llm_calls > OLD.llm_calls THEN
                attempt := nextval('settlement_attempts');
                PERFORM setval(('settlement_attempt_at_' || attempt)::regclass,
                               (extract(epoch from clock_timestamp()) * 1000000)::bigint);
                RAISE EXCEPTION USING ERRCODE = '40001', MESSAGE = 'injected settlement failure';
            END IF;
            RETURN NEW;
        END $$;
        CREATE TRIGGER fail_settlement BEFORE UPDATE ON jobs
            FOR EACH ROW EXECUTE FUNCTION fail_settlement();",
    )
    .execute(db.meta.pool())
    .await
    .unwrap();
    let settled = q
        .finish_call(
            &reservation,
            CallUsage::Reported {
                prompt_tokens: 20,
                completion_tokens: 5,
            },
        )
        .await;
    let mut at = Vec::new();
    for n in 1..=3 {
        let micros: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT last_value FROM settlement_attempt_at_{n}"
        )))
        .fetch_one(db.meta.pool())
        .await
        .unwrap();
        at.push(micros);
    }
    db.drop().await;
    assert!(settled.is_err(), "the last abort is returned: {settled:?}");
    assert!(at[1] - at[0] >= 10_000, "first pause too short: {at:?}");
    assert!(at[2] - at[1] >= 20_000, "second pause too short: {at:?}");
}

/// Raises `code` on each settlement's usage update, counting the attempts
/// in sequence `settlement_attempts` (a rollback does not reset it).
async fn fail_settlements(db: &TestDatabase, code: &str) {
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "CREATE SEQUENCE settlement_attempts;
        CREATE FUNCTION fail_settlement() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN
            IF NEW.llm_calls > OLD.llm_calls THEN
                PERFORM nextval('settlement_attempts');
                RAISE EXCEPTION USING ERRCODE = '{code}', MESSAGE = 'injected settlement failure';
            END IF;
            RETURN NEW;
        END $$;
        CREATE TRIGGER fail_settlement BEFORE UPDATE ON jobs
            FOR EACH ROW EXECUTE FUNCTION fail_settlement();"
    )))
    .execute(db.meta.pool())
    .await
    .unwrap();
}

async fn attempts_and_calls(db: &TestDatabase, job: orrery_core::ids::JobId) -> (i64, i32) {
    let attempts: i64 = sqlx::query_scalar("SELECT last_value FROM settlement_attempts")
        .fetch_one(db.meta.pool())
        .await
        .unwrap();
    let calls: i32 = sqlx::query_scalar("SELECT llm_calls FROM jobs WHERE id = $1")
        .bind(job.as_uuid())
        .fetch_one(db.meta.pool())
        .await
        .unwrap();
    (attempts, calls)
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn settlement_stops_after_three_aborted_attempts() {
    let (db, q, reservation, _) = setup().await;
    fail_settlements(&db, "40001").await;
    let job = reservation.job_id;
    // Bounded: an unlimited retry would otherwise run forever.
    let settled = tokio::time::timeout(
        Duration::from_secs(15),
        q.finish_call(
            &reservation,
            CallUsage::Reported {
                prompt_tokens: 20,
                completion_tokens: 5,
            },
        ),
    )
    .await
    .expect("settlement retries are bounded");
    let (attempts, calls) = attempts_and_calls(&db, job).await;
    db.drop().await;
    assert!(settled.is_err(), "{settled:?}");
    assert_eq!(attempts, 3, "one attempt and two retries");
    assert_eq!(calls, 0);
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn settlement_does_not_retry_an_error_postgres_did_not_abort() {
    let (db, q, reservation, _) = setup().await;
    fail_settlements(&db, "P0001").await;
    let job = reservation.job_id;
    let settled = q
        .finish_call(
            &reservation,
            CallUsage::Reported {
                prompt_tokens: 20,
                completion_tokens: 5,
            },
        )
        .await;
    let (attempts, calls) = attempts_and_calls(&db, job).await;
    db.drop().await;
    assert!(settled.is_err(), "{settled:?}");
    assert_eq!(attempts, 1, "no retry of an ambiguous error");
    assert_eq!(calls, 0);
}
