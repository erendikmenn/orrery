//! Evaluator rules (`docs/architecture.md` sections 5.4 and 10,
//! `docs/adr/0016-evaluator-revisions-rules-and-the-rule-scheduler.md`):
//! what users write, and what the rule scheduler reads and advances.
//!
//! A rule's scans follow two cursors (fresh and settle, each a
//! [`RuleCursor`]); the scheduler advances one with
//! [`EvaluatorRules::advance_with`] in the transaction that enqueues the
//! jobs of the page it read, only when the cursor is still the one the
//! page was read from, so concurrent schedulers never enqueue a page
//! twice. A backfill advances the same way.

use chrono::{DateTime, Utc};
use orrery_core::filter::RunFilter;
use orrery_core::ids::{
    DatasetId, EvaluatorId, ProjectId, RuleId, RunId, WorkspaceId, WorkspaceScope,
};
use orrery_core::rule::{RuleCursor, RuleTarget, RuleTargetKind};
use orrery_core::time::Timestamp;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::cursor::{Cursor, paginate};
use crate::error::MetaError;
use crate::rows::{optional_timestamp, timestamp};

/// The foreign key of a rule's evaluator.
pub const RULE_EVALUATOR_CONSTRAINT: &str = "evaluator_rules_evaluator_id_workspace_id_fkey";
/// The foreign key of a rule's project.
pub const RULE_PROJECT_CONSTRAINT: &str = "evaluator_rules_project_id_workspace_id_fkey";
/// The foreign key of a rule's dataset.
pub const RULE_DATASET_CONSTRAINT: &str = "evaluator_rules_dataset_id_workspace_id_fkey";

/// The longest error a rule keeps.
const MAX_RULE_ERROR_LEN: usize = 2_048;

/// A rule as users write it.
#[derive(Clone, Debug, PartialEq)]
pub struct RuleWrite {
    /// Its name.
    pub name: String,
    /// The evaluator.
    pub evaluator_id: EvaluatorId,
    /// Whether it scans.
    pub enabled: bool,
    /// What it scans.
    pub target: RuleTarget,
    /// Which runs it evaluates (root runs when `None`).
    pub filter: Option<RunFilter>,
    /// The share of matching runs it evaluates, in `(0, 1]`.
    pub sampling_rate: f64,
    /// How long a run must have been quiet first, in seconds.
    pub grace_seconds: u32,
}

/// Where a backfill is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackfillStatus {
    /// Walking its runs.
    Running,
    /// Done.
    Done,
}

impl BackfillStatus {
    /// The stored and API name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Done => "done",
        }
    }
}

/// A rule's backfill over runs that started in `[from, to)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Backfill {
    /// The range's start.
    pub from: Timestamp,
    /// The range's end (exclusive).
    pub to: Timestamp,
    /// Where it is.
    pub status: BackfillStatus,
    /// The project it walks now (projects in id order).
    pub project_id: Option<ProjectId>,
    /// The runs query's cursor after its last page in that project.
    pub cursor: Option<String>,
    /// Runs it read.
    pub runs_scanned: u64,
    /// Jobs it enqueued.
    pub jobs_enqueued: u64,
    /// When it started.
    pub started_at: Timestamp,
    /// When it finished.
    pub finished_at: Option<Timestamp>,
    /// Why it stopped short of its range: `target_deleted`. `None` for a
    /// backfill that is running or scanned its whole range.
    pub stop_reason: Option<String>,
}

/// A stored rule.
#[derive(Clone, Debug, PartialEq)]
pub struct Rule {
    /// Its id.
    pub id: RuleId,
    /// Its workspace.
    pub workspace_id: WorkspaceId,
    /// Its name.
    pub name: String,
    /// The evaluator.
    pub evaluator_id: EvaluatorId,
    /// Whether it scans.
    pub enabled: bool,
    /// What it scans.
    pub target: RuleTarget,
    /// Its own filter.
    pub filter: Option<RunFilter>,
    /// Its sampling rate.
    pub sampling_rate: f64,
    /// Its grace period, in seconds.
    pub grace_seconds: u32,
    /// The fresh scan's cursor.
    pub fresh: RuleCursor,
    /// The settle scan's cursor.
    pub settle: RuleCursor,
    /// Its backfill.
    pub backfill: Option<Backfill>,
    /// When the scheduler last scanned it.
    pub last_tick_at: Option<Timestamp>,
    /// The scheduler's last error with it.
    pub last_error: Option<String>,
    /// When that error happened.
    pub last_error_at: Option<Timestamp>,
    /// Runs its online scans read.
    pub runs_scanned: u64,
    /// Jobs its online scans enqueued.
    pub jobs_enqueued: u64,
    /// When it was created.
    pub created_at: Timestamp,
    /// When users last changed it.
    pub updated_at: Timestamp,
}

impl Rule {
    /// The scope of its workspace (for the scheduler, which reads rules
    /// of every workspace).
    #[allow(clippy::disallowed_methods)]
    pub const fn scope(&self) -> WorkspaceScope {
        WorkspaceScope::new(self.workspace_id)
    }
}

/// Which rules a list returns.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RuleFilter {
    /// Only rules on this project.
    pub project_id: Option<ProjectId>,
    /// Only rules on this dataset.
    pub dataset_id: Option<DatasetId>,
    /// Only rules of this evaluator.
    pub evaluator_id: Option<EvaluatorId>,
}

/// Which cursor of a rule a scan advances.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScanPass {
    /// The fresh cursor (`now - grace`).
    Fresh,
    /// The settle cursor (`now - max(grace, the settle horizon)`).
    Settle,
}

impl ScanPass {
    /// The metric and log name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fresh => "fresh",
            Self::Settle => "settle",
        }
    }
}

#[derive(sqlx::FromRow)]
struct RuleRow {
    id: Uuid,
    workspace_id: Uuid,
    name: String,
    evaluator_id: Uuid,
    enabled: bool,
    target_kind: String,
    project_id: Option<Uuid>,
    dataset_id: Option<Uuid>,
    filter: Option<serde_json::Value>,
    sampling_rate: f64,
    grace_seconds: i32,
    watermark: DateTime<Utc>,
    watermark_start_time: Option<DateTime<Utc>>,
    watermark_run_id: Option<Uuid>,
    settle_watermark: DateTime<Utc>,
    settle_start_time: Option<DateTime<Utc>>,
    settle_run_id: Option<Uuid>,
    backfill_from: Option<DateTime<Utc>>,
    backfill_to: Option<DateTime<Utc>>,
    backfill_status: Option<String>,
    backfill_project_id: Option<Uuid>,
    backfill_cursor: Option<String>,
    backfill_runs_scanned: i64,
    backfill_jobs_enqueued: i64,
    backfill_started_at: Option<DateTime<Utc>>,
    backfill_finished_at: Option<DateTime<Utc>>,
    backfill_stop_reason: Option<String>,
    last_tick_at: Option<DateTime<Utc>>,
    last_error: Option<String>,
    last_error_at: Option<DateTime<Utc>>,
    runs_scanned: i64,
    jobs_enqueued: i64,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

macro_rules! rule_columns {
    () => {
        "id, workspace_id, name, evaluator_id, enabled, target_kind, project_id, dataset_id, \
         filter, sampling_rate, grace_seconds, watermark, watermark_start_time, \
         watermark_run_id, settle_watermark, settle_start_time, settle_run_id, backfill_from, \
         backfill_to, backfill_status, backfill_project_id, backfill_cursor, \
         backfill_runs_scanned, backfill_jobs_enqueued, backfill_started_at, \
         backfill_finished_at, backfill_stop_reason, last_tick_at, last_error, last_error_at, runs_scanned, \
         jobs_enqueued, created_at, updated_at"
    };
}

fn cursor(at: DateTime<Utc>, start: Option<DateTime<Utc>>, run: Option<Uuid>) -> RuleCursor {
    RuleCursor {
        received_at: timestamp(at),
        last: start
            .zip(run)
            .map(|(start, run)| (timestamp(start), RunId::from_uuid(run))),
    }
}

fn count(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

impl TryFrom<RuleRow> for Rule {
    type Error = MetaError;

    fn try_from(row: RuleRow) -> Result<Self, MetaError> {
        let kind = RuleTargetKind::parse(&row.target_kind)
            .ok_or(MetaError::Corrupt("an unknown rule target"))?;
        let target = match (kind, row.project_id, row.dataset_id) {
            (RuleTargetKind::Project, Some(project), _) => {
                RuleTarget::Project(ProjectId::from_uuid(project))
            }
            (RuleTargetKind::Experiment, Some(project), _) => {
                RuleTarget::Experiment(ProjectId::from_uuid(project))
            }
            (RuleTargetKind::Dataset, _, Some(dataset)) => {
                RuleTarget::Dataset(DatasetId::from_uuid(dataset))
            }
            _ => return Err(MetaError::Corrupt("a rule without its target")),
        };
        let filter = row
            .filter
            .map(serde_json::from_value::<RunFilter>)
            .transpose()
            .map_err(|_| MetaError::Corrupt("a rule's filter does not parse"))?;
        let backfill = match (
            row.backfill_status.as_deref(),
            row.backfill_from,
            row.backfill_to,
            row.backfill_started_at,
        ) {
            (Some(status), Some(from), Some(to), Some(started)) => Some(Backfill {
                from: timestamp(from),
                to: timestamp(to),
                status: if status == "done" {
                    BackfillStatus::Done
                } else {
                    BackfillStatus::Running
                },
                project_id: row.backfill_project_id.map(ProjectId::from_uuid),
                cursor: row.backfill_cursor,
                runs_scanned: count(row.backfill_runs_scanned),
                jobs_enqueued: count(row.backfill_jobs_enqueued),
                started_at: timestamp(started),
                finished_at: optional_timestamp(row.backfill_finished_at),
                stop_reason: row.backfill_stop_reason,
            }),
            _ => None,
        };
        Ok(Self {
            id: RuleId::from_uuid(row.id),
            workspace_id: WorkspaceId::from_uuid(row.workspace_id),
            name: row.name,
            evaluator_id: EvaluatorId::from_uuid(row.evaluator_id),
            enabled: row.enabled,
            target,
            filter,
            sampling_rate: row.sampling_rate,
            grace_seconds: u32::try_from(row.grace_seconds).unwrap_or(0),
            fresh: cursor(
                row.watermark,
                row.watermark_start_time,
                row.watermark_run_id,
            ),
            settle: cursor(
                row.settle_watermark,
                row.settle_start_time,
                row.settle_run_id,
            ),
            backfill,
            last_tick_at: optional_timestamp(row.last_tick_at),
            last_error: row.last_error,
            last_error_at: optional_timestamp(row.last_error_at),
            runs_scanned: count(row.runs_scanned),
            jobs_enqueued: count(row.jobs_enqueued),
            created_at: timestamp(row.created_at),
            updated_at: timestamp(row.updated_at),
        })
    }
}

fn filter_json(filter: Option<&RunFilter>) -> Result<Option<serde_json::Value>, MetaError> {
    filter
        .map(serde_json::to_value)
        .transpose()
        .map_err(|_| MetaError::Corrupt("a rule's filter does not serialize"))
}

fn grace(write: &RuleWrite) -> i32 {
    i32::try_from(write.grace_seconds).unwrap_or(i32::MAX)
}

/// An error message cut to [`MAX_RULE_ERROR_LEN`] bytes on a character
/// boundary, without NUL.
fn cut(error: &str) -> String {
    let mut end = error.len().min(MAX_RULE_ERROR_LEN);
    while !error.is_char_boundary(end) {
        end -= 1;
    }
    error
        .get(..end)
        .unwrap_or_default()
        .replace('\0', "\u{fffd}")
}

/// The `evaluator_rules` repository.
#[derive(Clone, Copy, Debug)]
pub struct EvaluatorRules<'a> {
    pool: &'a PgPool,
    /// The wall clock new cursors start from (ADR 0026: the clock of ingest
    /// receive times and of the scheduler, not Postgres).
    clock: fn() -> Timestamp,
}

impl<'a> EvaluatorRules<'a> {
    pub(crate) const fn new(pool: &'a PgPool) -> Self {
        Self {
            pool,
            clock: Timestamp::now,
        }
    }

    /// The repository with another wall clock, for tests of cursor starts.
    #[must_use]
    pub const fn with_clock(self, clock: fn() -> Timestamp) -> Self {
        Self { clock, ..self }
    }

    /// Creates a rule. Its cursors start now, or for an experiment rule at
    /// the beginning of time (every run of the experiment). "Now" is this
    /// process's wall clock, the clock of ingest receive times and of the
    /// scheduler (ADR 0026), never Postgres `now()`: with orrery's clocks
    /// behind Postgres, a database-stamped start would leave the rule's
    /// first runs below both cursors (chaos scenario C-CLK-06). An evaluator,
    /// project or dataset of no workspace of the caller's (or a deleted
    /// evaluator) is [`MetaError::MissingReference`] on its constraint.
    pub async fn create(
        &self,
        scope: &WorkspaceScope,
        write: &RuleWrite,
    ) -> Result<Rule, MetaError> {
        let live: Option<i32> = sqlx::query_scalar(
            "SELECT 1 FROM evaluators WHERE id = $1 AND workspace_id = $2 AND deleted_at IS NULL",
        )
        .bind(write.evaluator_id.as_uuid())
        .bind(scope.workspace_id().as_uuid())
        .fetch_optional(self.pool)
        .await?;
        if live.is_none() {
            return Err(MetaError::MissingReference {
                constraint: Some(RULE_EVALUATOR_CONSTRAINT.to_owned()),
            });
        }
        let row: RuleRow = sqlx::query_as(concat!(
            "INSERT INTO evaluator_rules (workspace_id, evaluator_id, name, enabled, target_kind, \
                 project_id, dataset_id, filter, sampling_rate, grace_seconds, watermark, \
                 settle_watermark) \
             SELECT $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, s.at, s.at \
             FROM (SELECT CASE WHEN $5 = 'experiment' THEN 'epoch'::timestamptz \
                               ELSE $11 END AS at) s \
             RETURNING ",
            rule_columns!()
        ))
        .bind(scope.workspace_id().as_uuid())
        .bind(write.evaluator_id.as_uuid())
        .bind(&write.name)
        .bind(write.enabled)
        .bind(write.target.kind().as_str())
        .bind(write.target.project_id().map(|id| id.as_uuid()))
        .bind(write.target.dataset_id().map(|id| id.as_uuid()))
        .bind(filter_json(write.filter.as_ref())?)
        .bind(write.sampling_rate)
        .bind(grace(write))
        .bind((self.clock)().to_datetime())
        .fetch_one(self.pool)
        .await?;
        Rule::try_from(row)
    }

    /// Rule `id` of the workspace.
    pub async fn get(&self, scope: &WorkspaceScope, id: RuleId) -> Result<Option<Rule>, MetaError> {
        let row: Option<RuleRow> = sqlx::query_as(concat!(
            "SELECT ",
            rule_columns!(),
            " FROM evaluator_rules WHERE id = $1 AND workspace_id = $2"
        ))
        .bind(id.as_uuid())
        .bind(scope.workspace_id().as_uuid())
        .fetch_optional(self.pool)
        .await?;
        row.map(Rule::try_from).transpose()
    }

    /// A page of at most `limit` rules of the workspace that `filter`
    /// selects, newest first, after `cursor`.
    pub async fn list(
        &self,
        scope: &WorkspaceScope,
        filter: RuleFilter,
        limit: u32,
        cursor: Option<&str>,
    ) -> Result<(Vec<Rule>, Option<String>), MetaError> {
        let after = cursor.map(Cursor::decode).transpose()?;
        let rows: Vec<RuleRow> = sqlx::query_as(concat!(
            "SELECT ",
            rule_columns!(),
            " FROM evaluator_rules WHERE workspace_id = $1 \
               AND ($2::uuid IS NULL OR project_id = $2) \
               AND ($3::uuid IS NULL OR dataset_id = $3) \
               AND ($4::uuid IS NULL OR evaluator_id = $4) \
               AND ($5::timestamptz IS NULL OR (created_at, id) < ($5, $6)) \
             ORDER BY created_at DESC, id DESC LIMIT $7"
        ))
        .bind(scope.workspace_id().as_uuid())
        .bind(filter.project_id.map(|id| id.as_uuid()))
        .bind(filter.dataset_id.map(|id| id.as_uuid()))
        .bind(filter.evaluator_id.map(|id| id.as_uuid()))
        .bind(after.map(|c| c.created_at.to_datetime()))
        .bind(after.map_or(Uuid::nil(), |c| c.id))
        .bind(i64::from(limit) + 1)
        .fetch_all(self.pool)
        .await?;
        let rules = rows
            .into_iter()
            .map(Rule::try_from)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(paginate(rules, limit, |r| Cursor {
            created_at: r.created_at,
            id: r.id.as_uuid(),
        }))
    }

    /// Replaces rule `id`; `None` when there is none. A new target, or
    /// enabling a disabled rule, starts its cursors at the present (or,
    /// for an experiment rule's new experiment, at the beginning).
    pub async fn replace(
        &self,
        scope: &WorkspaceScope,
        id: RuleId,
        write: &RuleWrite,
    ) -> Result<Option<Rule>, MetaError> {
        let live: Option<i32> = sqlx::query_scalar(
            "SELECT 1 FROM evaluators WHERE id = $1 AND workspace_id = $2 AND deleted_at IS NULL",
        )
        .bind(write.evaluator_id.as_uuid())
        .bind(scope.workspace_id().as_uuid())
        .fetch_optional(self.pool)
        .await?;
        if live.is_none() {
            return Err(MetaError::MissingReference {
                constraint: Some(RULE_EVALUATOR_CONSTRAINT.to_owned()),
            });
        }
        let row: Option<RuleRow> = sqlx::query_as(
            "UPDATE evaluator_rules r SET name = $3, evaluator_id = $4, enabled = $5, \
                 target_kind = $6, project_id = $7, dataset_id = $8, filter = $9, \
                 sampling_rate = $10, grace_seconds = $11, updated_at = now(), \
                 watermark = CASE WHEN s.restart THEN s.at ELSE r.watermark END, \
                 watermark_start_time = CASE WHEN s.restart THEN NULL \
                     ELSE r.watermark_start_time END, \
                 watermark_run_id = CASE WHEN s.restart THEN NULL ELSE r.watermark_run_id END, \
                 settle_watermark = CASE WHEN s.restart THEN s.at ELSE r.settle_watermark END, \
                 settle_start_time = CASE WHEN s.restart THEN NULL \
                     ELSE r.settle_start_time END, \
                 settle_run_id = CASE WHEN s.restart THEN NULL ELSE r.settle_run_id END \
             FROM (SELECT o.id, \
                       (o.target_kind, o.project_id, o.dataset_id) \
                           IS DISTINCT FROM ($6, $7, $8) \
                       OR ($5 AND NOT o.enabled) AS restart, \
                       CASE WHEN $6 = 'experiment' AND (o.target_kind, o.project_id) \
                                IS DISTINCT FROM ($6, $7) \
                            THEN 'epoch'::timestamptz ELSE $12 END AS at \
                   FROM evaluator_rules o WHERE o.id = $1 AND o.workspace_id = $2 FOR UPDATE) s \
             WHERE r.id = s.id RETURNING r.*",
        )
        .bind(id.as_uuid())
        .bind(scope.workspace_id().as_uuid())
        .bind(&write.name)
        .bind(write.evaluator_id.as_uuid())
        .bind(write.enabled)
        .bind(write.target.kind().as_str())
        .bind(write.target.project_id().map(|p| p.as_uuid()))
        .bind(write.target.dataset_id().map(|d| d.as_uuid()))
        .bind(filter_json(write.filter.as_ref())?)
        .bind(write.sampling_rate)
        .bind(grace(write))
        .bind((self.clock)().to_datetime())
        .fetch_optional(self.pool)
        .await?;
        row.map(Rule::try_from).transpose()
    }

    /// Locks rule `id` of the workspace, the first step of a delete (the
    /// caller cancels its queued jobs, then [`EvaluatorRules::delete_with`]);
    /// whether it exists.
    pub async fn lock_with(
        conn: &mut PgConnection,
        scope: &WorkspaceScope,
        id: RuleId,
    ) -> Result<bool, MetaError> {
        let found: Option<i32> = sqlx::query_scalar(
            "SELECT 1 FROM evaluator_rules WHERE id = $1 AND workspace_id = $2 FOR UPDATE",
        )
        .bind(id.as_uuid())
        .bind(scope.workspace_id().as_uuid())
        .fetch_optional(&mut *conn)
        .await?;
        Ok(found.is_some())
    }

    /// Deletes rule `id`; whether it existed.
    pub async fn delete_with(
        conn: &mut PgConnection,
        scope: &WorkspaceScope,
        id: RuleId,
    ) -> Result<bool, MetaError> {
        let deleted =
            sqlx::query("DELETE FROM evaluator_rules WHERE id = $1 AND workspace_id = $2")
                .bind(id.as_uuid())
                .bind(scope.workspace_id().as_uuid())
                .execute(&mut *conn)
                .await?;
        Ok(deleted.rows_affected() > 0)
    }

    /// Starts a backfill of rule `id` over `[from, to)`, replacing an
    /// unfinished one; `None` when there is no such rule. The
    /// `rule_backfill_fence` trigger clears the previous stop reason, and
    /// fails with [`RULE_PROJECT_CONSTRAINT`] or
    /// [`RULE_DATASET_CONSTRAINT`] when the rule's target is deleted.
    pub async fn start_backfill(
        &self,
        scope: &WorkspaceScope,
        id: RuleId,
        from: Timestamp,
        to: Timestamp,
    ) -> Result<Option<Rule>, MetaError> {
        let row: Option<RuleRow> = sqlx::query_as(concat!(
            "UPDATE evaluator_rules SET backfill_from = $3, backfill_to = $4, \
                 backfill_status = 'running', backfill_project_id = NULL, backfill_cursor = NULL, \
                 backfill_runs_scanned = 0, backfill_jobs_enqueued = 0, \
                 backfill_started_at = now(), backfill_finished_at = NULL \
             WHERE id = $1 AND workspace_id = $2 RETURNING ",
            rule_columns!()
        ))
        .bind(id.as_uuid())
        .bind(scope.workspace_id().as_uuid())
        .bind(from.to_datetime())
        .bind(to.to_datetime())
        .fetch_optional(self.pool)
        .await?;
        row.map(Rule::try_from).transpose()
    }

    /// At most `limit` enabled rules of every workspace, least recently
    /// scanned first: the scheduler's walk.
    pub async fn due(&self, limit: u32) -> Result<Vec<Rule>, MetaError> {
        let rows: Vec<RuleRow> = sqlx::query_as(concat!(
            "SELECT ",
            rule_columns!(),
            " FROM evaluator_rules WHERE enabled \
             ORDER BY last_tick_at NULLS FIRST, id LIMIT $1"
        ))
        .bind(i64::from(limit))
        .fetch_all(self.pool)
        .await?;
        rows.into_iter().map(Rule::try_from).collect()
    }

    /// Moves the `pass` cursor of rule `id` from `from` to `to` and adds
    /// what the page read and enqueued, within the caller's transaction
    /// (which enqueues the page's jobs): only while the rule is enabled
    /// and the cursor is still `from`, so a concurrent scheduler that read
    /// the same page loses. Locks the rule row until the transaction ends.
    /// Whether it moved.
    pub async fn advance_with(
        conn: &mut PgConnection,
        id: RuleId,
        pass: ScanPass,
        from: RuleCursor,
        to: RuleCursor,
        scanned: u64,
        enqueued: u64,
    ) -> Result<bool, MetaError> {
        let statement = match pass {
            ScanPass::Fresh => {
                "UPDATE evaluator_rules SET watermark = $5, watermark_start_time = $6, \
                     watermark_run_id = $7, runs_scanned = runs_scanned + $8, \
                     jobs_enqueued = jobs_enqueued + $9 \
                 WHERE id = $1 AND enabled AND watermark = $2 \
                   AND watermark_start_time IS NOT DISTINCT FROM $3 \
                   AND watermark_run_id IS NOT DISTINCT FROM $4"
            }
            ScanPass::Settle => {
                "UPDATE evaluator_rules SET settle_watermark = $5, settle_start_time = $6, \
                     settle_run_id = $7, runs_scanned = runs_scanned + $8, \
                     jobs_enqueued = jobs_enqueued + $9 \
                 WHERE id = $1 AND enabled AND settle_watermark = $2 \
                   AND settle_start_time IS NOT DISTINCT FROM $3 \
                   AND settle_run_id IS NOT DISTINCT FROM $4"
            }
        };
        let moved = sqlx::query(statement)
            .bind(id.as_uuid())
            .bind(from.received_at.to_datetime())
            .bind(from.last.map(|(start, _)| start.to_datetime()))
            .bind(from.last.map(|(_, run)| run.as_uuid()))
            .bind(to.received_at.to_datetime())
            .bind(to.last.map(|(start, _)| start.to_datetime()))
            .bind(to.last.map(|(_, run)| run.as_uuid()))
            .bind(i64::try_from(scanned).unwrap_or(i64::MAX))
            .bind(i64::try_from(enqueued).unwrap_or(i64::MAX))
            .execute(&mut *conn)
            .await?;
        Ok(moved.rows_affected() > 0)
    }

    /// Moves rule `id`'s running backfill from (`from_project`,
    /// `from_cursor`) to (`to_project`, `to_cursor`), finishing it when
    /// `done`, and adds what the page read and enqueued, within the
    /// caller's transaction: only while that backfill (started at
    /// `started_at`) is still at that position. Whether it moved.
    #[allow(clippy::too_many_arguments)]
    pub async fn advance_backfill_with(
        conn: &mut PgConnection,
        id: RuleId,
        started_at: Timestamp,
        from: (Option<ProjectId>, Option<&str>),
        to: (Option<ProjectId>, Option<&str>),
        done: bool,
        scanned: u64,
        enqueued: u64,
    ) -> Result<bool, MetaError> {
        let moved = sqlx::query(
            "UPDATE evaluator_rules SET backfill_project_id = $5, backfill_cursor = $6, \
                 backfill_status = CASE WHEN $7 THEN 'done' ELSE 'running' END, \
                 backfill_finished_at = CASE WHEN $7 THEN now() ELSE NULL END, \
                 backfill_runs_scanned = backfill_runs_scanned + $8, \
                 backfill_jobs_enqueued = backfill_jobs_enqueued + $9 \
             WHERE id = $1 AND backfill_status = 'running' AND backfill_started_at = $2 \
               AND backfill_project_id IS NOT DISTINCT FROM $3 \
               AND backfill_cursor IS NOT DISTINCT FROM $4",
        )
        .bind(id.as_uuid())
        .bind(started_at.to_datetime())
        .bind(from.0.map(|p| p.as_uuid()))
        .bind(from.1)
        .bind(to.0.map(|p| p.as_uuid()))
        .bind(to.1)
        .bind(done)
        .bind(i64::try_from(scanned).unwrap_or(i64::MAX))
        .bind(i64::try_from(enqueued).unwrap_or(i64::MAX))
        .execute(&mut *conn)
        .await?;
        Ok(moved.rows_affected() > 0)
    }

    /// Records a scan of rule `id`: its time and, when it failed, its
    /// error (a later scan that succeeds keeps the last error and its
    /// time, which `last_tick_at` then follows).
    pub async fn record_tick(&self, id: RuleId, error: Option<&str>) -> Result<(), MetaError> {
        sqlx::query(
            "UPDATE evaluator_rules SET last_tick_at = now(), \
                 last_error = CASE WHEN $2::text IS NULL THEN last_error ELSE $2 END, \
                 last_error_at = CASE WHEN $2::text IS NULL THEN last_error_at ELSE now() END \
             WHERE id = $1",
        )
        .bind(id.as_uuid())
        .bind(error.map(cut))
        .execute(self.pool)
        .await?;
        Ok(())
    }
}
