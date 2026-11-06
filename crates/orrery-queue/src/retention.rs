//! Terminal detail compaction. Receipts preserve lifetime deduplication (ADR 0023).
use std::time::Duration;

use chrono::{DateTime, Utc};
use orrery_core::time::Timestamp;
use uuid::Uuid;

use crate::{JobQueue, QueueError};

impl JobQueue {
    /// Compacts one bounded batch, with a cutoff derived from Postgres time.
    pub async fn compact(&self, retention: Duration, limit: u32) -> Result<u64, QueueError> {
        let before: DateTime<Utc> =
            sqlx::query_scalar("SELECT clock_timestamp() - make_interval(secs => $1)")
                .bind(retention.as_secs_f64())
                .fetch_one(self.pool())
                .await?;
        self.compact_before(Timestamp::from_micros(before.timestamp_micros()), limit)
            .await
    }

    /// Compacts terminal detail strictly before `before`. Explicit cutoff permits
    /// boundary verification without replacing the database's lease clock.
    pub async fn compact_before(&self, before: Timestamp, limit: u32) -> Result<u64, QueueError> {
        let candidates: Vec<(Uuid, Uuid, Option<Uuid>)> = sqlx::query_as(
            "SELECT j.id, j.workspace_id, j.origin_experiment_id FROM jobs j \
             WHERE status IN ('succeeded', 'failed', 'cancelled') AND finished_at < $1 \
             AND NOT EXISTS (SELECT 1 FROM experiment_runners r WHERE r.workspace_id = j.workspace_id \
                 AND r.project_id = j.origin_experiment_id AND r.state = 'running') \
             ORDER BY finished_at, id LIMIT $2",
        )
        .bind(before.to_datetime())
        .bind(i64::from(limit.min(500)))
        .fetch_all(self.pool())
        .await?;
        let mut compacted = 0;
        for (id, workspace, experiment) in candidates {
            let mut tx = self.pool().begin().await?;
            // Runner first, then job, matching completion/retry. Recheck after
            // acquiring the lock: candidate selection is not the linearization.
            let state: Option<String> = sqlx::query_scalar(
                "SELECT state FROM experiment_runners WHERE workspace_id = $1 \
                 AND project_id = $2 FOR SHARE",
            )
            .bind(workspace)
            .bind(experiment)
            .fetch_optional(&mut *tx)
            .await?;
            if state.as_deref() == Some("running") {
                continue;
            }
            let locked: Option<Uuid> = sqlx::query_scalar(
                "SELECT id FROM jobs WHERE id = $1 AND finished_at < $2 \
                 AND status IN ('succeeded', 'failed', 'cancelled') FOR UPDATE SKIP LOCKED",
            )
            .bind(id)
            .bind(before.to_datetime())
            .fetch_optional(&mut *tx)
            .await?;
            if locked.is_none() {
                continue;
            }
            sqlx::query(
                "UPDATE job_receipts r SET compacted = true, kind = j.kind, status = j.status, \
                 priority = j.priority, runner_owned = j.runner_owned, origin_rule_id = j.origin_rule_id, \
                 origin_experiment_id = j.origin_experiment_id, prompt_tokens = j.prompt_tokens, \
                 completion_tokens = j.completion_tokens, llm_calls = j.llm_calls, \
                 created_at = j.created_at, finished_at = j.finished_at FROM jobs j \
                 WHERE j.id = $1 AND r.job_id = j.id",
            )
            .bind(id)
            .execute(&mut *tx)
            .await?;
            let deleted = sqlx::query("DELETE FROM jobs WHERE id = $1")
                .bind(id)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            compacted += deleted.rows_affected();
        }
        Ok(compacted)
    }
}
