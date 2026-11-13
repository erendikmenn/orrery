//! A lease's life after the lease: heartbeats, completion and failure
//! (fenced by holder and attempt), and what users and the reaper do to
//! jobs: cancel, retry, requeue expired leases.
//!
//! An attempt is consumed only by the job's own failure (ADR 0039): a
//! lease that ends because orrery could not answer ([`JobQueue::requeue`],
//! or an expiry under a Postgres restart) counts in `requeues` instead and
//! backs off up to [`orrery_core::job::REQUEUE_CAP`], until the job is older
//! than [`crate::QueueConfig::max_job_age`]. `attempts`, the lease epoch,
//! still grows with every lease, so fencing never repeats a number.
//!
//! Whenever a lease ends with its rate-limit reservation unused (no LLM
//! call took it), the reservation goes back to the buckets in the same
//! transaction.

use std::collections::HashMap;
use std::time::Duration;

use orrery_core::ids::{JobId, RunId, TraceId, WorkspaceScope};
use orrery_core::job::{JobKind, JobStatus, random_jitter, requeue_delay, retry_delay};
use orrery_core::metrics::{JobOutcomeLabels, metrics};
use orrery_core::time::Timestamp;
use serde_json::Value;
use sqlx::{PgConnection, Postgres, Transaction};
use uuid::Uuid;

use crate::JobQueue;
use crate::buckets;
use crate::error::QueueError;
use crate::model::{Failure, Fence, Job, JobRow, MAX_ERROR_LEN, Requeue};

/// The largest result a job keeps, as JSON text.
pub const MAX_RESULT_BYTES: usize = 64 * 1024;

/// Ends `tx` with `result`: commits a success, and rolls a refusal back
/// before returning it. Dropping a transaction only queues its rollback,
/// which the pool sends later from a task of its own, so without this a
/// caller could see the refusal while the row locks it took still hold:
/// a compactor would skip that job, a worker would wait for it.
pub(crate) async fn settle<T>(
    tx: Transaction<'_, Postgres>,
    result: Result<T, QueueError>,
) -> Result<T, QueueError> {
    match result {
        Ok(value) => {
            tx.commit().await?;
            Ok(value)
        }
        Err(error) => {
            // A rollback that fails leaves the connection to the pool,
            // which closes it; the refusal is what the caller needs.
            let _ = tx.rollback().await;
            Err(error)
        }
    }
}

/// The lease state of a locked job row.
#[derive(sqlx::FromRow)]
struct JobLock {
    status: String,
    attempts: i32,
    requeues: i32,
    max_attempts: i32,
    /// Whether the job is older than the queue's `max_job_age`.
    too_old: bool,
    locked_by: Option<String>,
    locked_until: Option<chrono::DateTime<chrono::Utc>>,
    lease_reserved: bool,
    rate_limit_keys: Vec<String>,
    estimated_units: i32,
}

impl JobLock {
    fn status(&self) -> Result<JobStatus, QueueError> {
        JobStatus::parse(&self.status).ok_or(QueueError::Corrupt("an unknown status"))
    }

    fn holds(&self, fence: &Fence, now: Timestamp) -> bool {
        self.status == "leased"
            && self
                .locked_until
                .is_some_and(|until| until > now.to_datetime())
            && self.locked_by.as_deref() == Some(fence.holder.as_str())
            && u32::try_from(self.attempts).ok() == Some(fence.attempt)
    }
}

/// An expired lease, as the reaper reads it.
#[derive(sqlx::FromRow)]
struct Expired {
    id: Uuid,
    attempts: i32,
    requeues: i32,
    max_attempts: i32,
    lease_reserved: bool,
    rate_limit_keys: Vec<String>,
    estimated_units: i32,
    /// Renewed before Postgres last started: orrery could not answer.
    orrery_side: bool,
    too_old: bool,
}

/// What the reaper does with each expired lease, in its order.
struct Decided {
    retry: Vec<bool>,
    uncharged: Vec<bool>,
    delays: Vec<f64>,
    errors: Vec<&'static str>,
}

/// Decides each expired lease: an orrery-side one is requeued uncharged
/// unless the job is too old; any other consumes its attempt (ADR 0039).
fn decide(expired: &[Expired]) -> Decided {
    let retry: Vec<bool> = expired
        .iter()
        .map(|job| {
            if job.orrery_side {
                !job.too_old
            } else {
                job.attempts.saturating_sub(job.requeues) < job.max_attempts
            }
        })
        .collect();
    let uncharged: Vec<bool> = expired.iter().map(|job| job.orrery_side).collect();
    let delays: Vec<f64> = expired
        .iter()
        .map(|job| {
            let delay = if job.orrery_side {
                requeue_delay(
                    u32::try_from(job.requeues).unwrap_or(0).saturating_add(1),
                    None,
                    random_jitter(),
                )
            } else {
                retry_delay(
                    u32::try_from(job.attempts.saturating_sub(job.requeues)).unwrap_or(1),
                    None,
                    random_jitter(),
                )
            };
            delay.as_secs_f64()
        })
        .collect();
    let errors: Vec<&str> = expired
        .iter()
        .map(|job| match (job.orrery_side, job.too_old) {
            (true, true) => TOO_OLD,
            (true, false) => "the lease expired while orrery could not answer (Postgres restarted)",
            (false, _) => "the lease expired before the job finished",
        })
        .collect();
    Decided {
        retry,
        uncharged,
        delays,
        errors,
    }
}

/// Counts a job's outcome.
pub fn record_outcome(kind: &'static str, outcome: &'static str) {
    record_outcomes(kind, outcome, 1);
}

/// Counts a committed batch without work proportional to its job count.
pub fn record_outcomes(kind: &'static str, outcome: &'static str, count: u64) {
    metrics()
        .queue_job_outcomes
        .get_or_create(&JobOutcomeLabels { kind, outcome })
        .inc_by(count);
}

/// Locks job `id` (of `workspace`, when scoped); `max_age`, when given,
/// decides [`JobLock::too_old`].
async fn lock(
    conn: &mut PgConnection,
    id: Uuid,
    workspace: Option<Uuid>,
    max_age: Option<Duration>,
) -> Result<JobLock, QueueError> {
    let row: Option<JobLock> = sqlx::query_as(
        "SELECT status, attempts, requeues, max_attempts, locked_by, locked_until, \
             lease_reserved, rate_limit_keys, estimated_units, \
             coalesce(created_at < now() - make_interval(secs => $3), false) AS too_old \
         FROM jobs WHERE id = $1 AND ($2::uuid IS NULL OR workspace_id = $2) FOR UPDATE",
    )
    .bind(id)
    .bind(workspace)
    .bind(max_age.map(|age| age.as_secs_f64()))
    .fetch_optional(&mut *conn)
    .await?;
    row.ok_or(QueueError::NotFound)
}

/// What a requeue that would outlive the job's age deadline says.
const TOO_OLD: &str = "the job passed its age deadline while orrery could not answer";

/// Gives a lease's unused reservation back to its buckets.
async fn release_reservation(conn: &mut PgConnection, job: &JobLock) -> Result<(), QueueError> {
    if !job.lease_reserved || job.rate_limit_keys.is_empty() {
        return Ok(());
    }
    let mut locked = buckets::lock(conn, &job.rate_limit_keys).await?;
    let now = db_now(conn).await?;
    let units = u32::try_from(job.estimated_units).unwrap_or(0);
    buckets::adjust_all(
        &mut locked,
        &job.rate_limit_keys,
        None,
        |unit| buckets::amount(unit, units),
        now,
    );
    buckets::store(conn, &locked).await
}

async fn db_now(conn: &mut PgConnection) -> Result<Timestamp, QueueError> {
    let now: chrono::DateTime<chrono::Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(&mut *conn)
        .await?;
    Ok(Timestamp::from_micros(now.timestamp_micros()))
}

/// An error message cut to [`MAX_ERROR_LEN`] bytes on a character boundary.
fn cut(error: &str) -> String {
    let mut end = error.len().min(MAX_ERROR_LEN);
    while !error.is_char_boundary(end) {
        end -= 1;
    }
    error
        .get(..end)
        .unwrap_or_default()
        .replace('\0', "\u{fffd}")
}

/// Extends the lease of `fence` by `extend` from now, in the caller's
/// transaction.
async fn extend_lease(
    conn: &mut PgConnection,
    fence: &Fence,
    extend: Duration,
) -> Result<Timestamp, QueueError> {
    let job = lock(&mut *conn, fence.job_id.as_uuid(), None, None).await?;
    // Check after obtaining the row lock: time spent waiting for a
    // previous holder must not extend an already expired lease.
    if !job.holds(fence, db_now(&mut *conn).await?) {
        return Err(QueueError::LeaseLost);
    }
    let until: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
        "UPDATE jobs SET locked_until = clock_timestamp() + make_interval(secs => $2), \
             renewed_at = clock_timestamp(), updated_at = clock_timestamp() \
         WHERE id = $1 RETURNING locked_until",
    )
    .bind(fence.job_id.as_uuid())
    .bind(extend.as_secs_f64())
    .fetch_one(&mut *conn)
    .await?;
    Ok(Timestamp::from_micros(until.timestamp_micros()))
}

impl JobQueue {
    /// Extends the lease of `fence` to `extend` from now.
    pub async fn heartbeat(
        &self,
        fence: &Fence,
        extend: Duration,
    ) -> Result<Timestamp, QueueError> {
        let mut tx = self.pool().begin().await?;
        let result = extend_lease(&mut tx, fence, extend).await;
        settle(tx, result).await
    }

    /// Why a fenced update matched nothing: no such job, or not its lease.
    pub(crate) async fn fence_failure(&self, job: JobId) -> QueueError {
        let exists: Result<Option<i32>, sqlx::Error> =
            sqlx::query_scalar("SELECT 1 FROM jobs WHERE id = $1")
                .bind(job.as_uuid())
                .fetch_optional(self.pool())
                .await;
        match exists {
            Ok(Some(_)) => QueueError::LeaseLost,
            Ok(None) => QueueError::NotFound,
            Err(err) => err.into(),
        }
    }

    /// Locks the lease and all rate-limit buckets that a surrounding
    /// completion/refill transaction may touch, in global key order.
    /// The caller holds its runner lock first. Include the limits of new
    /// target and evaluator jobs; old lease keys are included here even
    /// when a credential was deleted or its limits changed meanwhile.
    pub async fn prepare_completion_with(
        &self,
        conn: &mut PgConnection,
        scope: &WorkspaceScope,
        fence: &Fence,
        limits: &[orrery_core::job::RateLimit],
    ) -> Result<(), QueueError> {
        let job = lock(
            conn,
            fence.job_id.as_uuid(),
            Some(scope.workspace_id().as_uuid()),
            None,
        )
        .await?;
        if !job.holds(fence, db_now(conn).await?) {
            return Err(QueueError::LeaseLost);
        }
        let limits: std::collections::BTreeMap<_, _> = limits
            .iter()
            .map(|limit| (limit.key.clone(), limit.clone()))
            .collect();
        let keys: std::collections::BTreeSet<_> = job
            .rate_limit_keys
            .into_iter()
            .chain(limits.keys().cloned())
            .collect();
        for key in keys {
            if let Some(limit) = limits.get(&key) {
                buckets::configure(
                    conn,
                    scope.workspace_id().as_uuid(),
                    &std::collections::BTreeMap::from([(key, limit.clone())]),
                )
                .await?;
            } else {
                buckets::lock(conn, &[key]).await?;
            }
        }
        Ok(())
    }

    /// Ends the lease of `fence` with the job succeeded and `result`.
    pub async fn complete(&self, fence: &Fence, result: &Value) -> Result<Job, QueueError> {
        let mut tx = self.pool().begin().await?;
        let completed = self.complete_with(&mut tx, fence, result).await;
        let job = settle(tx, completed).await?;
        record_outcome(job.kind.metric_label(), "succeeded");
        Ok(job)
    }

    /// The transactional form of [`Self::complete`]. The caller commits and
    /// records the outcome only after its surrounding operation succeeds.
    pub async fn complete_with(
        &self,
        conn: &mut PgConnection,
        fence: &Fence,
        result: &Value,
    ) -> Result<Job, QueueError> {
        let text = serde_json::to_string(result).map_err(|_| QueueError::Corrupt("result"))?;
        if text.len() > MAX_RESULT_BYTES {
            return Err(orrery_core::error::ValidationError::new(
                "result",
                format!("must be at most {MAX_RESULT_BYTES} bytes of JSON"),
            )
            .into());
        }
        let job = lock(&mut *conn, fence.job_id.as_uuid(), None, None).await?;
        if !job.holds(fence, db_now(conn).await?) {
            return Err(QueueError::LeaseLost);
        }
        release_reservation(&mut *conn, &job).await?;
        let row: JobRow = sqlx::query_as(concat!(
            "UPDATE jobs SET status = 'succeeded', result = $2, locked_by = NULL, \
                 locked_until = NULL, lease_key_sha256 = NULL, lease_reserved = false, \
                 finished_at = now(), updated_at = now() \
             WHERE id = $1 RETURNING ",
            job_columns!()
        ))
        .bind(fence.job_id.as_uuid())
        .bind(result)
        .fetch_one(&mut *conn)
        .await?;
        Job::try_from(row)
    }

    /// Ends the lease of `fence` with a failure: queued again after the
    /// backoff when it is retryable and the job has attempts left, else
    /// failed.
    pub async fn fail(&self, fence: &Fence, failure: &Failure) -> Result<Job, QueueError> {
        let mut tx = self.pool().begin().await?;
        let failed = self.fail_with(&mut tx, fence, failure).await;
        let job = settle(tx, failed).await?;
        record_outcome(
            job.kind.metric_label(),
            if job.status == JobStatus::Queued {
                "retried"
            } else {
                "failed"
            },
        );
        Ok(job)
    }

    /// The transactional form of [`Self::fail`]. The caller commits and
    /// records the outcome only after its surrounding operation succeeds.
    pub async fn fail_with(
        &self,
        conn: &mut PgConnection,
        fence: &Fence,
        failure: &Failure,
    ) -> Result<Job, QueueError> {
        let job = lock(&mut *conn, fence.job_id.as_uuid(), None, None).await?;
        if !job.holds(fence, db_now(conn).await?) {
            return Err(QueueError::LeaseLost);
        }
        release_reservation(&mut *conn, &job).await?;
        let dependency: Option<String> =
            sqlx::query_scalar("SELECT job_dependency_error(j) FROM jobs j WHERE id = $1")
                .bind(fence.job_id.as_uuid())
                .fetch_one(&mut *conn)
                .await?;
        // Only the attempts the job consumed count (ADR 0039).
        let charged = job.attempts.saturating_sub(job.requeues);
        let retry = failure.retryable && charged < job.max_attempts && dependency.is_none();
        let delay = retry_delay(
            u32::try_from(charged).unwrap_or(1),
            failure.retry_after,
            random_jitter(),
        );
        let row: JobRow = sqlx::query_as(concat!(
            "UPDATE jobs SET \
                 status = CASE WHEN $2 THEN 'queued' ELSE 'failed' END, \
                 run_after = CASE WHEN $2 THEN now() + make_interval(secs => $3) ELSE run_after END, \
                 finished_at = CASE WHEN $2 THEN NULL ELSE now() END, \
                 last_error = $4, locked_by = NULL, locked_until = NULL, \
                 lease_key_sha256 = NULL, lease_reserved = false, updated_at = now() \
             WHERE id = $1 RETURNING ",
            job_columns!()
        ))
        .bind(fence.job_id.as_uuid())
        .bind(retry)
        .bind(delay.as_secs_f64())
        .bind(dependency.unwrap_or_else(|| cut(&failure.error)))
        .fetch_one(&mut *conn)
        .await?;
        Job::try_from(row)
    }

    /// Ends the lease of `fence` because orrery could not answer its worker
    /// (ADR 0039): queued again after a backoff that doubles with each such
    /// requeue up to [`orrery_core::job::REQUEUE_CAP`], consuming no attempt;
    /// failed only when a dependency is gone or the job is older than
    /// [`crate::QueueConfig::max_job_age`].
    pub async fn requeue(&self, fence: &Fence, requeue: &Requeue) -> Result<Job, QueueError> {
        let mut tx = self.pool().begin().await?;
        let requeued = self.requeue_with(&mut tx, fence, requeue).await;
        let job = settle(tx, requeued).await?;
        record_outcome(
            job.kind.metric_label(),
            if job.status == JobStatus::Queued {
                "requeued"
            } else {
                "failed"
            },
        );
        Ok(job)
    }

    /// The transactional form of [`Self::requeue`].
    pub async fn requeue_with(
        &self,
        conn: &mut PgConnection,
        fence: &Fence,
        requeue: &Requeue,
    ) -> Result<Job, QueueError> {
        let job = lock(
            &mut *conn,
            fence.job_id.as_uuid(),
            None,
            Some(self.config().max_job_age),
        )
        .await?;
        if !job.holds(fence, db_now(conn).await?) {
            return Err(QueueError::LeaseLost);
        }
        release_reservation(&mut *conn, &job).await?;
        let dependency: Option<String> =
            sqlx::query_scalar("SELECT job_dependency_error(j) FROM jobs j WHERE id = $1")
                .bind(fence.job_id.as_uuid())
                .fetch_one(&mut *conn)
                .await?;
        let again = dependency.is_none() && !job.too_old;
        let requeues = u32::try_from(job.requeues).unwrap_or(0).saturating_add(1);
        let delay = requeue_delay(requeues, requeue.retry_after, random_jitter());
        let error = match (&dependency, job.too_old) {
            (Some(dependency), _) => dependency.clone(),
            (None, true) => TOO_OLD.to_owned(),
            (None, false) => cut(&requeue.error),
        };
        let row: JobRow = sqlx::query_as(concat!(
            "UPDATE jobs SET \
                 status = CASE WHEN $2 THEN 'queued' ELSE 'failed' END, \
                 requeues = requeues + 1, \
                 run_after = CASE WHEN $2 THEN now() + make_interval(secs => $3) ELSE run_after END, \
                 finished_at = CASE WHEN $2 THEN NULL ELSE now() END, \
                 last_error = $4, locked_by = NULL, locked_until = NULL, \
                 lease_key_sha256 = NULL, lease_reserved = false, updated_at = now() \
             WHERE id = $1 RETURNING ",
            job_columns!()
        ))
        .bind(fence.job_id.as_uuid())
        .bind(again)
        .bind(delay.as_secs_f64())
        .bind(error)
        .fetch_one(&mut *conn)
        .await?;
        Job::try_from(row)
    }

    /// Cancels a queued or leased job of the workspace (its lease ends at
    /// once); [`QueueError::Conflict`] for a finished one.
    pub async fn cancel(&self, scope: &WorkspaceScope, id: JobId) -> Result<Job, QueueError> {
        let mut tx = self.pool().begin().await?;
        let cancelled = self.cancel_with(&mut tx, scope, id).await;
        let job = settle(tx, cancelled).await?;
        record_outcome(job.kind.metric_label(), "cancelled");
        Ok(job)
    }

    /// Cancels the queued jobs of the workspace that name a run or trace of
    /// a deletion, and returns the traces those jobs may write (the
    /// evaluator traces of jobs named by the deletion, ADR 0034). Finished
    /// jobs are left alone; leased jobs finish, and the fence refuses
    /// their writes.
    pub async fn cancel_jobs_naming(
        &self,
        scope: &WorkspaceScope,
        trace_ids: &[TraceId],
        run_ids: &[RunId],
    ) -> Result<(u64, Vec<TraceId>), QueueError> {
        let traces: Vec<String> = trace_ids.iter().map(|t| t.as_uuid().to_string()).collect();
        let runs: Vec<String> = run_ids.iter().map(|r| r.as_uuid().to_string()).collect();
        let written: Vec<(String,)> = sqlx::query_as(
            "SELECT DISTINCT grants#>>'{trace,trace_id}' FROM jobs \
             WHERE workspace_id = $1 AND (grants->'traces' ?| $2 OR grants->'runs' ?| $3 \
                 OR grants->'feedback_runs' ?| $3) \
               AND grants#>>'{trace,trace_id}' IS NOT NULL",
        )
        .bind(scope.workspace_id().as_uuid())
        .bind(&traces)
        .bind(&runs)
        .fetch_all(self.pool())
        .await?;
        let cancelled: Vec<(String,)> = sqlx::query_as(
            "UPDATE jobs SET status = 'cancelled', finished_at = now(), updated_at = now() \
             WHERE workspace_id = $1 AND (grants->'traces' ?| $2 OR grants->'runs' ?| $3 \
                 OR grants->'feedback_runs' ?| $3) AND status = 'queued' \
             RETURNING kind",
        )
        .bind(scope.workspace_id().as_uuid())
        .bind(&traces)
        .bind(&runs)
        .fetch_all(self.pool())
        .await?;
        let mut by_kind: std::collections::HashMap<&'static str, u64> = HashMap::new();
        for (kind,) in &cancelled {
            let label = JobKind::new(kind).map_or("other", |kind| kind.metric_label());
            *by_kind.entry(label).or_default() += 1;
        }
        for (label, count) in by_kind {
            record_outcomes(label, "cancelled", count);
        }
        let job_traces = written
            .iter()
            .filter_map(|(text,)| text.parse().ok())
            .map(TraceId::from_uuid)
            .collect();
        Ok((cancelled.len() as u64, job_traces))
    }

    /// Cancels every queued and leased job of the workspace, ending the
    /// leases their job keys depend on (workspace erasure). Returns how
    /// many.
    pub async fn cancel_workspace_jobs(&self, scope: &WorkspaceScope) -> Result<u64, QueueError> {
        let ids: Vec<(uuid::Uuid,)> = sqlx::query_as(
            "SELECT id FROM jobs WHERE workspace_id = $1 AND status IN ('queued', 'leased')",
        )
        .bind(scope.workspace_id().as_uuid())
        .fetch_all(self.pool())
        .await?;
        let mut cancelled = 0_u64;
        for (id,) in ids {
            match self.cancel(scope, JobId::from_uuid(id)).await {
                Ok(_) => cancelled += 1,
                // Finished in the meantime.
                Err(QueueError::Conflict(_)) => {}
                Err(err) => return Err(err),
            }
        }
        Ok(cancelled)
    }

    /// Which of `traces` are the trace of a job of this workspace, whatever
    /// the job's age: its receipt keeps the trace after compaction.
    pub async fn job_traces_among(
        &self,
        scope: &WorkspaceScope,
        traces: &[TraceId],
    ) -> Result<std::collections::HashSet<TraceId>, QueueError> {
        if traces.is_empty() {
            return Ok(std::collections::HashSet::new());
        }
        let ids: Vec<uuid::Uuid> = traces.iter().map(TraceId::as_uuid).collect();
        let rows: Vec<(uuid::Uuid,)> = sqlx::query_as(
            "SELECT trace_id FROM job_receipts WHERE workspace_id = $1 AND trace_id = ANY($2)",
        )
        .bind(scope.workspace_id().as_uuid())
        .bind(&ids)
        .fetch_all(self.pool())
        .await?;
        Ok(rows
            .into_iter()
            .map(|(id,)| TraceId::from_uuid(id))
            .collect())
    }

    /// The transactional form of [`Self::cancel`]. The caller commits and
    /// records the outcome only after its surrounding operation succeeds.
    pub async fn cancel_with(
        &self,
        conn: &mut PgConnection,
        scope: &WorkspaceScope,
        id: JobId,
    ) -> Result<Job, QueueError> {
        let workspace = Some(scope.workspace_id().as_uuid());
        let job = lock(&mut *conn, id.as_uuid(), workspace, None).await?;
        if job.status()?.is_finished() {
            return Err(QueueError::Conflict("the job has finished"));
        }
        release_reservation(&mut *conn, &job).await?;
        let row: JobRow = sqlx::query_as(concat!(
            "UPDATE jobs SET status = 'cancelled', locked_by = NULL, locked_until = NULL, \
                 lease_key_sha256 = NULL, lease_reserved = false, finished_at = now(), \
                 updated_at = now() \
             WHERE id = $1 RETURNING ",
            job_columns!()
        ))
        .bind(id.as_uuid())
        .fetch_one(&mut *conn)
        .await?;
        Job::try_from(row)
    }

    /// Queues a failed or cancelled job of the workspace again now, with
    /// [`crate::QueueConfig::manual_retry_attempts`] more attempts than it
    /// has made; [`QueueError::Conflict`] for any other state.
    pub async fn retry(&self, scope: &WorkspaceScope, id: JobId) -> Result<Job, QueueError> {
        let mut tx = self.pool().begin().await?;
        let retried = self.retry_with(&mut tx, scope, id).await;
        settle(tx, retried).await
    }

    /// The transactional form of [`Self::retry`]. The caller commits and
    /// records the outcome only after its surrounding operation succeeds.
    pub async fn retry_with(
        &self,
        conn: &mut PgConnection,
        scope: &WorkspaceScope,
        id: JobId,
    ) -> Result<Job, QueueError> {
        let workspace = Some(scope.workspace_id().as_uuid());
        let job = match lock(&mut *conn, id.as_uuid(), workspace, None).await {
            Err(QueueError::NotFound) => {
                let receipt: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM job_receipts WHERE job_id = $1 AND workspace_id = $2 AND compacted)",
                ).bind(id.as_uuid()).bind(workspace).fetch_one(&mut *conn).await?;
                return Err(if receipt {
                    QueueError::Conflict("job detail has been compacted")
                } else {
                    QueueError::NotFound
                });
            }
            result => result?,
        };
        if !matches!(job.status()?, JobStatus::Failed | JobStatus::Cancelled) {
            return Err(QueueError::Conflict(
                "only a failed or cancelled job can be retried",
            ));
        }
        let dependency: Option<String> =
            sqlx::query_scalar("SELECT job_dependency_error(j) FROM jobs j WHERE id = $1")
                .bind(id.as_uuid())
                .fetch_one(&mut *conn)
                .await?;
        if dependency.is_some() {
            return Err(QueueError::Conflict(
                "a job with a deleted dependency cannot be retried",
            ));
        }
        let more = i32::try_from(self.inner.config.manual_retry_attempts).unwrap_or(1);
        let row: JobRow = sqlx::query_as(concat!(
            "UPDATE jobs SET status = 'queued', run_after = now(), \
                 max_attempts = attempts - requeues + $2, result = NULL, finished_at = NULL, \
                 updated_at = now() \
             WHERE id = $1 RETURNING ",
            job_columns!()
        ))
        .bind(id.as_uuid())
        .bind(more.max(1))
        .fetch_one(&mut *conn)
        .await?;
        Job::try_from(row)
    }

    /// Requeues up to [`crate::QueueConfig::reap_batch`] jobs whose lease
    /// expired (after the backoff of their attempt), or fails those
    /// without attempts left; returns how many it handled. Safe to run in
    /// every process at once (expired rows are taken with `SKIP LOCKED`).
    ///
    /// A lease last taken or extended before Postgres last started expired
    /// because orrery could not answer its heartbeats (ADR 0039): it is
    /// requeued like [`Self::requeue`], consuming no attempt, unless the job
    /// is past [`crate::QueueConfig::max_job_age`].
    pub async fn reap(&self) -> Result<usize, QueueError> {
        let mut tx = self.pool().begin().await?;
        let expired: Vec<Expired> = sqlx::query_as(
            "SELECT id, attempts, requeues, max_attempts, lease_reserved, rate_limit_keys, \
                 estimated_units, \
                 coalesce(renewed_at < pg_postmaster_start_time(), false) AS orrery_side, \
                 created_at < now() - make_interval(secs => $2) AS too_old \
             FROM jobs WHERE status = 'leased' AND locked_until < now() \
             ORDER BY locked_until LIMIT $1 FOR UPDATE SKIP LOCKED",
        )
        .bind(i64::from(self.inner.config.reap_batch))
        .bind(self.inner.config.max_job_age.as_secs_f64())
        .fetch_all(&mut *tx)
        .await?;
        if expired.is_empty() {
            tx.rollback().await?;
            return Ok(0);
        }
        // All affected jobs are locked already. Lock the union of their
        // buckets before refunding any job, so several refunds cannot
        // acquire overlapping bucket sets in contradictory orders.
        let ids: Vec<Uuid> = expired.iter().map(|job| job.id).collect();
        let _: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM (SELECT key FROM rate_limit_buckets \
             WHERE key IN (SELECT unnest(rate_limit_keys) FROM jobs \
                 WHERE id = ANY($1) AND lease_reserved) ORDER BY key FOR UPDATE) locked",
        )
        .bind(&ids)
        .fetch_one(&mut *tx)
        .await?;
        for job in expired.iter().filter(|job| job.lease_reserved) {
            let locked = JobLock {
                status: "leased".to_owned(),
                attempts: job.attempts,
                requeues: job.requeues,
                max_attempts: job.max_attempts,
                too_old: job.too_old,
                locked_by: None,
                locked_until: None,
                lease_reserved: true,
                rate_limit_keys: job.rate_limit_keys.clone(),
                estimated_units: job.estimated_units,
            };
            release_reservation(&mut tx, &locked).await?;
        }
        let Decided {
            retry,
            uncharged,
            delays,
            errors,
        } = decide(&expired);
        let outcomes: Vec<(String, String, bool)> = sqlx::query_as(
            "UPDATE jobs j SET \
                 status = CASE WHEN u.retry AND job_dependency_error(j) IS NULL THEN 'queued' ELSE 'failed' END, \
                 requeues = j.requeues + CASE WHEN u.uncharged THEN 1 ELSE 0 END, \
                 run_after = CASE WHEN u.retry AND job_dependency_error(j) IS NULL THEN now() + make_interval(secs => u.delay) \
                                  ELSE j.run_after END, \
                 finished_at = CASE WHEN u.retry AND job_dependency_error(j) IS NULL THEN NULL ELSE now() END, \
                 last_error = coalesce(job_dependency_error(j), u.error), \
                 locked_by = NULL, locked_until = NULL, lease_key_sha256 = NULL, \
                 lease_reserved = false, updated_at = now() \
             FROM unnest($1::uuid[], $2::bool[], $3::float8[], $4::bool[], $5::text[]) \
                 AS u(id, retry, delay, uncharged, error) \
             WHERE j.id = u.id RETURNING j.kind, j.status, u.uncharged",
        )
        .bind(&ids)
        .bind(&retry)
        .bind(&delays)
        .bind(&uncharged)
        .bind(&errors)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        for (kind, status, uncharged) in outcomes {
            let kind = JobKind::new(&kind).map_or("other", |kind| kind.metric_label());
            record_outcome(
                kind,
                match (status == "queued", uncharged) {
                    (true, true) => "requeued",
                    (true, false) => "expired",
                    (false, _) => "failed",
                },
            );
        }
        Ok(expired.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lease_is_no_longer_held_at_the_instant_it_ends() {
        let end = Timestamp::from_micros(1_000_000);
        let lock = JobLock {
            status: "leased".to_owned(),
            attempts: 1,
            requeues: 0,
            max_attempts: 3,
            too_old: false,
            locked_by: Some("token/w".to_owned()),
            locked_until: Some(end.to_datetime()),
            lease_reserved: true,
            rate_limit_keys: Vec::new(),
            estimated_units: 1,
        };
        let fence = Fence {
            job_id: JobId::new_v7(),
            holder: crate::model::Holder::new("token", "w").unwrap(),
            attempt: 1,
        };
        assert!(lock.holds(&fence, Timestamp::from_micros(999_999)));
        assert!(!lock.holds(&fence, end));
    }

    #[test]
    fn errors_are_cut_on_a_character_boundary() {
        assert_eq!(cut("short"), "short");
        let long = "é".repeat(MAX_ERROR_LEN);
        let kept = cut(&long);
        assert!(kept.len() <= MAX_ERROR_LEN);
        assert!(kept.chars().all(|c| c == 'é'));
        assert_eq!(cut("a\0b"), "a\u{fffd}b");
    }

    #[test]
    fn errors_past_the_limit_end_on_the_last_whole_character() {
        // One byte, then two-byte characters: the limit falls inside one.
        let long = format!("a{}", "é".repeat(MAX_ERROR_LEN));
        let (kept, received) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = kept.send(cut(&long));
        });
        let kept = received
            .recv_timeout(Duration::from_secs(30))
            .expect("cutting an error ends");
        assert_eq!(kept.len(), MAX_ERROR_LEN - 1);
        assert!(kept.starts_with('a'));
        assert!(kept.chars().skip(1).all(|c| c == 'é'));
    }
}
