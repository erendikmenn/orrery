//! Terminal detail compaction. Receipts preserve lifetime deduplication (ADR 0023).
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use orrery_core::metrics::{OutcomeLabels, metrics};
use orrery_core::time::Timestamp;
use orrery_meta::MetaError;
use uuid::Uuid;

use crate::{JobQueue, QueueError};

/// Jobs one transaction-per-job pass locks and compacts.
const COMPACTION_BATCH: u32 = 500;
/// Where the backlog gauge stops counting, so sampling stays bounded.
const MAX_COUNTED_BACKLOG: i64 = 1_000_000;

/// Which jobs `j` compaction may remove before the cutoff `$1`: terminal,
/// finished strictly before it, and, for a job of an experiment runner,
/// that runner no longer running and itself finished strictly before the
/// cutoff (ADR 0033), so an experiment's failures stay retryable for a
/// full retention period after it ends. The candidate query and the
/// backlog gauge share it, so the gauge never counts a job no pass would
/// take.
macro_rules! eligible {
    () => {
        "j.status IN ('succeeded', 'failed', 'cancelled') AND j.finished_at < $1 \
         AND NOT EXISTS (SELECT 1 FROM experiment_runners r \
             WHERE r.workspace_id = j.workspace_id AND r.project_id = j.origin_experiment_id \
             AND (r.state = 'running' OR r.finished_at >= $1))"
    };
}

/// What one pass saw and did.
#[derive(Debug, Default)]
struct Pass {
    /// Candidates the pass selected.
    seen: u64,
    /// Jobs it compacted: the others were locked, pinned meanwhile, or
    /// skipped.
    compacted: u64,
    /// The first error of a job the pass skipped ([`row_fault`]).
    failed: Option<QueueError>,
}

/// Whether `error` belongs to the one job a pass tried: its data broke a
/// constraint or an invariant. The pass then skips that job and goes on,
/// so a job that can never be compacted cannot hold back the jobs ordered
/// after it. Any other error (Postgres unavailable or failing) ends the
/// run.
const fn row_fault(error: &QueueError) -> bool {
    matches!(
        error,
        QueueError::Corrupt(_)
            | QueueError::Store(
                MetaError::Conflict { .. }
                    | MetaError::MissingReference { .. }
                    | MetaError::Invalid { .. }
            )
    )
}

/// How a compactor run ended (`queue_compaction_runs_total{outcome}`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompactionOutcome {
    /// No eligible job before the run's cutoff is left.
    Ok,
    /// The run ended with eligible jobs left: its budget was spent, or
    /// the rows left were locked.
    Partial,
    /// A statement failed, or a job could not be compacted and was
    /// skipped; what committed stays compacted.
    Error,
    /// Compaction is held by the operator; nothing was compacted.
    Held,
}

impl CompactionOutcome {
    /// The metric label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Partial => "partial",
            Self::Error => "error",
            Self::Held => "held",
        }
    }
}

/// What one compactor run did.
#[derive(Debug)]
pub struct CompactionReport {
    /// How it ended.
    pub outcome: CompactionOutcome,
    /// Its cutoff by the database's clock; `None` when that read failed.
    pub cutoff: Option<Timestamp>,
    /// Jobs it compacted.
    pub compacted: u64,
    /// Eligible jobs left before its cutoff, counted up to one million;
    /// `None` when they could not be counted.
    pub backlog: Option<u64>,
    /// How long it took.
    pub duration: Duration,
    /// Why it failed, for an `error` run (a held run may carry the
    /// failure of its backlog sample).
    pub error: Option<QueueError>,
}

impl CompactionReport {
    fn new(outcome: CompactionOutcome) -> Self {
        Self {
            outcome,
            cutoff: None,
            compacted: 0,
            backlog: None,
            duration: Duration::ZERO,
            error: None,
        }
    }

    /// A run that could not start (its leadership lock could not be
    /// taken because Postgres failed). Callers record it.
    #[must_use]
    pub fn failed(error: QueueError) -> Self {
        let mut report = Self::new(CompactionOutcome::Error);
        report.error = Some(error);
        report
    }

    /// Records the run: its outcome, the jobs compacted, the backlog
    /// when it was sampled, and the time of an `ok` run.
    pub fn record(&self) {
        let m = metrics();
        m.queue_compaction_runs
            .get_or_create(&OutcomeLabels {
                outcome: self.outcome.as_str(),
            })
            .inc();
        m.queue_jobs_compacted.inc_by(self.compacted);
        if let Some(backlog) = self.backlog {
            m.queue_compaction_backlog
                .set(i64::try_from(backlog).unwrap_or(i64::MAX));
        }
        if self.outcome == CompactionOutcome::Ok {
            m.queue_compaction_last_success
                .set(Timestamp::now().as_micros().div_euclid(1_000_000));
        }
    }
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

    /// One compactor run: compacts batches until the backlog past
    /// `retention` is cleared or `budget` is spent, then samples what
    /// remains. One cutoff holds for the whole run, so jobs finishing
    /// meanwhile cannot keep it going. A pass goes on after a full batch
    /// even when some rows were locked, and stops when it found fewer
    /// candidates than a batch or compacted none of them. A job that
    /// cannot be compacted is skipped, and the run goes on and ends as
    /// `error` with the first such failure. The backlog is sampled after a
    /// failed run too. Records the run in the metrics
    /// ([`CompactionReport::record`]).
    pub async fn compact_backlog(&self, retention: Duration, budget: Duration) -> CompactionReport {
        let started = Instant::now();
        let mut report = CompactionReport::new(CompactionOutcome::Ok);
        let mut skipped = None;
        let run = async {
            let before = self.retention_cutoff(retention).await?;
            report.cutoff = Some(before);
            loop {
                let pass = self.compact_pass(before, COMPACTION_BATCH).await?;
                report.compacted = report.compacted.saturating_add(pass.compacted);
                if let Some(error) = pass.failed {
                    skipped.get_or_insert(error);
                }
                if pass.seen < u64::from(COMPACTION_BATCH)
                    || pass.compacted == 0
                    || started.elapsed() >= budget
                {
                    return Ok::<_, QueueError>(before);
                }
            }
        }
        .await;
        let before = match run {
            Ok(before) => Some(before),
            Err(error) => {
                report.outcome = CompactionOutcome::Error;
                report.error = Some(error);
                report.cutoff
            }
        };
        if let Some(error) = skipped {
            report.outcome = CompactionOutcome::Error;
            report.error.get_or_insert(error);
        }
        if let Some(before) = before {
            match self.sample_backlog(before).await {
                Ok(backlog) => report.backlog = Some(backlog),
                Err(error) => {
                    report.outcome = CompactionOutcome::Error;
                    report.error.get_or_insert(error);
                }
            }
        }
        if report.outcome == CompactionOutcome::Ok && report.backlog != Some(0) {
            report.outcome = CompactionOutcome::Partial;
        }
        report.duration = started.elapsed();
        report.record();
        report
    }

    /// A run the operator holds (`ORRERY_JOB_COMPACTION_ENABLED=false`):
    /// compacts nothing, but samples the backlog past `retention`, so a
    /// hold cannot read as a healthy, empty queue. Records the run.
    pub async fn hold_compaction(&self, retention: Duration) -> CompactionReport {
        let started = Instant::now();
        let mut report = CompactionReport::new(CompactionOutcome::Held);
        let sampled = async {
            let before = self.retention_cutoff(retention).await?;
            report.cutoff = Some(before);
            self.sample_backlog(before).await
        }
        .await;
        match sampled {
            Ok(backlog) => report.backlog = Some(backlog),
            Err(error) => report.error = Some(error),
        }
        report.duration = started.elapsed();
        report.record();
        report
    }

    /// The eligible jobs before `before`, counted up to one million.
    async fn sample_backlog(&self, before: Timestamp) -> Result<u64, QueueError> {
        let backlog: i64 = sqlx::query_scalar(concat!(
            "SELECT count(*) FROM (SELECT 1 FROM jobs j WHERE ",
            eligible!(),
            " LIMIT $2) AS eligible"
        ))
        .bind(before.to_datetime())
        .bind(MAX_COUNTED_BACKLOG)
        .fetch_one(self.pool())
        .await?;
        Ok(u64::try_from(backlog).unwrap_or(0))
    }

    /// Compacts terminal detail strictly before `before`, at most `limit`
    /// jobs (and never more than one batch). Explicit cutoff permits
    /// boundary verification without replacing the database's lease clock.
    /// A job that cannot be compacted fails the call, after the pass has
    /// compacted the others.
    pub async fn compact_before(&self, before: Timestamp, limit: u32) -> Result<u64, QueueError> {
        let pass = self.compact_pass(before, limit).await?;
        pass.failed.map_or(Ok(pass.compacted), Err)
    }

    /// One pass: selects the eligible candidates, then compacts each in a
    /// transaction of its own, skipping a job that cannot be compacted
    /// ([`row_fault`]).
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
            ..Pass::default()
        };
        for (id, workspace, experiment) in candidates {
            match self.compact_one(id, workspace, experiment, before).await {
                Ok(true) => pass.compacted += 1,
                Ok(false) => {}
                Err(error) if row_fault(&error) => {
                    tracing::warn!(job_id = %id, error = %error, "job compaction skipped a job");
                    pass.failed.get_or_insert(error);
                }
                Err(error) => return Err(error),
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
        let runner: Option<(String, Option<DateTime<Utc>>)> = sqlx::query_as(
            "SELECT state, finished_at FROM experiment_runners WHERE workspace_id = $1 \
             AND project_id = $2 FOR SHARE",
        )
        .bind(workspace)
        .bind(experiment)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some((state, finished)) = runner {
            let before = before.to_datetime();
            if state == "running" || finished.is_none_or(|finished| finished >= before) {
                return Ok(false);
            }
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
                 prompt_tokens, completion_tokens, llm_calls, created_at, finished_at, trace_id) \
             SELECT workspace_id, idempotency_key, id, true, kind, status, priority, runner_owned, \
                 origin_rule_id, origin_experiment_id, prompt_tokens, completion_tokens, llm_calls, \
                 created_at, finished_at, (grants #>> '{trace,trace_id}')::uuid \
             FROM jobs WHERE id = $1 \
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

#[cfg(test)]
mod tests {
    use super::*;

    fn run(outcome: CompactionOutcome, compacted: u64, backlog: Option<u64>) -> CompactionReport {
        CompactionReport {
            compacted,
            backlog,
            ..CompactionReport::new(outcome)
        }
    }

    // The only test of this binary that records compactor runs, so the
    // process-wide metrics change only here.
    #[test]
    fn a_run_reports_its_outcome_and_only_an_ok_run_reports_success() {
        let m = metrics();
        let runs = |outcome: CompactionOutcome| {
            m.queue_compaction_runs
                .get_or_create(&OutcomeLabels {
                    outcome: outcome.as_str(),
                })
                .get()
        };
        let compacted = m.queue_jobs_compacted.get();
        m.queue_compaction_last_success.set(0);

        // A failed, partial or held run counts by its outcome and sets the
        // backlog, but is never a success.
        let failed = CompactionReport {
            backlog: Some(7),
            ..CompactionReport::failed(QueueError::Corrupt("test"))
        };
        for (report, backlog) in [
            (failed, 7),
            (run(CompactionOutcome::Error, 3, Some(6)), 6),
            (run(CompactionOutcome::Partial, 5, Some(4)), 4),
            (run(CompactionOutcome::Held, 0, Some(9)), 9),
        ] {
            let before = runs(report.outcome);
            report.record();
            assert_eq!(runs(report.outcome), before + 1, "{:?}", report.outcome);
            assert_eq!(m.queue_compaction_backlog.get(), backlog);
            assert_eq!(m.queue_compaction_last_success.get(), 0);
        }
        assert_eq!(m.queue_jobs_compacted.get(), compacted + 8);
        // A backlog that could not be sampled leaves the gauge as it was.
        run(CompactionOutcome::Error, 0, None).record();
        assert_eq!(m.queue_compaction_backlog.get(), 9);

        let started = Timestamp::now().as_micros().div_euclid(1_000_000);
        let before = runs(CompactionOutcome::Ok);
        run(CompactionOutcome::Ok, 2, Some(0)).record();
        assert_eq!(runs(CompactionOutcome::Ok), before + 1);
        assert_eq!(m.queue_jobs_compacted.get(), compacted + 10);
        assert_eq!(m.queue_compaction_backlog.get(), 0);
        let success = m.queue_compaction_last_success.get();
        assert!(
            (started..=started + 60).contains(&success),
            "{success} {started}"
        );
    }
}
