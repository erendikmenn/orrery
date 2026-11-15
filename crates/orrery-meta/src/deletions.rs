//! Deleted traces (ADR 0034, `docs/contracts/data-model.md` section 4.4):
//! the live fence every ingest path reads, and the status of each delete
//! request while its rows are removed in the background.

use std::collections::HashSet;

use chrono::{DateTime, Utc};
use orrery_core::ids::{ProjectId, RunId, TraceId, WorkspaceScope};
use orrery_core::time::Timestamp;
use sqlx::{PgConnection, PgExecutor, PgPool};
use uuid::Uuid;

use crate::error::MetaError;
use crate::rows::{optional_timestamp, timestamp};

/// A delete request and how its physical removal is going.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TraceDeletion {
    /// The deletion.
    pub id: Uuid,
    /// The workspace.
    pub workspace_id: orrery_core::ids::WorkspaceId,
    /// The project the request named, if any.
    pub project_id: Option<ProjectId>,
    /// The fenced traces.
    pub trace_ids: Vec<TraceId>,
    /// `pending`, `done` or `failed`.
    pub status: String,
    /// When the delete was acknowledged.
    pub created_at: Timestamp,
    /// When the next pass may run.
    pub next_pass_at: Timestamp,
    /// Passes done so far.
    pub passes: i16,
    /// When the last pass ended, if it is finished.
    pub finished_at: Option<Timestamp>,
    /// The last pass's error, if any.
    pub last_error: Option<String>,
}

#[derive(sqlx::FromRow)]
struct DeletionRow {
    id: Uuid,
    workspace_id: Uuid,
    project_id: Option<Uuid>,
    trace_ids: Vec<Uuid>,
    status: String,
    created_at: DateTime<Utc>,
    next_pass_at: DateTime<Utc>,
    passes: i16,
    finished_at: Option<DateTime<Utc>>,
    last_error: Option<String>,
}

impl From<DeletionRow> for TraceDeletion {
    fn from(row: DeletionRow) -> Self {
        Self {
            id: row.id,
            workspace_id: orrery_core::ids::WorkspaceId::from_uuid(row.workspace_id),
            project_id: row.project_id.map(ProjectId::from_uuid),
            trace_ids: row.trace_ids.into_iter().map(TraceId::from_uuid).collect(),
            status: row.status,
            created_at: timestamp(row.created_at),
            next_pass_at: timestamp(row.next_pass_at),
            passes: row.passes,
            finished_at: optional_timestamp(row.finished_at),
            last_error: row.last_error,
        }
    }
}

macro_rules! deletion_columns {
    () => {
        "id, workspace_id, project_id, trace_ids, status, created_at, next_pass_at, passes, \
         finished_at, last_error"
    };
}

/// The deletions of a store.
#[derive(Clone, Copy, Debug)]
pub struct TraceDeletions<'a> {
    pool: &'a PgPool,
}

impl<'a> TraceDeletions<'a> {
    pub(crate) const fn new(pool: &'a PgPool) -> Self {
        Self { pool }
    }

    /// Fences `trace_ids` of the workspace and records the deletion: from
    /// this commit on no ingest path writes them.
    pub async fn fence(
        &self,
        scope: &WorkspaceScope,
        project_id: Option<ProjectId>,
        trace_ids: &[TraceId],
        requested_by: &str,
        next_pass_at: Timestamp,
    ) -> Result<TraceDeletion, MetaError> {
        let ids: Vec<Uuid> = trace_ids.iter().map(TraceId::as_uuid).collect();
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO deleted_traces (workspace_id, trace_id, project_id) \
             SELECT $1, t, $2 FROM unnest($3::uuid[]) AS t \
             ON CONFLICT (workspace_id, trace_id) DO NOTHING",
        )
        .bind(scope.workspace_id().as_uuid())
        .bind(project_id.map(|p| p.as_uuid()))
        .bind(&ids)
        .execute(&mut *tx)
        .await?;
        let row: DeletionRow = sqlx::query_as(concat!(
            "INSERT INTO trace_deletions \
                 (id, workspace_id, project_id, trace_ids, requested_by, next_pass_at) \
             VALUES ($1, $2, $3, $4, $5, $6) RETURNING ",
            deletion_columns!()
        ))
        .bind(Uuid::now_v7())
        .bind(scope.workspace_id().as_uuid())
        .bind(project_id.map(|p| p.as_uuid()))
        .bind(&ids)
        .bind(requested_by)
        .bind(next_pass_at.to_datetime())
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(row.into())
    }

    /// Fences `trace_ids` without recording a deletion: traces a deletion
    /// pass found belong to (judge and job traces).
    pub async fn fence_only(
        &self,
        scope: &WorkspaceScope,
        project_id: Option<ProjectId>,
        trace_ids: &[TraceId],
    ) -> Result<(), MetaError> {
        let ids: Vec<Uuid> = trace_ids.iter().map(TraceId::as_uuid).collect();
        sqlx::query(
            "INSERT INTO deleted_traces (workspace_id, trace_id, project_id) \
             SELECT $1, t, $2 FROM unnest($3::uuid[]) AS t \
             ON CONFLICT (workspace_id, trace_id) DO NOTHING",
        )
        .bind(scope.workspace_id().as_uuid())
        .bind(project_id.map(|p| p.as_uuid()))
        .bind(&ids)
        .execute(self.pool)
        .await?;
        Ok(())
    }

    /// Records the runs of deleted traces, so that a write naming only
    /// the run is refused after its rows are gone. Idempotent.
    pub async fn fence_runs(
        &self,
        scope: &WorkspaceScope,
        runs: &[RunId],
    ) -> Result<(), MetaError> {
        if runs.is_empty() {
            return Ok(());
        }
        let ids: Vec<Uuid> = runs.iter().map(RunId::as_uuid).collect();
        sqlx::query(
            "INSERT INTO deleted_runs (workspace_id, run_id) \
             SELECT $1, r FROM unnest($2::uuid[]) AS r \
             ON CONFLICT (workspace_id, run_id) DO NOTHING",
        )
        .bind(scope.workspace_id().as_uuid())
        .bind(&ids)
        .execute(self.pool)
        .await?;
        Ok(())
    }

    /// Which of `runs` belong to deleted traces.
    pub async fn fenced_runs_among(
        &self,
        scope: &WorkspaceScope,
        runs: &[RunId],
    ) -> Result<HashSet<RunId>, MetaError> {
        if runs.is_empty() {
            return Ok(HashSet::new());
        }
        fenced_runs(self.pool, scope, runs).await
    }

    /// [`Self::fenced_runs_among`], read on `conn`: a caller that holds a
    /// connection (a feedback writer its stripe lock) needs no second one.
    pub async fn fenced_runs_among_with(
        conn: &mut PgConnection,
        scope: &WorkspaceScope,
        runs: &[RunId],
    ) -> Result<HashSet<RunId>, MetaError> {
        if runs.is_empty() {
            return Ok(HashSet::new());
        }
        fenced_runs(conn, scope, runs).await
    }

    /// The deletion `id` of the workspace.
    pub async fn get(
        &self,
        scope: &WorkspaceScope,
        id: Uuid,
    ) -> Result<Option<TraceDeletion>, MetaError> {
        let row: Option<DeletionRow> = sqlx::query_as(concat!(
            "SELECT ",
            deletion_columns!(),
            " FROM trace_deletions WHERE workspace_id = $1 AND id = $2"
        ))
        .bind(scope.workspace_id().as_uuid())
        .bind(id)
        .fetch_optional(self.pool)
        .await?;
        Ok(row.map(Into::into))
    }

    /// Whether `trace` of the workspace is fenced.
    pub async fn is_fenced(
        &self,
        scope: &WorkspaceScope,
        trace: TraceId,
    ) -> Result<bool, MetaError> {
        Ok(!self.fenced_among(scope, &[trace]).await?.is_empty())
    }

    /// Which of `traces` are fenced.
    pub async fn fenced_among(
        &self,
        scope: &WorkspaceScope,
        traces: &[TraceId],
    ) -> Result<HashSet<TraceId>, MetaError> {
        if traces.is_empty() {
            return Ok(HashSet::new());
        }
        fenced_traces(self.pool, scope, traces).await
    }

    /// [`Self::fenced_among`], read on `conn`: a caller that holds a
    /// connection (a feedback writer its stripe lock) needs no second one.
    pub async fn fenced_among_with(
        conn: &mut PgConnection,
        scope: &WorkspaceScope,
        traces: &[TraceId],
    ) -> Result<HashSet<TraceId>, MetaError> {
        if traces.is_empty() {
            return Ok(HashSet::new());
        }
        fenced_traces(conn, scope, traces).await
    }

    /// Up to `limit` fenced traces of the workspace, for the in-memory
    /// fence.
    pub async fn fenced_list(
        &self,
        scope: &WorkspaceScope,
        limit: i64,
    ) -> Result<Vec<TraceId>, MetaError> {
        let rows: Vec<(Uuid,)> =
            sqlx::query_as("SELECT trace_id FROM deleted_traces WHERE workspace_id = $1 LIMIT $2")
                .bind(scope.workspace_id().as_uuid())
                .bind(limit)
                .fetch_all(self.pool)
                .await?;
        Ok(rows
            .into_iter()
            .map(|(id,)| TraceId::from_uuid(id))
            .collect())
    }

    /// Claims one deletion whose next pass is due, moving its next pass
    /// `lease` later so a crashed worker's pass is retried.
    pub async fn claim_due(
        &self,
        now: Timestamp,
        lease: std::time::Duration,
    ) -> Result<Option<TraceDeletion>, MetaError> {
        let row: Option<DeletionRow> = sqlx::query_as(concat!(
            "UPDATE trace_deletions SET next_pass_at = $1 + $2 * interval '1 second' \
             WHERE id = (SELECT id FROM trace_deletions \
                         WHERE status = 'pending' AND next_pass_at <= $1 \
                         ORDER BY next_pass_at FOR UPDATE SKIP LOCKED LIMIT 1) \
             RETURNING ",
            deletion_columns!()
        ))
        .bind(now.to_datetime())
        .bind(i64::try_from(lease.as_secs()).unwrap_or(i64::MAX))
        .fetch_optional(self.pool)
        .await?;
        Ok(row.map(Into::into))
    }

    /// Records a finished pass: done, or another pass at `next_pass_at`.
    pub async fn finish_pass(
        &self,
        id: Uuid,
        next_pass_at: Option<Timestamp>,
    ) -> Result<(), MetaError> {
        match next_pass_at {
            Some(at) => {
                sqlx::query(
                    "UPDATE trace_deletions SET passes = passes + 1, next_pass_at = $2, \
                     last_error = NULL WHERE id = $1",
                )
                .bind(id)
                .bind(at.to_datetime())
                .execute(self.pool)
                .await?;
            }
            None => {
                sqlx::query(
                    "UPDATE trace_deletions SET passes = passes + 1, status = 'done', \
                     finished_at = now(), last_error = NULL WHERE id = $1",
                )
                .bind(id)
                .execute(self.pool)
                .await?;
            }
        }
        Ok(())
    }

    /// Records a failed pass: it will run again at its claimed time.
    pub async fn fail_pass(&self, id: Uuid, error: &str) -> Result<(), MetaError> {
        sqlx::query("UPDATE trace_deletions SET last_error = $2 WHERE id = $1")
            .bind(id)
            .bind(error)
            .execute(self.pool)
            .await?;
        Ok(())
    }
}

/// The archive scrub's progress per workspace.
#[derive(Clone, Copy, Debug)]
pub struct ArchiveScrub<'a> {
    pool: &'a PgPool,
}

impl<'a> ArchiveScrub<'a> {
    pub(crate) const fn new(pool: &'a PgPool) -> Self {
        Self { pool }
    }

    /// The last unix hour the scrub finished for the workspace.
    pub async fn cursor(&self, scope: &WorkspaceScope) -> Result<Option<i64>, MetaError> {
        let row: Option<(i64,)> =
            sqlx::query_as("SELECT last_hour FROM archive_scrub_cursors WHERE workspace_id = $1")
                .bind(scope.workspace_id().as_uuid())
                .fetch_optional(self.pool)
                .await?;
        Ok(row.map(|(hour,)| hour))
    }

    /// Records the last hour the scrub finished.
    pub async fn advance_cursor(
        &self,
        scope: &WorkspaceScope,
        last_hour: i64,
    ) -> Result<(), MetaError> {
        sqlx::query(
            "INSERT INTO archive_scrub_cursors (workspace_id, last_hour) VALUES ($1, $2) \
             ON CONFLICT (workspace_id) DO UPDATE SET last_hour = EXCLUDED.last_hour, \
             updated_at = now()",
        )
        .bind(scope.workspace_id().as_uuid())
        .bind(last_hour)
        .execute(self.pool)
        .await?;
        Ok(())
    }

    /// The hours a pass could not finish, visited again until one does.
    pub async fn retry_hours(&self, scope: &WorkspaceScope) -> Result<Vec<i64>, MetaError> {
        let rows: Vec<(i64,)> =
            sqlx::query_as("SELECT hour FROM archive_scrub_retries WHERE workspace_id = $1")
                .bind(scope.workspace_id().as_uuid())
                .fetch_all(self.pool)
                .await?;
        Ok(rows.into_iter().map(|(hour,)| hour).collect())
    }

    /// Records that a pass could not finish `hour`.
    pub async fn mark_retry(&self, scope: &WorkspaceScope, hour: i64) -> Result<(), MetaError> {
        sqlx::query(
            "INSERT INTO archive_scrub_retries (workspace_id, hour) VALUES ($1, $2) \
             ON CONFLICT DO NOTHING",
        )
        .bind(scope.workspace_id().as_uuid())
        .bind(hour)
        .execute(self.pool)
        .await?;
        Ok(())
    }

    /// Records that `hour` is finished.
    pub async fn clear_retry(&self, scope: &WorkspaceScope, hour: i64) -> Result<(), MetaError> {
        sqlx::query("DELETE FROM archive_scrub_retries WHERE workspace_id = $1 AND hour = $2")
            .bind(scope.workspace_id().as_uuid())
            .bind(hour)
            .execute(self.pool)
            .await?;
        Ok(())
    }

    /// The tombstones whose hours were processed.
    pub async fn done_tombstones(&self, scope: &WorkspaceScope) -> Result<Vec<String>, MetaError> {
        let rows: Vec<(String,)> = sqlx::query_as(
            "SELECT tombstone FROM archive_scrub_tombstones WHERE workspace_id = $1",
        )
        .bind(scope.workspace_id().as_uuid())
        .fetch_all(self.pool)
        .await?;
        Ok(rows.into_iter().map(|(t,)| t).collect())
    }

    /// Records that a tombstone's hours were processed.
    pub async fn finish_tombstone(
        &self,
        scope: &WorkspaceScope,
        tombstone: &str,
    ) -> Result<(), MetaError> {
        sqlx::query(
            "INSERT INTO archive_scrub_tombstones (workspace_id, tombstone) VALUES ($1, $2) \
             ON CONFLICT DO NOTHING",
        )
        .bind(scope.workspace_id().as_uuid())
        .bind(tombstone)
        .execute(self.pool)
        .await?;
        Ok(())
    }
}

/// Which of `traces` of the workspace are fenced, read with `executor`.
async fn fenced_traces<'e>(
    executor: impl PgExecutor<'e>,
    scope: &WorkspaceScope,
    traces: &[TraceId],
) -> Result<HashSet<TraceId>, MetaError> {
    let ids: Vec<Uuid> = traces.iter().map(TraceId::as_uuid).collect();
    let rows: Vec<(Uuid,)> = sqlx::query_as(
        "SELECT trace_id FROM deleted_traces \
         WHERE workspace_id = $1 AND trace_id = ANY($2)",
    )
    .bind(scope.workspace_id().as_uuid())
    .bind(&ids)
    .fetch_all(executor)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id,)| TraceId::from_uuid(id))
        .collect())
}

/// Which of `runs` of the workspace belong to deleted traces, read with
/// `executor`.
async fn fenced_runs<'e>(
    executor: impl PgExecutor<'e>,
    scope: &WorkspaceScope,
    runs: &[RunId],
) -> Result<HashSet<RunId>, MetaError> {
    let ids: Vec<Uuid> = runs.iter().map(RunId::as_uuid).collect();
    let rows: Vec<(Uuid,)> = sqlx::query_as(
        "SELECT run_id FROM deleted_runs WHERE workspace_id = $1 AND run_id = ANY($2)",
    )
    .bind(scope.workspace_id().as_uuid())
    .bind(&ids)
    .fetch_all(executor)
    .await?;
    Ok(rows.into_iter().map(|(id,)| RunId::from_uuid(id)).collect())
}
