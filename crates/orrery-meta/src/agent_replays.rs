//! Edited steps that an agent is run again from (ADR 0045,
//! `docs/contracts/data-model.md` section 12).
//!
//! Not a replay of the raw archive: here a person changed one step of a
//! trace, and the `orrery-replay` helper runs the agent again from it. A row
//! is written once. Its edit is customer content, so the deletion pass of its
//! trace removes it ([`AgentReplays::delete_of_traces`]).

use chrono::{DateTime, Utc};
use orrery_core::ids::{AgentReplayId, ProjectId, RunId, TraceId, WorkspaceScope};
use orrery_core::page::Page;
use orrery_core::time::Timestamp;
use serde_json::{Map, Value};
use sqlx::PgPool;
use uuid::Uuid;

use crate::cursor::{Cursor, paginate};
use crate::error::MetaError;
use crate::rows::timestamp;

/// Which side of a step was changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditedField {
    /// What the step was given.
    Inputs,
    /// What it answered.
    Outputs,
}

impl EditedField {
    /// The stored name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Inputs => "inputs",
            Self::Outputs => "outputs",
        }
    }

    fn parse(text: &str) -> Result<Self, MetaError> {
        match text {
            "inputs" => Ok(Self::Inputs),
            "outputs" => Ok(Self::Outputs),
            _ => Err(MetaError::Corrupt(
                "an agent replay edits neither inputs nor outputs",
            )),
        }
    }
}

/// A step and what it was changed to.
#[derive(Clone, Debug, PartialEq)]
pub struct NewAgentReplay {
    /// The trace.
    pub trace_id: TraceId,
    /// The edited step, a run of the trace.
    pub run_id: RunId,
    /// Which side of it was changed.
    pub edited: EditedField,
    /// What it was changed to.
    pub edit: Map<String, Value>,
    /// The project the new traces go to.
    pub project_id: ProjectId,
}

/// A stored replay, without its edit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentReplay {
    /// The replay.
    pub id: AgentReplayId,
    /// The trace it starts from.
    pub trace_id: TraceId,
    /// The edited step.
    pub run_id: RunId,
    /// Which side of it was changed.
    pub edited: EditedField,
    /// The project the new traces go to and its name now; `None` once it
    /// was deleted.
    pub project: Option<(ProjectId, String)>,
    /// When it was stored.
    pub created_at: Timestamp,
}

#[derive(sqlx::FromRow)]
struct ReplayRow {
    id: Uuid,
    trace_id: Uuid,
    run_id: Uuid,
    edited: String,
    project_id: Option<Uuid>,
    project_name: Option<String>,
    created_at: DateTime<Utc>,
}

impl TryFrom<ReplayRow> for AgentReplay {
    type Error = MetaError;

    fn try_from(row: ReplayRow) -> Result<Self, MetaError> {
        Ok(Self {
            id: AgentReplayId::from_uuid(row.id),
            trace_id: TraceId::from_uuid(row.trace_id),
            run_id: RunId::from_uuid(row.run_id),
            edited: EditedField::parse(&row.edited)?,
            project: row
                .project_id
                .map(ProjectId::from_uuid)
                .zip(row.project_name),
            created_at: timestamp(row.created_at),
        })
    }
}

/// A row with its edit.
#[derive(sqlx::FromRow)]
struct EditRow {
    #[sqlx(flatten)]
    replay: ReplayRow,
    edit: String,
}

/// The columns of [`ReplayRow`]: `r` is the replay, `p` its live project.
macro_rules! replay_columns {
    () => {
        "r.id, r.trace_id, r.run_id, r.edited, p.id AS project_id, p.name AS project_name, \
         r.created_at"
    };
}

/// Joins the live project the new traces go to.
macro_rules! live_project {
    () => {
        " LEFT JOIN projects p ON p.id = r.project_id AND p.workspace_id = r.workspace_id \
         AND p.deleted_at IS NULL"
    };
}

/// The `agent_replays` repository.
#[derive(Clone, Copy, Debug)]
pub struct AgentReplays<'a> {
    pool: &'a PgPool,
}

impl<'a> AgentReplays<'a> {
    pub(crate) const fn new(pool: &'a PgPool) -> Self {
        Self { pool }
    }

    /// Stores a replay. The caller has checked that the step is a run of the
    /// trace and that the trace is not being deleted.
    pub async fn create(
        &self,
        scope: &WorkspaceScope,
        replay: NewAgentReplay,
    ) -> Result<AgentReplay, MetaError> {
        let row: ReplayRow = sqlx::query_as(concat!(
            "WITH r AS (INSERT INTO agent_replays \
               (id, workspace_id, trace_id, run_id, edited, edit, project_id) \
               VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING *) \
             SELECT ",
            replay_columns!(),
            " FROM r",
            live_project!()
        ))
        .bind(AgentReplayId::new_v7().as_uuid())
        .bind(scope.workspace_id().as_uuid())
        .bind(replay.trace_id.as_uuid())
        .bind(replay.run_id.as_uuid())
        .bind(replay.edited.as_str())
        .bind(Value::Object(replay.edit).to_string())
        .bind(replay.project_id.as_uuid())
        .fetch_one(self.pool)
        .await?;
        row.try_into()
    }

    /// The replay `id` and its edit.
    pub async fn get(
        &self,
        scope: &WorkspaceScope,
        id: AgentReplayId,
    ) -> Result<Option<(AgentReplay, Map<String, Value>)>, MetaError> {
        let row: Option<EditRow> = sqlx::query_as(concat!(
            "SELECT ",
            replay_columns!(),
            ", r.edit FROM agent_replays r",
            live_project!(),
            " WHERE r.workspace_id = $1 AND r.id = $2"
        ))
        .bind(scope.workspace_id().as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(self.pool)
        .await?;
        row.map(|row| {
            let Ok(Value::Object(edit)) = orrery_core::json::parse(&row.edit) else {
                return Err(MetaError::Corrupt("an agent replay's edit is no object"));
            };
            Ok((row.replay.try_into()?, edit))
        })
        .transpose()
    }

    /// A page of the replays that start from `trace`, newest first. `limit`
    /// is checked by the caller.
    pub async fn list(
        &self,
        scope: &WorkspaceScope,
        trace: TraceId,
        limit: u32,
        cursor: Option<&str>,
    ) -> Result<Page<AgentReplay>, MetaError> {
        let after = cursor.map(Cursor::decode).transpose()?;
        let rows: Vec<ReplayRow> = sqlx::query_as(concat!(
            "SELECT ",
            replay_columns!(),
            " FROM agent_replays r",
            live_project!(),
            " WHERE r.workspace_id = $1 AND r.trace_id = $2 \
               AND ($3::timestamptz IS NULL OR (r.created_at, r.id) < ($3, $4)) \
             ORDER BY r.created_at DESC, r.id DESC \
             LIMIT $5"
        ))
        .bind(scope.workspace_id().as_uuid())
        .bind(trace.as_uuid())
        .bind(after.map(|c| c.created_at.to_datetime()))
        .bind(after.map(|c| c.id))
        .bind(i64::from(limit) + 1)
        .fetch_all(self.pool)
        .await?;
        let replays = rows
            .into_iter()
            .map(AgentReplay::try_from)
            .collect::<Result<Vec<_>, _>>()?;
        let (items, next_cursor) = paginate(replays, limit, |replay| Cursor {
            created_at: replay.created_at,
            id: replay.id.as_uuid(),
        });
        Ok(Page { items, next_cursor })
    }

    /// Deletes a replay; false when there is none.
    pub async fn delete(
        &self,
        scope: &WorkspaceScope,
        id: AgentReplayId,
    ) -> Result<bool, MetaError> {
        let result = sqlx::query("DELETE FROM agent_replays WHERE workspace_id = $1 AND id = $2")
            .bind(scope.workspace_id().as_uuid())
            .bind(id.as_uuid())
            .execute(self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    /// Removes the replays that start from `traces`, which are being deleted
    /// (ADR 0034). Returns how many.
    pub async fn delete_of_traces(
        &self,
        scope: &WorkspaceScope,
        traces: &[TraceId],
    ) -> Result<u64, MetaError> {
        let ids: Vec<Uuid> = traces.iter().map(TraceId::as_uuid).collect();
        let result =
            sqlx::query("DELETE FROM agent_replays WHERE workspace_id = $1 AND trace_id = ANY($2)")
                .bind(scope.workspace_id().as_uuid())
                .bind(&ids)
                .execute(self.pool)
                .await?;
        Ok(result.rows_affected())
    }
}
