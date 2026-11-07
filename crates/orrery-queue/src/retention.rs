//! Terminal detail compaction. Receipts preserve lifetime deduplication (ADR 0023).
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use orrery_core::metrics::metrics;
use orrery_core::time::Timestamp;
use uuid::Uuid;

use crate::{JobQueue, QueueError};

/// Jobs one transaction-per-job pass locks and compacts.
const COMPACTION_BATCH: u32 = 500;
/// Where the backlog gauge stops counting, so sampling stays bounded.
const MAX_COUNTED_BACKLOG: i64 = 1_000_000;

/// Which jobs `j` compaction may remove before the cutoff `$1`: terminal,
/// finished strictly before it, and not held by a running experiment
/// runner. The candidate query and the backlog gauge share it, so the
/// gauge never counts a job no pass would take.
macro_rules! eligible {
    () => {
        "j.status IN ('succeeded', 'failed', 'cancelled') AND j.finished_at < $1 \
         AND NOT EXISTS (SELECT 1 FROM experiment_runners r \
             WHERE r.workspace_id = j.workspace_id AND r.project_id = j.origin_experiment_id \
             AND r.state = 'running')"
    };
}

/// What one pass saw and did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Pass {
    /// Candidates the pass selected.
    seen: u64,
    /// Jobs it compacted: the others were locked or pinned meanwhile.
    compacted: u64,
}

impl JobQueue {
    /// The moment `retention` ago, by the database's clock.
    async fn retention_cutoff(&self, retention: Duration) -> Result<Timestamp, QueueError> {
        let before: DateTime<Utc> =
            sqlx::query_scalar("SELECT clock_timestamp() - make_interval(secs => $1)")
                .bind(retention.as_secs_f64())
                .fetch_one(self.pool())
                .await?;
        Ok(Timestamp::from_micros(before.timestamp_micros()))
    }

    /// Compacts batches until the backlog past `retention` is cleared or
    /// `budget` is spent, and records what remains
    /// (`queue_compaction_backlog`). One cutoff holds for the whole run, so
    /// jobs finishing meanwhile cannot keep it going. A pass goes on after
    /// a full batch even when some rows were locked, and stops when it
    /// found fewer candidates than a batch or compacted none of them.
    /// Returns the jobs compacted.
    pub async fn compact_backlog(
        &self,
        retention: Duration,
        budget: Duration,
    ) -> Result<u64, QueueError> {
        let before = self.retention_cutoff(retention).await?;
        let started = Instant::now();
        let mut total = 0_u64;
        loop {
            let pass = self.compact_pass(before, COMPACTION_BATCH).await?;
            total = total.saturating_add(pass.compacted);
            if pass.seen < u64::from(COMPACTION_BATCH)
                || pass.compacted == 0
                || started.elapsed() >= budget
            {
                break;
            }
        }
        let backlog: i64 = sqlx::query_scalar(concat!(
            "SELECT count(*) FROM (SELECT 1 FROM jobs j WHERE ",
            eligible!(),
            " LIMIT $2) AS eligible"
        ))
        .bind(before.to_datetime())
        .bind(MAX_COUNTED_BACKLOG)
        .fetch_one(self.pool())
        .await?;
        metrics().queue_compaction_backlog.set(backlog);
        Ok(total)
    }

    /// Compacts terminal detail strictly before `before`, at most `limit`
    /// jobs (and never more than one batch). Explicit cutoff permits
    /// boundary verification without replacing the database's lease clock.
    pub async fn compact_before(&self, before: Timestamp, limit: u32) -> Result<u64, QueueError> {
        Ok(self.compact_pass(before, limit).await?.compacted)
    }

    /// One pass: selects the eligible candidates, then compacts each in a
    /// transaction of its own.
    async fn compact_pass(&self, before: Timestamp, limit: u32) -> Result<Pass, QueueError> {
        let candidates: Vec<(Uuid, Uuid, Option<Uuid>)> = sqlx::query_as(concat!(
            "SELECT j.id, j.workspace_id, j.origin_experiment_id FROM jobs j WHERE ",
            eligible!(),
            " ORDER BY j.finished_at, j.id LIMIT $2"
        ))
        .bind(before.to_datetime())
        .bind(i64::from(limit.min(COMPACTION_BATCH)))
        .fetch_all(self.pool())
        .await?;
        let mut pass = Pass {
            seen: u64::try_from(candidates.len()).unwrap_or(u64::MAX),
            compacted: 0,
        };
        for (id, workspace, experiment) in candidates {
            if self.compact_one(id, workspace, experiment, before).await? {
                pass.compacted += 1;
            }
        }
        Ok(pass)
    }

    /// Compacts job `id` if it is still eligible and unlocked: writes its
    /// receipt from the job row and deletes the row, in one transaction.
    async fn compact_one(
        &self,
        id: Uuid,
        workspace: Uuid,
        experiment: Option<Uuid>,
        before: Timestamp,
    ) -> Result<bool, QueueError> {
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
            return Ok(false);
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
            return Ok(false);
        }
        // The job row holds its key uniquely, so it is the truth: a receipt
        // that is missing, or names another job id (a duplicate enqueue that
        // claimed the key for a row it never inserted), is repaired here
        // rather than leaving the job without one.
        let written = sqlx::query(
            "INSERT INTO job_receipts (workspace_id, idempotency_key, job_id, compacted, kind, \
                 status, priority, runner_owned, origin_rule_id, origin_experiment_id, \
                 prompt_tokens, completion_tokens, llm_calls, created_at, finished_at) \
             SELECT workspace_id, idempotency_key, id, true, kind, status, priority, runner_owned, \
                 origin_rule_id, origin_experiment_id, prompt_tokens, completion_tokens, llm_calls, \
                 created_at, finished_at FROM jobs WHERE id = $1 \
             ON CONFLICT (workspace_id, idempotency_key) DO UPDATE SET job_id = EXCLUDED.job_id, \
                 compacted = true, kind = EXCLUDED.kind, status = EXCLUDED.status, \
                 priority = EXCLUDED.priority, runner_owned = EXCLUDED.runner_owned, \
                 origin_rule_id = EXCLUDED.origin_rule_id, \
                 origin_experiment_id = EXCLUDED.origin_experiment_id, \
                 prompt_tokens = EXCLUDED.prompt_tokens, \
                 completion_tokens = EXCLUDED.completion_tokens, llm_calls = EXCLUDED.llm_calls, \
                 created_at = EXCLUDED.created_at, finished_at = EXCLUDED.finished_at",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
        if written.rows_affected() != 1 {
            // Dropping the transaction rolls it back: no row goes without
            // exactly one receipt.
            return Err(QueueError::Corrupt(
                "a compacted job's receipt was not written",
            ));
        }
        let deleted = sqlx::query("DELETE FROM jobs WHERE id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(deleted.rows_affected() == 1)
    }
}
