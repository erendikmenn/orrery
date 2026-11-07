//! The experiments of orrery's runner
//! (`docs/adr/0017-orrery-s-experiment-runner.md`): what each runs (the
//! pinned dataset version, splits, target and evaluator revisions), the
//! cursor through its items, and its state. Rows are keyed by the
//! experiment project and its workspace, like projects.
//!
//! An item is an (example, repetition) pair of the pinned version, in the
//! dataset's list order (newest first by creation time and id, read from
//! `example_revisions_order_idx` alone). Refills lock the runner row
//! ([`ExperimentRunners::lock_with`]) before they count the experiment's
//! active jobs, take the next items ([`ExperimentRunners::next_items_with`])
//! and move the cursor, so concurrent refills never skip or repeat an item.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use orrery_core::ids::{DatasetId, ExampleId, ProjectId, WorkspaceId, WorkspaceScope};
use orrery_core::runner::{ExperimentTarget, Item, PinnedEvaluator, RunnerState};
use orrery_core::time::Timestamp;
use sqlx::types::Json;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::error::MetaError;
use crate::rows::{optional_timestamp, timestamp};

/// An experiment of the runner to create, with its project.
#[derive(Clone, Debug, PartialEq)]
pub struct NewRunner {
    /// The experiment project (created in the same transaction).
    pub project_id: ProjectId,
    /// The dataset.
    pub dataset_id: DatasetId,
    /// The pinned version (at least 1).
    pub dataset_version: i64,
    /// Only examples in one of these splits; all when `None`.
    pub splits: Option<Vec<String>>,
    /// What runs per item.
    pub target: ExperimentTarget,
    /// The evaluator revisions run on each target run.
    pub evaluators: Vec<PinnedEvaluator>,
    /// Runs per example.
    pub repetitions: u32,
    /// The most target jobs queued or leased at once.
    pub max_concurrency: u32,
    /// Examples times repetitions.
    pub planned_runs: u64,
}

/// An experiment of the runner as stored.
#[derive(Clone, Debug, PartialEq)]
pub struct Runner {
    /// The experiment project.
    pub project_id: ProjectId,
    /// Its workspace.
    pub workspace_id: WorkspaceId,
    /// The dataset.
    pub dataset_id: DatasetId,
    /// The pinned version.
    pub dataset_version: i64,
    /// The splits it runs on; all when `None`.
    pub splits: Option<Vec<String>>,
    /// What runs per item.
    pub target: ExperimentTarget,
    /// The evaluator revisions run on each target run.
    pub evaluators: Vec<PinnedEvaluator>,
    /// Runs per example.
    pub repetitions: u32,
    /// The most target jobs queued or leased at once.
    pub max_concurrency: u32,
    /// Examples times repetitions.
    pub planned_runs: u64,
    /// Where it is.
    pub state: RunnerState,
    /// The last item enqueued.
    pub cursor: Option<Item>,
    /// Whether every item was enqueued.
    pub exhausted: bool,
    /// Target jobs that failed at or before this time are queued again by
    /// refills.
    pub retry_requested_at: Option<Timestamp>,
    /// When it was created.
    pub created_at: Timestamp,
    /// When it finished or was cancelled.
    pub finished_at: Option<Timestamp>,
    /// Items that never got a target job because its dataset was deleted:
    /// each counts as a target failed with `dataset_deleted`.
    pub abandoned_targets: u64,
    /// Why it stopped: `dataset_deleted` for an experiment that was running
    /// when its dataset was deleted, however it ended (the deletion's
    /// fence stamps it).
    pub stop_reason: Option<String>,
}

impl Runner {
    /// The scope of its workspace (internal callers: the tick, the
    /// worker API, which act for the experiment's own workspace).
    pub const fn scope(&self) -> WorkspaceScope {
        WorkspaceScope::new(self.workspace_id)
    }
}

/// A running experiment the orchestration tick refills.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DueRunner {
    /// The experiment.
    pub project_id: ProjectId,
    /// Its workspace.
    pub workspace_id: WorkspaceId,
    /// Whether its project was deleted (the tick cancels it).
    pub project_deleted: bool,
}

/// The columns of [`RunnerRow`].
macro_rules! runner_columns {
    () => {
        "project_id, workspace_id, dataset_id, dataset_version, splits, target, evaluators, \
         repetitions, max_concurrency, planned_runs, state, cursor_created_at, cursor_example_id, \
         cursor_repetition, exhausted, retry_requested_at, created_at, finished_at, \
         abandoned_targets, stop_reason"
    };
}

#[derive(sqlx::FromRow)]
struct RunnerRow {
    project_id: Uuid,
    workspace_id: Uuid,
    dataset_id: Uuid,
    dataset_version: i64,
    splits: Option<Vec<String>>,
    target: String,
    evaluators: Json<Vec<PinnedEvaluator>>,
    repetitions: i32,
    max_concurrency: i32,
    planned_runs: i64,
    state: String,
    cursor_created_at: Option<DateTime<Utc>>,
    cursor_example_id: Option<Uuid>,
    cursor_repetition: Option<i32>,
    exhausted: bool,
    retry_requested_at: Option<DateTime<Utc>>,
    created_at: DateTime<Utc>,
    finished_at: Option<DateTime<Utc>>,
    abandoned_targets: i64,
    stop_reason: Option<String>,
}

impl TryFrom<RunnerRow> for Runner {
    type Error = MetaError;

    fn try_from(row: RunnerRow) -> Result<Self, MetaError> {
        let cursor = match (
            row.cursor_created_at,
            row.cursor_example_id,
            row.cursor_repetition,
        ) {
            (Some(created_at), Some(example_id), Some(repetition)) => Some(Item {
                example_id: ExampleId::from_uuid(example_id),
                created_at: timestamp(created_at),
                repetition: u32::try_from(repetition)
                    .map_err(|_| MetaError::Corrupt("a negative cursor repetition"))?,
            }),
            (None, None, None) => None,
            _ => return Err(MetaError::Corrupt("a partial runner cursor")),
        };
        Ok(Self {
            project_id: ProjectId::from_uuid(row.project_id),
            workspace_id: WorkspaceId::from_uuid(row.workspace_id),
            dataset_id: DatasetId::from_uuid(row.dataset_id),
            dataset_version: row.dataset_version,
            splits: row.splits,
            target: serde_json::from_str(&row.target)
                .map_err(|_| MetaError::Corrupt("a runner's target does not parse"))?,
            evaluators: row.evaluators.0,
            repetitions: u32::try_from(row.repetitions)
                .map_err(|_| MetaError::Corrupt("negative repetitions"))?,
            max_concurrency: u32::try_from(row.max_concurrency)
                .map_err(|_| MetaError::Corrupt("a negative concurrency"))?,
            planned_runs: u64::try_from(row.planned_runs).unwrap_or(0),
            state: RunnerState::parse(&row.state)
                .ok_or(MetaError::Corrupt("an unknown runner state"))?,
            cursor,
            exhausted: row.exhausted,
            retry_requested_at: optional_timestamp(row.retry_requested_at),
            created_at: timestamp(row.created_at),
            finished_at: optional_timestamp(row.finished_at),
            abandoned_targets: u64::try_from(row.abandoned_targets).unwrap_or(0),
            stop_reason: row.stop_reason,
        })
    }
}

/// The experiments of orrery's runner.
pub struct ExperimentRunners<'a> {
    pool: &'a PgPool,
}

impl<'a> ExperimentRunners<'a> {
    pub(crate) const fn new(pool: &'a PgPool) -> Self {
        Self { pool }
    }

    /// The runner of experiment `id` of the workspace (whatever its
    /// project's state), or `None` for an experiment of the SDK.
    pub async fn get(
        &self,
        scope: &WorkspaceScope,
        id: ProjectId,
    ) -> Result<Option<Runner>, MetaError> {
        let row: Option<RunnerRow> = sqlx::query_as(concat!(
            "SELECT ",
            runner_columns!(),
            " FROM experiment_runners WHERE workspace_id = $1 AND project_id = $2"
        ))
        .bind(scope.workspace_id().as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(self.pool)
        .await?;
        row.map(Runner::try_from).transpose()
    }

    /// The runners of the experiments `ids` of the workspace that have
    /// one.
    pub async fn get_many(
        &self,
        scope: &WorkspaceScope,
        ids: &[ProjectId],
    ) -> Result<HashMap<ProjectId, Runner>, MetaError> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let uuids: Vec<Uuid> = ids.iter().map(ProjectId::as_uuid).collect();
        let rows: Vec<RunnerRow> = sqlx::query_as(concat!(
            "SELECT ",
            runner_columns!(),
            " FROM experiment_runners WHERE workspace_id = $1 AND project_id = ANY($2)"
        ))
        .bind(scope.workspace_id().as_uuid())
        .bind(&uuids)
        .fetch_all(self.pool)
        .await?;
        rows.into_iter()
            .map(|row| Runner::try_from(row).map(|runner| (runner.project_id, runner)))
            .collect()
    }

    /// The examples of version `version` of the workspace's dataset
    /// `dataset_id` (in one of `splits`, when given), counted from the
    /// index alone.
    pub async fn count_examples(
        &self,
        scope: &WorkspaceScope,
        dataset_id: DatasetId,
        version: i64,
        splits: Option<&[String]>,
    ) -> Result<u64, MetaError> {
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM example_revisions r \
             WHERE r.dataset_id = $2 \
               AND EXISTS (SELECT 1 FROM datasets d WHERE d.id = $2 AND d.workspace_id = $1) \
               AND r.version_from <= $3 AND (r.version_to IS NULL OR r.version_to > $3) \
               AND ($4::text[] IS NULL OR r.splits && $4)",
        )
        .bind(scope.workspace_id().as_uuid())
        .bind(dataset_id.as_uuid())
        .bind(version)
        .bind(splits)
        .fetch_one(self.pool)
        .await?;
        Ok(u64::try_from(count).unwrap_or(0))
    }

    /// At most `limit` running experiments of every workspace, least
    /// recently refilled first: the orchestration tick's walk.
    pub async fn due(&self, limit: u32) -> Result<Vec<DueRunner>, MetaError> {
        let rows: Vec<(Uuid, Uuid, bool)> = sqlx::query_as(
            "SELECT r.project_id, r.workspace_id, p.deleted_at IS NOT NULL \
             FROM experiment_runners r \
             JOIN projects p ON p.id = r.project_id AND p.workspace_id = r.workspace_id \
             WHERE r.state = 'running' \
             ORDER BY r.last_refill_at NULLS FIRST, r.project_id LIMIT $1 FOR UPDATE OF r SKIP LOCKED",
        )
        .bind(i64::from(limit))
        .fetch_all(self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(project, workspace, deleted)| DueRunner {
                project_id: ProjectId::from_uuid(project),
                workspace_id: WorkspaceId::from_uuid(workspace),
                project_deleted: deleted,
            })
            .collect())
    }

    /// Creates the runner of `runner.project_id` (an experiment project
    /// of the workspace created earlier in the caller's transaction).
    pub async fn create_with(
        conn: &mut PgConnection,
        scope: &WorkspaceScope,
        runner: &NewRunner,
    ) -> Result<Runner, MetaError> {
        let target = runner
            .target
            .to_json()
            .map_err(|_| MetaError::Corrupt("a target that does not serialize"))?;
        let row: RunnerRow = sqlx::query_as(concat!(
            "INSERT INTO experiment_runners (project_id, workspace_id, dataset_id, \
                 dataset_version, splits, target, evaluators, repetitions, max_concurrency, \
                 planned_runs) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) RETURNING ",
            runner_columns!()
        ))
        .bind(runner.project_id.as_uuid())
        .bind(scope.workspace_id().as_uuid())
        .bind(runner.dataset_id.as_uuid())
        .bind(runner.dataset_version)
        .bind(runner.splits.as_deref())
        .bind(target)
        .bind(Json(&runner.evaluators))
        .bind(i32::try_from(runner.repetitions).unwrap_or(i32::MAX))
        .bind(i32::try_from(runner.max_concurrency).unwrap_or(i32::MAX))
        .bind(i64::try_from(runner.planned_runs).unwrap_or(i64::MAX))
        .fetch_one(&mut *conn)
        .await?;
        Runner::try_from(row)
    }

    /// Locks the runner of experiment `id` until the caller's transaction
    /// ends (the first lock of every path that changes the experiment's
    /// jobs, so they never deadlock); `None` when it has none.
    pub async fn lock_with(
        conn: &mut PgConnection,
        scope: &WorkspaceScope,
        id: ProjectId,
    ) -> Result<Option<Runner>, MetaError> {
        let row: Option<RunnerRow> = sqlx::query_as(concat!(
            "SELECT ",
            runner_columns!(),
            " FROM experiment_runners WHERE workspace_id = $1 AND project_id = $2 FOR UPDATE"
        ))
        .bind(scope.workspace_id().as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(&mut *conn)
        .await?;
        row.map(Runner::try_from).transpose()
    }

    /// Like [`ExperimentRunners::lock_with`], but `None` also when another
    /// transaction holds the lock (the tick moves on to the next).
    pub async fn try_lock_with(
        conn: &mut PgConnection,
        scope: &WorkspaceScope,
        id: ProjectId,
    ) -> Result<Option<Runner>, MetaError> {
        let row: Option<RunnerRow> = sqlx::query_as(concat!(
            "SELECT ",
            runner_columns!(),
            " FROM experiment_runners WHERE workspace_id = $1 AND project_id = $2 \
             FOR UPDATE SKIP LOCKED"
        ))
        .bind(scope.workspace_id().as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(&mut *conn)
        .await?;
        row.map(Runner::try_from).transpose()
    }

    /// The next at most `limit` items of `runner` after its cursor, and
    /// whether they are its last.
    pub async fn next_items_with(
        conn: &mut PgConnection,
        runner: &Runner,
        limit: u32,
    ) -> Result<(Vec<Item>, bool), MetaError> {
        let limit =
            usize::try_from(limit.min(orrery_core::runner::MAX_CONCURRENCY)).unwrap_or(usize::MAX);
        let mut items = Vec::new();
        if runner.exhausted || limit == 0 {
            return Ok((items, runner.exhausted));
        }
        if let Some(cursor) = runner.cursor {
            for repetition in cursor.repetition.saturating_add(1)..=runner.repetitions {
                if items.len() == limit {
                    return Ok((items, false));
                }
                items.push(Item {
                    repetition,
                    ..cursor
                });
            }
        }
        let wanted = limit - items.len();
        if wanted == 0 {
            return Ok((items, false));
        }
        let after = runner
            .cursor
            .map(|c| (c.created_at.to_datetime(), c.example_id.as_uuid()));
        let examples: Vec<(Uuid, DateTime<Utc>)> = sqlx::query_as(
            "SELECT r.example_id, r.example_created_at FROM example_revisions r \
             WHERE r.dataset_id = $1 \
               AND EXISTS (SELECT 1 FROM datasets d WHERE d.id = $1 AND d.workspace_id = $7) \
               AND r.version_from <= $2 AND (r.version_to IS NULL OR r.version_to > $2) \
               AND ($3::text[] IS NULL OR r.splits && $3) \
               AND ($4::timestamptz IS NULL \
                    OR (r.example_created_at, r.example_id) < ($4, $5::uuid)) \
             ORDER BY r.example_created_at DESC, r.example_id DESC LIMIT $6",
        )
        .bind(runner.dataset_id.as_uuid())
        .bind(runner.dataset_version)
        .bind(runner.splits.as_deref())
        .bind(after.map(|(at, _)| at))
        .bind(after.map(|(_, id)| id))
        .bind(i64::try_from(wanted).unwrap_or(i64::MAX))
        .bind(runner.workspace_id.as_uuid())
        .fetch_all(&mut *conn)
        .await?;
        let fetched = examples.len();
        for (example_id, created_at) in examples {
            for repetition in 1..=runner.repetitions {
                if items.len() == limit {
                    return Ok((items, false));
                }
                items.push(Item {
                    example_id: ExampleId::from_uuid(example_id),
                    created_at: timestamp(created_at),
                    repetition,
                });
            }
        }
        // Fewer examples than asked for: the dataset's order has ended
        // (every repetition of the last one was taken above).
        Ok((items, fetched < wanted))
    }

    /// Moves the cursor of experiment `id` to `last` (the last item
    /// enqueued), marks it exhausted when `exhausted`, and records the
    /// refill's time.
    pub async fn advance_with(
        conn: &mut PgConnection,
        scope: &WorkspaceScope,
        id: ProjectId,
        last: Option<&Item>,
        exhausted: bool,
    ) -> Result<(), MetaError> {
        sqlx::query(
            "UPDATE experiment_runners SET \
                 cursor_created_at = coalesce($2, cursor_created_at), \
                 cursor_example_id = coalesce($3, cursor_example_id), \
                 cursor_repetition = coalesce($4, cursor_repetition), \
                 exhausted = exhausted OR $5, last_refill_at = now() \
             WHERE project_id = $1 AND workspace_id = $6",
        )
        .bind(id.as_uuid())
        .bind(last.map(|item| item.created_at.to_datetime()))
        .bind(last.map(|item| item.example_id.as_uuid()))
        .bind(last.map(|item| i32::try_from(item.repetition).unwrap_or(i32::MAX)))
        .bind(exhausted)
        .bind(scope.workspace_id().as_uuid())
        .execute(&mut *conn)
        .await?;
        Ok(())
    }

    /// Whether the pinned dataset is live, share-locked against deletion
    /// for the rest of this refill transaction.
    pub async fn dataset_live_with(
        conn: &mut PgConnection,
        runner: &Runner,
    ) -> Result<bool, MetaError> {
        let id: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM datasets WHERE id = $1 AND workspace_id = $2 AND deleted_at IS NULL FOR SHARE"
        ).bind(runner.dataset_id.as_uuid()).bind(runner.workspace_id.as_uuid())
            .fetch_optional(conn).await?;
        Ok(id.is_some())
    }

    /// Records how many items of experiment `id` will never get a target
    /// job because its dataset was deleted. A retry that stops again
    /// replaces the count.
    pub async fn abandon_with(
        conn: &mut PgConnection,
        scope: &WorkspaceScope,
        id: ProjectId,
        items: u64,
    ) -> Result<(), MetaError> {
        sqlx::query(
            "UPDATE experiment_runners SET abandoned_targets = $2 \
             WHERE project_id = $1 AND workspace_id = $3",
        )
        .bind(id.as_uuid())
        .bind(i64::try_from(items).unwrap_or(i64::MAX))
        .bind(scope.workspace_id().as_uuid())
        .execute(&mut *conn)
        .await?;
        Ok(())
    }

    /// Sets the state of experiment `id`: `running` clears its end,
    /// `finished` and `cancelled` set it to now.
    pub async fn set_state_with(
        conn: &mut PgConnection,
        scope: &WorkspaceScope,
        id: ProjectId,
        state: RunnerState,
    ) -> Result<(), MetaError> {
        sqlx::query(
            "UPDATE experiment_runners SET state = $2, \
                 finished_at = CASE WHEN $2 = 'running' THEN NULL ELSE now() END \
             WHERE project_id = $1 AND workspace_id = $3",
        )
        .bind(id.as_uuid())
        .bind(state.as_str())
        .bind(scope.workspace_id().as_uuid())
        .execute(&mut *conn)
        .await?;
        Ok(())
    }

    /// Records a retry of experiment `id`'s failed items now and makes it
    /// `running`: refills queue its target jobs that failed until now
    /// again. Returns the time it recorded.
    pub async fn request_retry_with(
        conn: &mut PgConnection,
        scope: &WorkspaceScope,
        id: ProjectId,
    ) -> Result<Timestamp, MetaError> {
        let at: DateTime<Utc> = sqlx::query_scalar(
            "UPDATE experiment_runners SET retry_requested_at = greatest(retry_requested_at, clock_timestamp()), state = 'running', \
                 finished_at = NULL \
             WHERE project_id = $1 AND workspace_id = $2 RETURNING retry_requested_at",
        )
        .bind(id.as_uuid())
        .bind(scope.workspace_id().as_uuid())
        .fetch_one(&mut *conn)
        .await?;
        Ok(timestamp(at))
    }
}
