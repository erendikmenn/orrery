//! Queue operations of the experiment runner (ADR 0017). The caller locks
//! its runner row before changing these jobs. Counts exclude rule jobs:
//! they have independent policies and do not keep a runner alive.

use std::collections::HashMap;

use orrery_core::ids::{JobId, ProjectId, WorkspaceScope};
use orrery_core::job::{JobKind, JobStatus};
use orrery_core::runner::{ExperimentJobs, MAX_CONCURRENCY};
use orrery_core::time::Timestamp;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::{JobQueue, QueueError};

/// The experiments' own job counts by kind and status (`$1` workspace, `$2`
/// experiment ids): live jobs and compacted receipts, in one statement, so
/// a job compacted meanwhile counts once. The receipts branch reads only
/// `job_receipts_experiment_stats_idx`; the `job_audit` view cannot, since
/// its branches' column types differ and Postgres then reads every column.
pub(crate) const EXPERIMENT_COUNTS: &str = "SELECT experiment_id, kind, status, count(*) FROM (\
     SELECT experiment_id, kind, status FROM jobs \
     WHERE workspace_id = $1 AND experiment_id = ANY($2) AND runner_owned \
     UNION ALL SELECT origin_experiment_id, kind, status FROM job_receipts \
     WHERE workspace_id = $1 AND origin_experiment_id = ANY($2) AND runner_owned AND compacted) \
     AS audit GROUP BY experiment_id, kind, status";

/// Counts the workspace's experiments' own jobs, in the caller's
/// transaction when counting slots for a refill.
pub async fn experiment_stats_with(
    conn: &mut PgConnection,
    scope: &WorkspaceScope,
    ids: &[ProjectId],
) -> Result<HashMap<ProjectId, ExperimentJobs>, QueueError> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let ids: Vec<Uuid> = ids.iter().map(ProjectId::as_uuid).collect();
    let rows: Vec<(Uuid, String, String, i64)> = sqlx::query_as(EXPERIMENT_COUNTS)
        .bind(scope.workspace_id().as_uuid())
        .bind(&ids)
        .fetch_all(&mut *conn)
        .await?;
    let mut result: HashMap<ProjectId, ExperimentJobs> = HashMap::new();
    for (id, kind, status, count) in rows {
        let totals = result.entry(ProjectId::from_uuid(id)).or_default();
        let counts = match kind.as_str() {
            JobKind::RUN_EXPERIMENT_TARGET => &mut totals.targets,
            JobKind::EVALUATE_RUN => &mut totals.evaluations,
            _ => continue,
        };
        let status = JobStatus::parse(&status).ok_or(QueueError::Corrupt("a job status"))?;
        counts.add(status, u64::try_from(count).unwrap_or(0));
    }
    Ok(result)
}

impl JobQueue {
    /// Counts jobs for a list or comparison without one round trip per
    /// experiment. Experiments without jobs are absent from the map.
    pub async fn experiment_stats(
        &self,
        scope: &WorkspaceScope,
        ids: &[ProjectId],
    ) -> Result<HashMap<ProjectId, ExperimentJobs>, QueueError> {
        let mut conn = self.pool().acquire().await?;
        experiment_stats_with(&mut conn, scope, ids).await
    }

    /// Refuses a retry that would require detail already compacted. Called
    /// under the runner lock, before changing any runner or job state.
    pub async fn ensure_experiment_retryable_with(
        &self,
        conn: &mut PgConnection,
        scope: &WorkspaceScope,
        experiment: ProjectId,
    ) -> Result<(), QueueError> {
        let missing: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM job_receipts WHERE workspace_id = $1 \
             AND origin_experiment_id = $2 AND runner_owned AND compacted AND status = 'failed')",
        )
        .bind(scope.workspace_id().as_uuid())
        .bind(experiment.as_uuid())
        .fetch_one(&mut *conn)
        .await?;
        if missing {
            return Err(QueueError::Conflict(
                "failed experiment detail has been compacted",
            ));
        }
        Ok(())
    }

    /// Retries at most `limit` target failures no later than `through`.
    /// The caller supplies the free slots under its runner lock. Retried
    /// jobs clear `finished_at`, so one request never retries a job twice.
    pub async fn retry_experiment_targets_with(
        &self,
        conn: &mut PgConnection,
        scope: &WorkspaceScope,
        experiment: ProjectId,
        through: Timestamp,
        limit: u32,
    ) -> Result<u64, QueueError> {
        let changed = sqlx::query(
            "UPDATE jobs SET status = 'queued', run_after = now(), \
                 max_attempts = attempts - requeues + $5, result = NULL, finished_at = NULL, updated_at = now() \
             WHERE id IN (SELECT id FROM jobs WHERE workspace_id = $1 AND experiment_id = $2 \
                 AND runner_owned AND kind = 'run_experiment_target' AND status = 'failed' \
                 AND finished_at <= $3 ORDER BY finished_at, id LIMIT $4 FOR UPDATE)",
        )
        .bind(scope.workspace_id().as_uuid())
        .bind(experiment.as_uuid())
        .bind(through.to_datetime())
        .bind(i64::from(limit.min(MAX_CONCURRENCY)))
        .bind(i32::try_from(self.config().manual_retry_attempts).unwrap_or(1).max(1))
        .execute(&mut *conn).await?;
        Ok(changed.rows_affected())
    }

    /// Retries failed direct evaluations. Targets are retried separately
    /// within their concurrency window; rule jobs and cancelled jobs stay
    /// unchanged. No job payloads are loaded into memory.
    pub async fn retry_experiment_evaluations_with(
        &self,
        conn: &mut PgConnection,
        scope: &WorkspaceScope,
        experiment: ProjectId,
    ) -> Result<u64, QueueError> {
        let changed = sqlx::query(
            "UPDATE jobs SET status = 'queued', run_after = now(), \
                 max_attempts = attempts - requeues + $3, result = NULL, finished_at = NULL, updated_at = now() \
             WHERE workspace_id = $1 AND experiment_id = $2 AND runner_owned \
                 AND kind = 'evaluate_run' AND status = 'failed'",
        )
        .bind(scope.workspace_id().as_uuid())
        .bind(experiment.as_uuid())
        .bind(i32::try_from(self.config().manual_retry_attempts).unwrap_or(1).max(1))
        .execute(&mut *conn).await?;
        Ok(changed.rows_affected())
    }

    /// Cancels all queued and leased direct jobs, returning their keys'
    /// unused reservations. Locks all affected jobs before their buckets,
    /// then locks every bucket in global key order. The aggregate queries
    /// keep job and bucket collections out of application memory; the
    /// cancellation walk holds at most 100 ids at a time.
    pub async fn cancel_experiment_with(
        &self,
        conn: &mut PgConnection,
        scope: &WorkspaceScope,
        experiment: ProjectId,
    ) -> Result<u64, QueueError> {
        let _: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM (SELECT id FROM jobs \
             WHERE workspace_id = $1 AND experiment_id = $2 AND runner_owned \
                 AND status IN ('queued', 'leased') ORDER BY id FOR UPDATE) locked",
        )
        .bind(scope.workspace_id().as_uuid())
        .bind(experiment.as_uuid())
        .fetch_one(&mut *conn)
        .await?;
        let _: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM (SELECT key FROM rate_limit_buckets \
             WHERE key IN (SELECT unnest(rate_limit_keys) FROM jobs \
                 WHERE workspace_id = $1 AND experiment_id = $2 AND runner_owned \
                     AND status = 'leased' AND lease_reserved) \
             ORDER BY key FOR UPDATE) locked",
        )
        .bind(scope.workspace_id().as_uuid())
        .bind(experiment.as_uuid())
        .fetch_one(&mut *conn)
        .await?;
        let mut total = 0_u64;
        loop {
            let ids: Vec<Uuid> = sqlx::query_scalar(
                "SELECT id FROM jobs WHERE workspace_id = $1 AND experiment_id = $2 \
                 AND runner_owned AND status IN ('queued', 'leased') ORDER BY id LIMIT 100",
            )
            .bind(scope.workspace_id().as_uuid())
            .bind(experiment.as_uuid())
            .fetch_all(&mut *conn)
            .await?;
            if ids.is_empty() {
                return Ok(total);
            }
            for id in ids {
                self.cancel_with(conn, scope, JobId::from_uuid(id)).await?;
                total += 1;
            }
        }
    }
}
