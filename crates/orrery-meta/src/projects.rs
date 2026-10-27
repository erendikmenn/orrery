//! Projects: tracing projects and experiments (LangSmith "sessions").
//!
//! Every query is scoped to one workspace. Project ids are unique per
//! workspace, not globally, because the LangSmith SDK may supply them;
//! names are unique among a workspace's live (not deleted) projects. An
//! experiment is a project that references the dataset (and version) it
//! ran on (`docs/contracts/data-model.md` section 11). Runs themselves
//! live in the trace store.

use chrono::{DateTime, Utc};
use orrery_core::ids::{DatasetId, ProjectId, WorkspaceId, WorkspaceScope};
use orrery_core::page::Page;
use orrery_core::patch::Patch;
use orrery_core::time::Timestamp;
use serde_json::{Map, Value};
use sqlx::PgPool;
use sqlx::types::Json;
use uuid::Uuid;

use crate::cursor::{Cursor, paginate};
use crate::error::MetaError;
use crate::json::object_without_nul;
use crate::rows::{optional_timestamp, timestamp};

/// The name of the project every workspace starts with, where runs without
/// a project go.
pub const DEFAULT_PROJECT_NAME: &str = "default";
/// The unique index on live project names within a workspace.
pub const PROJECT_NAME_CONSTRAINT: &str = "projects_name_idx";
/// The primary key `(id, workspace_id)`: a client-supplied id is taken.
pub const PROJECT_ID_CONSTRAINT: &str = "projects_pkey";
/// The foreign key to the referenced dataset of an experiment.
pub const PROJECT_DATASET_CONSTRAINT: &str = "projects_reference_dataset_id_workspace_id_fkey";
/// The foreign key to the referenced dataset version of an experiment.
pub const PROJECT_DATASET_VERSION_CONSTRAINT: &str =
    "projects_reference_dataset_id_reference_dataset_version_fkey";

/// What a project holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ProjectKind {
    /// Traces from applications.
    Tracing,
    /// The runs of an experiment over a dataset.
    Experiment,
}

impl ProjectKind {
    /// The stored and API name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Tracing => "tracing",
            Self::Experiment => "experiment",
        }
    }

    fn parse(text: &str) -> Result<Self, MetaError> {
        match text {
            "tracing" => Ok(Self::Tracing),
            "experiment" => Ok(Self::Experiment),
            _ => Err(MetaError::Corrupt("unknown project kind")),
        }
    }
}

/// A project.
#[derive(Clone, Debug, PartialEq)]
pub struct Project {
    /// Its id (unique within the workspace).
    pub id: ProjectId,
    /// Its workspace.
    pub workspace_id: WorkspaceId,
    /// Name, unique among the workspace's live projects.
    pub name: String,
    /// Description.
    pub description: Option<String>,
    /// Tracing project or experiment.
    pub kind: ProjectKind,
    /// LangSmith session `extra`; user metadata under `metadata`.
    pub extra: Map<String, Value>,
    /// The dataset an experiment ran on.
    pub reference_dataset_id: Option<DatasetId>,
    /// The dataset version an experiment ran on.
    pub reference_dataset_version: Option<i64>,
    /// Start time (LangSmith `start_time`).
    pub start_time: Timestamp,
    /// End time (LangSmith `end_time`).
    pub end_time: Option<Timestamp>,
    /// Reserved for long-running runs: a run whose last heartbeat is older
    /// than this is a zombie.
    pub heartbeat_ttl_seconds: Option<u32>,
    /// When it was created.
    pub created_at: Timestamp,
    /// When it was last changed.
    pub updated_at: Timestamp,
}

impl Project {
    /// Whether this project is an experiment.
    pub const fn is_experiment(&self) -> bool {
        matches!(self.kind, ProjectKind::Experiment)
    }
}

/// The dataset an experiment runs on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExperimentDataset {
    /// The dataset.
    pub dataset_id: DatasetId,
    /// The version it runs on, if known.
    pub version: Option<i64>,
}

/// A project to create.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NewProject {
    /// A client-supplied id (LangSmith sessions); generated when `None`.
    pub id: Option<ProjectId>,
    /// Name.
    pub name: String,
    /// Description.
    pub description: Option<String>,
    /// LangSmith session `extra`.
    pub extra: Map<String, Value>,
    /// Makes the project an experiment on this dataset.
    pub experiment: Option<ExperimentDataset>,
    /// Start time; now when `None`.
    pub start_time: Option<Timestamp>,
    /// End time.
    pub end_time: Option<Timestamp>,
    /// Heartbeat TTL for zombie detection.
    pub heartbeat_ttl_seconds: Option<u32>,
}

impl NewProject {
    /// A tracing project named `name` with every other field defaulted.
    pub fn named(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ..Self::default()
        }
    }
}

/// Changes to a project (JSON Merge Patch semantics).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProjectUpdate {
    /// A new name.
    pub name: Option<String>,
    /// A new description, or clear it.
    pub description: Patch<String>,
    /// A new `extra` object (replaces the old one).
    pub extra: Option<Map<String, Value>>,
    /// A new end time, or clear it.
    pub end_time: Patch<Timestamp>,
    /// A new heartbeat TTL, or clear it.
    pub heartbeat_ttl_seconds: Patch<u32>,
    /// The dataset version an experiment ran on (experiments only).
    pub reference_dataset_version: Option<i64>,
}

/// Which projects to list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProjectFilter {
    /// Only projects of this kind.
    pub kind: Option<ProjectKind>,
    /// Only projects whose name contains this, ignoring case.
    pub name_contains: Option<String>,
    /// Only experiments on this dataset.
    pub reference_dataset_id: Option<DatasetId>,
}

#[derive(sqlx::FromRow)]
struct ProjectRow {
    id: Uuid,
    workspace_id: Uuid,
    name: String,
    description: Option<String>,
    kind: String,
    extra: Json<Map<String, Value>>,
    reference_dataset_id: Option<Uuid>,
    reference_dataset_version: Option<i64>,
    start_time: DateTime<Utc>,
    end_time: Option<DateTime<Utc>>,
    heartbeat_ttl_seconds: Option<i32>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

impl TryFrom<ProjectRow> for Project {
    type Error = MetaError;

    fn try_from(row: ProjectRow) -> Result<Self, MetaError> {
        Ok(Self {
            id: ProjectId::from_uuid(row.id),
            workspace_id: WorkspaceId::from_uuid(row.workspace_id),
            name: row.name,
            description: row.description,
            kind: ProjectKind::parse(&row.kind)?,
            extra: row.extra.0,
            reference_dataset_id: row.reference_dataset_id.map(DatasetId::from_uuid),
            reference_dataset_version: row.reference_dataset_version,
            start_time: timestamp(row.start_time),
            end_time: optional_timestamp(row.end_time),
            heartbeat_ttl_seconds: row
                .heartbeat_ttl_seconds
                .map(u32::try_from)
                .transpose()
                .map_err(|_| MetaError::Corrupt("negative heartbeat TTL"))?,
            created_at: timestamp(row.created_at),
            updated_at: timestamp(row.updated_at),
        })
    }
}

/// The columns of [`ProjectRow`], as a literal for `concat!`.
macro_rules! project_columns {
    () => {
        "id, workspace_id, name, description, kind, extra, reference_dataset_id, \
         reference_dataset_version, start_time, end_time, heartbeat_ttl_seconds, \
         created_at, updated_at"
    };
}

fn ttl_column(ttl: u32) -> Result<i32, MetaError> {
    i32::try_from(ttl).map_err(|_| MetaError::Invalid {
        constraint: Some("projects_heartbeat_ttl_seconds_check".to_owned()),
    })
}

/// How many times [`Projects::get_or_create`] retries when the project it
/// found is deleted, or the one it raced with is, before giving up.
const GET_OR_CREATE_ATTEMPTS: usize = 3;

/// Projects of one workspace at a time.
#[derive(Clone, Copy, Debug)]
pub struct Projects<'a> {
    pool: &'a PgPool,
}

impl<'a> Projects<'a> {
    pub(crate) const fn new(pool: &'a PgPool) -> Self {
        Self { pool }
    }

    /// Creates a project. Fails with [`MetaError::Conflict`] on
    /// [`PROJECT_NAME_CONSTRAINT`] (a live project has the name) or
    /// [`PROJECT_ID_CONSTRAINT`] (the id is taken in the workspace), and
    /// with [`MetaError::MissingReference`] when an experiment's dataset or
    /// version does not exist in the workspace.
    pub async fn create(
        &self,
        scope: &WorkspaceScope,
        project: NewProject,
    ) -> Result<Project, MetaError> {
        let ttl = project.heartbeat_ttl_seconds.map(ttl_column).transpose()?;
        let id = project.id.unwrap_or_else(ProjectId::new_v7);
        let (kind, dataset, version) = match project.experiment {
            Some(experiment) => (
                ProjectKind::Experiment,
                Some(experiment.dataset_id.as_uuid()),
                experiment.version,
            ),
            None => (ProjectKind::Tracing, None, None),
        };
        let row: ProjectRow = sqlx::query_as(concat!(
            "INSERT INTO projects (id, workspace_id, name, description, kind, extra, \
             reference_dataset_id, reference_dataset_version, start_time, end_time, \
             heartbeat_ttl_seconds) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, coalesce($9, now()), $10, $11) \
             RETURNING ",
            project_columns!()
        ))
        .bind(id.as_uuid())
        .bind(scope.workspace_id().as_uuid())
        .bind(&project.name)
        .bind(&project.description)
        .bind(kind.as_str())
        .bind(Json(object_without_nul(project.extra)))
        .bind(dataset)
        .bind(version)
        .bind(project.start_time.map(Timestamp::to_datetime))
        .bind(project.end_time.map(Timestamp::to_datetime))
        .bind(ttl)
        .fetch_one(self.pool)
        .await?;
        row.try_into()
    }

    /// The live project `id`.
    pub async fn get(
        &self,
        scope: &WorkspaceScope,
        id: ProjectId,
    ) -> Result<Option<Project>, MetaError> {
        let row: Option<ProjectRow> = sqlx::query_as(concat!(
            "SELECT ",
            project_columns!(),
            " FROM projects WHERE workspace_id = $1 AND id = $2 AND deleted_at IS NULL"
        ))
        .bind(scope.workspace_id().as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(self.pool)
        .await?;
        row.map(TryInto::try_into).transpose()
    }

    /// The live project named `name`.
    pub async fn get_by_name(
        &self,
        scope: &WorkspaceScope,
        name: &str,
    ) -> Result<Option<Project>, MetaError> {
        let row: Option<ProjectRow> = sqlx::query_as(concat!(
            "SELECT ",
            project_columns!(),
            " FROM projects WHERE workspace_id = $1 AND name = $2 AND deleted_at IS NULL"
        ))
        .bind(scope.workspace_id().as_uuid())
        .bind(name)
        .fetch_optional(self.pool)
        .await?;
        row.map(TryInto::try_into).transpose()
    }

    /// The live tracing or experiment project named `name`, created as a
    /// tracing project if there is none, as LangSmith does for runs that
    /// name an unknown project. Concurrent calls return the same project.
    pub async fn get_or_create(
        &self,
        scope: &WorkspaceScope,
        name: &str,
    ) -> Result<Project, MetaError> {
        for _ in 0..GET_OR_CREATE_ATTEMPTS {
            let created: Option<ProjectRow> = sqlx::query_as(concat!(
                "INSERT INTO projects (workspace_id, name) VALUES ($1, $2) \
                 ON CONFLICT (workspace_id, name) WHERE deleted_at IS NULL DO NOTHING \
                 RETURNING ",
                project_columns!()
            ))
            .bind(scope.workspace_id().as_uuid())
            .bind(name)
            .fetch_optional(self.pool)
            .await?;
            if let Some(row) = created {
                return row.try_into();
            }
            // Another project has the name; it may be deleted before we
            // read it, in which case the insert is tried again.
            if let Some(project) = self.get_by_name(scope, name).await? {
                return Ok(project);
            }
        }
        Err(MetaError::Conflict {
            constraint: Some(PROJECT_NAME_CONSTRAINT.to_owned()),
        })
    }

    /// A page of live projects, newest first. `limit` is checked by the
    /// caller ([`orrery_core::page::validate_limit`]).
    pub async fn list(
        &self,
        scope: &WorkspaceScope,
        filter: &ProjectFilter,
        limit: u32,
        cursor: Option<&str>,
    ) -> Result<Page<Project>, MetaError> {
        let after = cursor.map(Cursor::decode).transpose()?;
        let rows: Vec<ProjectRow> = sqlx::query_as(concat!(
            "SELECT ",
            project_columns!(),
            " FROM projects \
             WHERE workspace_id = $1 AND deleted_at IS NULL \
             AND ($2::text IS NULL OR kind = $2) \
             AND ($3::text IS NULL OR strpos(lower(name), lower($3)) > 0) \
             AND ($4::uuid IS NULL OR reference_dataset_id = $4) \
             AND ($5::timestamptz IS NULL OR (created_at, id) < ($5, $6)) \
             ORDER BY created_at DESC, id DESC \
             LIMIT $7"
        ))
        .bind(scope.workspace_id().as_uuid())
        .bind(filter.kind.map(ProjectKind::as_str))
        .bind(filter.name_contains.as_deref())
        .bind(filter.reference_dataset_id.map(|id| id.as_uuid()))
        .bind(after.map(|c| c.created_at.to_datetime()))
        .bind(after.map(|c| c.id))
        .bind(i64::from(limit) + 1)
        .fetch_all(self.pool)
        .await?;
        let projects = rows
            .into_iter()
            .map(Project::try_from)
            .collect::<Result<Vec<_>, _>>()?;
        let (items, next_cursor) = paginate(projects, limit, |project| Cursor {
            created_at: project.created_at,
            id: project.id.as_uuid(),
        });
        Ok(Page { items, next_cursor })
    }

    /// Applies `update` to the live project `id`; `None` if there is no
    /// such project. Fails with [`MetaError::Conflict`] when the new name
    /// is taken.
    pub async fn update(
        &self,
        scope: &WorkspaceScope,
        id: ProjectId,
        update: ProjectUpdate,
    ) -> Result<Option<Project>, MetaError> {
        let (set_description, description) = patch_columns(update.description);
        let (set_end_time, end_time) = patch_columns(update.end_time);
        let (set_ttl, ttl) = patch_columns(update.heartbeat_ttl_seconds);
        let ttl = ttl.map(ttl_column).transpose()?;
        let row: Option<ProjectRow> = sqlx::query_as(concat!(
            "UPDATE projects SET \
             name = coalesce($3, name), \
             description = CASE WHEN $4 THEN $5 ELSE description END, \
             extra = coalesce($6, extra), \
             end_time = CASE WHEN $7 THEN $8 ELSE end_time END, \
             heartbeat_ttl_seconds = CASE WHEN $9 THEN $10 ELSE heartbeat_ttl_seconds END, \
             reference_dataset_version = coalesce($11, reference_dataset_version), \
             updated_at = now() \
             WHERE workspace_id = $1 AND id = $2 AND deleted_at IS NULL \
             RETURNING ",
            project_columns!()
        ))
        .bind(scope.workspace_id().as_uuid())
        .bind(id.as_uuid())
        .bind(update.name)
        .bind(set_description)
        .bind(description)
        .bind(update.extra.map(|extra| Json(object_without_nul(extra))))
        .bind(set_end_time)
        .bind(end_time.map(Timestamp::to_datetime))
        .bind(set_ttl)
        .bind(ttl)
        .bind(update.reference_dataset_version)
        .fetch_optional(self.pool)
        .await?;
        row.map(TryInto::try_into).transpose()
    }

    /// Deletes the live project `id` (its name becomes free); `false` if
    /// there is no such project. Its runs are deleted from the trace store
    /// separately.
    pub async fn delete(&self, scope: &WorkspaceScope, id: ProjectId) -> Result<bool, MetaError> {
        let result = sqlx::query(
            "UPDATE projects SET deleted_at = now(), updated_at = now() \
             WHERE workspace_id = $1 AND id = $2 AND deleted_at IS NULL",
        )
        .bind(scope.workspace_id().as_uuid())
        .bind(id.as_uuid())
        .execute(self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }
}

/// A merge-patch field as two bind values: whether to write the column,
/// and the value to write (NULL clears it).
fn patch_columns<T>(patch: Patch<T>) -> (bool, Option<T>) {
    match patch {
        Patch::Unchanged => (false, None),
        Patch::Clear => (true, None),
        Patch::Set(value) => (true, Some(value)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_round_trip() {
        for kind in [ProjectKind::Tracing, ProjectKind::Experiment] {
            assert_eq!(ProjectKind::parse(kind.as_str()).unwrap(), kind);
        }
        assert!(matches!(
            ProjectKind::parse("other"),
            Err(MetaError::Corrupt(_))
        ));
    }

    #[test]
    fn patches_become_bind_values() {
        assert_eq!(patch_columns::<u32>(Patch::Unchanged), (false, None));
        assert_eq!(patch_columns::<u32>(Patch::Clear), (true, None));
        assert_eq!(patch_columns(Patch::Set(3_u32)), (true, Some(3)));
        assert!(ttl_column(u32::MAX).is_err());
        assert_eq!(ttl_column(60).unwrap(), 60);
    }
}
