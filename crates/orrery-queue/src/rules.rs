//! The jobs of evaluator rules
//! (`docs/adr/0016-evaluator-revisions-rules-and-the-rule-scheduler.md`):
//! cancelling a deleted rule's queued jobs, the queue depth a backfill
//! holds back on, and a rule's job statistics.

use chrono::{DateTime, Utc};
use orrery_core::ids::{RuleId, WorkspaceScope};
use orrery_core::job::{JobKind, JobStatus, Priority};
use orrery_core::metrics::{JobOutcomeLabels, metrics};
use orrery_core::time::Timestamp;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::JobQueue;
use crate::error::QueueError;

/// A rule's jobs by status, and its latest failure.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RuleJobStats {
    /// Queued jobs.
    pub queued: u64,
    /// Leased jobs.
    pub leased: u64,
    /// Succeeded jobs.
    pub succeeded: u64,
    /// Failed jobs.
    pub failed: u64,
    /// Cancelled jobs.
    pub cancelled: u64,
    /// Queued jobs of backfill priority.
    pub queued_backfill: u64,
    /// The error of its latest failed job.
    pub last_error: Option<String>,
    /// When that job failed.
    pub last_error_at: Option<Timestamp>,
}

fn count(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

/// Cancels the queued jobs of `rules` (of the workspace of `scope`) within
/// the caller's transaction, which deletes them next; leased jobs finish.
/// How many it cancelled.
pub async fn cancel_rule_jobs_with(
    conn: &mut PgConnection,
    scope: &WorkspaceScope,
    rules: &[RuleId],
) -> Result<u64, QueueError> {
    if rules.is_empty() {
        return Ok(0);
    }
    let ids: Vec<Uuid> = rules.iter().map(RuleId::as_uuid).collect();
    let kinds: Vec<String> = sqlx::query_scalar(
        "UPDATE jobs SET status = 'cancelled', finished_at = now(), updated_at = now() \
         WHERE workspace_id = $1 AND rule_id = ANY($2) AND status = 'queued' \
         RETURNING kind",
    )
    .bind(scope.workspace_id().as_uuid())
    .bind(&ids)
    .fetch_all(&mut *conn)
    .await?;
    for kind in &kinds {
        let kind = JobKind::new(kind).map_or("other", |kind| kind.metric_label());
        metrics()
            .queue_job_outcomes
            .get_or_create(&JobOutcomeLabels {
                kind,
                outcome: "cancelled",
            })
            .inc();
    }
    Ok(u64::try_from(kinds.len()).unwrap_or(u64::MAX))
}

/// A rule's job counts by status and priority (`$1` workspace, `$2` rule):
/// its live jobs and its compacted receipts, in one statement, so a job
/// compacted meanwhile counts once. The receipts branch reads only
/// `job_receipts_rule_stats_idx` and the jobs branch only
/// `jobs_rule_status_idx`; the `job_audit` view cannot, since its branches'
/// column types differ and Postgres then reads every column of each.
pub(crate) const RULE_COUNTS: &str = "SELECT status, priority, count(*) FROM (\
     SELECT status, priority FROM jobs WHERE workspace_id = $1 AND rule_id = $2 \
     UNION ALL SELECT status, priority FROM job_receipts \
     WHERE workspace_id = $1 AND origin_rule_id = $2 AND compacted) AS audit \
     GROUP BY status, priority";

impl JobQueue {
    /// The queued jobs of rule `rule_id` with priority `priority`.
    pub async fn queued_rule_jobs(
        &self,
        scope: &WorkspaceScope,
        rule_id: RuleId,
        priority: Priority,
    ) -> Result<u64, QueueError> {
        let queued: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM jobs \
             WHERE workspace_id = $1 AND rule_id = $2 AND status = 'queued' AND priority = $3",
        )
        .bind(scope.workspace_id().as_uuid())
        .bind(rule_id.as_uuid())
        .bind(priority.as_i16())
        .fetch_one(self.pool())
        .await?;
        Ok(count(queued))
    }

    /// The job statistics of rule `rule_id`: counts by status, of live
    /// jobs and compacted receipts (each branch from its index alone), and
    /// its latest failure among the live jobs.
    pub async fn rule_stats(
        &self,
        scope: &WorkspaceScope,
        rule_id: RuleId,
    ) -> Result<RuleJobStats, QueueError> {
        let rows: Vec<(String, i16, i64)> = sqlx::query_as(RULE_COUNTS)
            .bind(scope.workspace_id().as_uuid())
            .bind(rule_id.as_uuid())
            .fetch_all(self.pool())
            .await?;
        let mut stats = RuleJobStats::default();
        for (status, priority, n) in rows {
            let n = count(n);
            match JobStatus::parse(&status) {
                Some(JobStatus::Queued) => {
                    stats.queued += n;
                    if priority == Priority::Backfill.as_i16() {
                        stats.queued_backfill += n;
                    }
                }
                Some(JobStatus::Leased) => stats.leased += n,
                Some(JobStatus::Succeeded) => stats.succeeded += n,
                Some(JobStatus::Failed) => stats.failed += n,
                Some(JobStatus::Cancelled) => stats.cancelled += n,
                None => return Err(QueueError::Corrupt("an unknown status")),
            }
        }
        let last: Option<(Option<String>, Option<DateTime<Utc>>)> = sqlx::query_as(
            "SELECT last_error, finished_at FROM jobs \
             WHERE workspace_id = $1 AND rule_id = $2 AND status = 'failed' \
             ORDER BY finished_at DESC LIMIT 1",
        )
        .bind(scope.workspace_id().as_uuid())
        .bind(rule_id.as_uuid())
        .fetch_optional(self.pool())
        .await?;
        if let Some((error, at)) = last {
            stats.last_error = error;
            stats.last_error_at = at.map(|at| Timestamp::from_micros(at.timestamp_micros()));
        }
        Ok(stats)
    }
}
