//! Projects: tracing projects and experiments (LangSmith "sessions").
//!
//! Every query is scoped to one workspace. Project ids are unique per
//! workspace, not globally, because the LangSmith SDK may supply them;
//! names are unique among a workspace's live (not deleted) projects. An
//! experiment is a project that references the dataset (and version) it
//! ran on (`docs/contracts/data-model.md` section 11). Runs themselves
//! live in the trace store.

use chrono::{DateTime, Utc};
use orrery_core::dataset::parse_time;
use orrery_core::ids::{DatasetId, ProjectId, WorkspaceId, WorkspaceScope};
use orrery_core::page::Page;
use orrery_core::patch::Patch;
use orrery_core::time::Timestamp;
use serde_json::{Map, Value};
use sqlx::postgres::{PgArguments, Postgres};
use sqlx::query::QueryAs;
use sqlx::types::Json;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::cursor::{Cursor, paginate};
use crate::error::MetaError;
use crate::json::jsonb_object;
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
/// The key of `extra` that orrery owns: experiment progress hints
/// (`docs/contracts/langsmith-compat.md` section 5). Replacing `extra`
/// keeps the stored value and ignores one sent with the new `extra`.
pub const PROGRESS_KEY: &str = "__progress";
/// The key of [`PROGRESS_KEY`] where an update with
/// [`ProjectUpdate::mark_ended`] records its time: the SDK has ended the
/// experiment (`docs/contracts/data-model.md` section 11).
pub const ENDED_AT_KEY: &str = "ended_at";
/// The key of `extra.metadata` where the SDK records the dataset version
/// an experiment ran on, as a time.
pub const DATASET_VERSION_KEY: &str = "dataset_version";

/// What a project name means now ([`Projects::name_state`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NameState {
    /// The live project of that name.
    pub live: Option<ProjectId>,
    /// When a project of that name was last deleted.
    pub deleted_at: Option<Timestamp>,
}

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

    /// The `metadata` object of `extra`, if it is one.
    pub fn metadata(&self) -> Option<&Map<String, Value>> {
        self.extra.get("metadata").and_then(Value::as_object)
    }

    /// The progress hints orrery keeps in `extra` ([`PROGRESS_KEY`]), if
    /// it is an object.
    pub fn progress(&self) -> Option<&Map<String, Value>> {
        self.extra.get(PROGRESS_KEY).and_then(Value::as_object)
    }

    /// When the SDK ended the experiment ([`ENDED_AT_KEY`]).
    pub fn ended_at(&self) -> Option<Timestamp> {
        self.progress()
            .and_then(|progress| progress.get(ENDED_AT_KEY))
            .and_then(Value::as_str)
            .and_then(parse_time)
    }
}

/// The dataset an experiment runs on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExperimentDataset {
    /// The dataset: a live dataset of the workspace.
    pub dataset_id: DatasetId,
    /// The version it runs on; the dataset's latest version when `None`
    /// (none while the dataset has no version).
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
    /// A new `extra` object: replaces the old one, except its
    /// [`PROGRESS_KEY`], which is kept.
    pub extra: Option<Map<String, Value>>,
    /// A new `extra.metadata` object (applied after `extra`); the other
    /// keys of `extra` are kept.
    pub metadata: Option<Map<String, Value>>,
    /// A new end time, or clear it.
    pub end_time: Patch<Timestamp>,
    /// A new heartbeat TTL, or clear it.
    pub heartbeat_ttl_seconds: Patch<u32>,
    /// The dataset version an experiment ran on (experiments only). When
    /// `None` and the update sets `extra.metadata.dataset_version` to a
    /// time ([`ProjectUpdate::dataset_version_time`]), an experiment's
    /// version becomes the newest one of its dataset created at or before
    /// that time (unchanged when there is none).
    pub reference_dataset_version: Option<i64>,
    /// Records the update's time as `extra.__progress.ended_at`
    /// ([`ENDED_AT_KEY`]; experiments only): the SDK's final PATCH.
    pub mark_ended: bool,
}

impl ProjectUpdate {
    /// The time the update sets `extra.metadata.dataset_version` to: from
    /// `metadata`, which applies last, else from `extra`. `None` when the
    /// update does not set it or it is no time.
    pub fn dataset_version_time(&self) -> Option<Timestamp> {
        let metadata = match &self.metadata {
            Some(metadata) => Some(metadata),
            None => self
                .extra
                .as_ref()
                .and_then(|extra| extra.get("metadata"))
                .and_then(Value::as_object),
        };
        metadata
            .and_then(|metadata| metadata.get(DATASET_VERSION_KEY))
            .and_then(Value::as_str)
            .and_then(parse_time)
    }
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
    /// Only these projects.
    pub ids: Option<Vec<ProjectId>>,
    /// Only the project with exactly this name.
    pub name: Option<String>,
    /// Only projects without (`true`) or with (`false`) a reference
    /// dataset.
    pub reference_free: Option<bool>,
    /// Only projects whose `extra.metadata` holds every key of this object
    /// with an equal value (JSON containment).
    pub metadata: Option<Map<String, Value>>,
}

/// The conditions of a [`ProjectFilter`], over `$1` (the workspace) to
/// `$8`, bound by [`bind_filter`].
macro_rules! project_filter {
    () => {
        "workspace_id = $1 AND deleted_at IS NULL \
         AND ($2::text IS NULL OR kind = $2) \
         AND ($3::text IS NULL OR strpos(lower(name), lower($3)) > 0) \
         AND ($4::uuid IS NULL OR reference_dataset_id = $4) \
         AND ($5::uuid[] IS NULL OR id = ANY($5)) \
         AND ($6::text IS NULL OR name = $6) \
         AND ($7::bool IS NULL OR (reference_dataset_id IS NULL) = $7) \
         AND ($8::jsonb IS NULL OR coalesce(extra -> 'metadata', '{}'::jsonb) @> $8)"
    };
}

/// Binds `$1` to `$8` of [`project_filter`].
fn bind_filter<'q, O>(
    query: QueryAs<'q, Postgres, O, PgArguments>,
    scope: &WorkspaceScope,
    filter: &ProjectFilter,
) -> Result<QueryAs<'q, Postgres, O, PgArguments>, MetaError> {
    let metadata = filter
        .metadata
        .clone()
        .map(|metadata| jsonb_object("metadata", metadata))
        .transpose()?;
    Ok(query
        .bind(scope.workspace_id().as_uuid())
        .bind(filter.kind.map(ProjectKind::as_str))
        .bind(filter.name_contains.clone())
        .bind(filter.reference_dataset_id.map(|id| id.as_uuid()))
        .bind(
            filter
                .ids
                .as_ref()
                .map(|ids| ids.iter().map(ProjectId::as_uuid).collect::<Vec<_>>()),
        )
        .bind(filter.name.clone())
        .bind(filter.reference_free)
        .bind(metadata.map(Json)))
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
    /// with [`MetaError::MissingReference`] when an experiment's dataset is
    /// not a live dataset of the workspace
    /// ([`PROJECT_DATASET_CONSTRAINT`]) or its version does not exist
    /// ([`PROJECT_DATASET_VERSION_CONSTRAINT`]). An experiment without a
    /// version records the dataset's latest one.
    pub async fn create(
        &self,
        scope: &WorkspaceScope,
        project: NewProject,
    ) -> Result<Project, MetaError> {
        let mut conn = self.pool.acquire().await?;
        Self::create_with(&mut conn, scope, project).await
    }

    /// [`Projects::create`] within the caller's transaction (orrery's
    /// runner creates an experiment with its runner row and first jobs).
    pub async fn create_with(
        conn: &mut PgConnection,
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
        // The dataset is read in the statement: a deleted one (whose row
        // the foreign key would accept) inserts nothing.
        let row: Option<ProjectRow> = sqlx::query_as(concat!(
            "INSERT INTO projects (id, workspace_id, name, description, kind, extra, \
             reference_dataset_id, reference_dataset_version, start_time, end_time, \
             heartbeat_ttl_seconds) \
             SELECT $1, $2, $3, $4, $5, $6, $7, \
               CASE WHEN $7::uuid IS NOT NULL THEN coalesce($8::bigint, \
                 (SELECT nullif(d.latest_version, 0) FROM datasets d \
                  WHERE d.id = $7 AND d.workspace_id = $2)) END, \
               coalesce($9, now()), $10, $11 \
             WHERE $7::uuid IS NULL OR EXISTS (SELECT 1 FROM datasets d \
               WHERE d.id = $7 AND d.workspace_id = $2 AND d.deleted_at IS NULL) \
             RETURNING ",
            project_columns!()
        ))
        .bind(id.as_uuid())
        .bind(scope.workspace_id().as_uuid())
        .bind(&project.name)
        .bind(project.description.clone().map(crate::json::replace_nul))
        .bind(kind.as_str())
        .bind(Json(jsonb_object("extra", project.extra)?))
        .bind(dataset)
        .bind(version)
        .bind(project.start_time.map(Timestamp::to_datetime))
        .bind(project.end_time.map(Timestamp::to_datetime))
        .bind(ttl)
        .fetch_optional(&mut *conn)
        .await?;
        row.ok_or_else(|| MetaError::MissingReference {
            constraint: Some(PROJECT_DATASET_CONSTRAINT.to_owned()),
        })?
        .try_into()
    }

    /// Checks and share-locks a live project using the caller's transaction.
    /// Annotation reviews use this without acquiring a second connection.
    pub async fn exists_with(
        conn: &mut sqlx::PgConnection,
        scope: &WorkspaceScope,
        id: ProjectId,
    ) -> Result<bool, MetaError> {
        let row: Option<Uuid> = sqlx::query_scalar("SELECT id FROM projects WHERE workspace_id=$1 AND id=$2 AND deleted_at IS NULL FOR SHARE")
            .bind(scope.workspace_id().as_uuid()).bind(id.as_uuid()).fetch_optional(conn).await?;
        Ok(row.is_some())
    }

    /// Whether the project exists, a deleted (tombstoned) one included: a
    /// deleted project's runs stay in the trace store until a delete names
    /// them, so a trace delete must still reach them.
    pub async fn exists_or_deleted(
        &self,
        scope: &WorkspaceScope,
        id: ProjectId,
    ) -> Result<bool, MetaError> {
        let row: Option<(i32,)> =
            sqlx::query_as("SELECT 1 FROM projects WHERE workspace_id = $1 AND id = $2")
                .bind(scope.workspace_id().as_uuid())
                .bind(id.as_uuid())
                .fetch_optional(self.pool)
                .await?;
        Ok(row.is_some())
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

    /// The live experiments of dataset `dataset_id`, at most `limit`, the
    /// most recently created first (what a dataset rule follows).
    pub async fn experiments_of(
        &self,
        scope: &WorkspaceScope,
        dataset_id: DatasetId,
        limit: usize,
    ) -> Result<Vec<ProjectId>, MetaError> {
        let ids: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM projects \
             WHERE workspace_id = $1 AND reference_dataset_id = $2 AND deleted_at IS NULL \
             ORDER BY created_at DESC, id DESC LIMIT $3",
        )
        .bind(scope.workspace_id().as_uuid())
        .bind(dataset_id.as_uuid())
        .bind(i64::try_from(limit).unwrap_or(i64::MAX))
        .fetch_all(self.pool)
        .await?;
        Ok(ids.into_iter().map(ProjectId::from_uuid).collect())
    }

    /// The live experiment of dataset `dataset_id` with the smallest id
    /// after `after` (a backfill walks them in id order).
    pub async fn next_experiment(
        &self,
        scope: &WorkspaceScope,
        dataset_id: DatasetId,
        after: Option<ProjectId>,
    ) -> Result<Option<ProjectId>, MetaError> {
        let id: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM projects \
             WHERE workspace_id = $1 AND reference_dataset_id = $2 AND deleted_at IS NULL \
               AND ($3::uuid IS NULL OR id > $3) \
             ORDER BY id LIMIT 1",
        )
        .bind(scope.workspace_id().as_uuid())
        .bind(dataset_id.as_uuid())
        .bind(after.map(|id| id.as_uuid()))
        .fetch_optional(self.pool)
        .await?;
        Ok(id.map(ProjectId::from_uuid))
    }

    /// The dataset and version of each experiment among `ids` (at most
    /// 10,000); other projects are absent.
    pub async fn experiment_datasets(
        &self,
        scope: &WorkspaceScope,
        ids: &[ProjectId],
    ) -> Result<std::collections::HashMap<ProjectId, (DatasetId, Option<i64>)>, MetaError> {
        if ids.is_empty() {
            return Ok(std::collections::HashMap::new());
        }
        let ids: Vec<Uuid> = ids.iter().take(10_000).map(ProjectId::as_uuid).collect();
        let rows: Vec<(Uuid, Uuid, Option<i64>)> = sqlx::query_as(
            "SELECT id, reference_dataset_id, reference_dataset_version FROM projects \
             WHERE workspace_id = $1 AND id = ANY($2) AND reference_dataset_id IS NOT NULL",
        )
        .bind(scope.workspace_id().as_uuid())
        .bind(&ids)
        .fetch_all(self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(id, dataset, version)| {
                (
                    ProjectId::from_uuid(id),
                    (DatasetId::from_uuid(dataset), version),
                )
            })
            .collect())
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

    /// What `name` means now: its live project and when a project of that
    /// name was last deleted. Read-only; never creates a project.
    pub async fn name_state(
        &self,
        scope: &WorkspaceScope,
        name: &str,
    ) -> Result<NameState, MetaError> {
        let (live, deleted_at): (Option<Uuid>, Option<DateTime<Utc>>) = sqlx::query_as(
            "SELECT (SELECT id FROM projects \
                     WHERE workspace_id = $1 AND name = $2 AND deleted_at IS NULL), \
                    (SELECT max(deleted_at) FROM projects \
                     WHERE workspace_id = $1 AND name = $2 AND deleted_at IS NOT NULL)",
        )
        .bind(scope.workspace_id().as_uuid())
        .bind(name)
        .fetch_one(self.pool)
        .await?;
        Ok(NameState {
            live: live.map(ProjectId::from_uuid),
            deleted_at: optional_timestamp(deleted_at),
        })
    }

    /// Whether `id` is a deleted project that was named `name`.
    pub async fn is_tombstone_of(
        &self,
        scope: &WorkspaceScope,
        id: ProjectId,
        name: &str,
    ) -> Result<bool, MetaError> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM projects WHERE workspace_id = $1 AND id = $2 \
             AND name = $3 AND deleted_at IS NOT NULL)",
        )
        .bind(scope.workspace_id().as_uuid())
        .bind(id.as_uuid())
        .bind(name)
        .fetch_one(self.pool)
        .await?)
    }

    /// The project a request received at `at` meant by `name`, and whether
    /// it is live: names of live projects are unique, so the same name's
    /// projects follow each other, and the request meant the one not
    /// deleted by then that had the name then, by its current name or one
    /// a rename since replaced (`project_names`, migration 0038). With
    /// none, it is the earliest project that had the name from its creation
    /// on, created after `at`: the one that request created. A project that
    /// took the name by a rename after `at` was not meant. Read-only, for
    /// replay: `None` when no such project exists.
    pub async fn named_at(
        &self,
        scope: &WorkspaceScope,
        name: &str,
        at: Timestamp,
    ) -> Result<Option<(ProjectId, bool)>, MetaError> {
        // `since` NULL: the name was the project's from its creation.
        let row: Option<(Uuid, bool)> = sqlx::query_as(
            "WITH held AS ( \
               SELECT id, created_at, deleted_at, name_since AS since, \
                 NULL::timestamptz AS until \
               FROM projects WHERE workspace_id = $1 AND name = $2 \
               UNION ALL \
               SELECT p.id, p.created_at, p.deleted_at, h.named_at, h.renamed_at \
               FROM project_names h JOIN projects p \
                 ON p.id = h.project_id AND p.workspace_id = h.workspace_id \
               WHERE h.workspace_id = $1 AND h.name = $2) \
             SELECT id, deleted_at IS NULL FROM held \
             WHERE (deleted_at IS NULL OR deleted_at > $3) \
               AND (until IS NULL OR until > $3) AND (since IS NULL OR since <= $3) \
             ORDER BY coalesce(since, created_at) > $3, created_at, id LIMIT 1",
        )
        .bind(scope.workspace_id().as_uuid())
        .bind(name)
        .bind(at.to_datetime())
        .fetch_optional(self.pool)
        .await?;
        Ok(row.map(|(id, live)| (ProjectId::from_uuid(id), live)))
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
        let query = sqlx::query_as(concat!(
            "SELECT ",
            project_columns!(),
            " FROM projects WHERE ",
            project_filter!(),
            " AND ($9::timestamptz IS NULL OR (created_at, id) < ($9, $10)) \
             ORDER BY created_at DESC, id DESC \
             LIMIT $11"
        ));
        let rows: Vec<ProjectRow> = bind_filter(query, scope, filter)?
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

    /// Live projects, newest first, skipping `offset` of them (LangSmith's
    /// offset pagination of `GET /sessions`). `limit` is checked by the
    /// caller.
    pub async fn list_offset(
        &self,
        scope: &WorkspaceScope,
        filter: &ProjectFilter,
        offset: u64,
        limit: u32,
    ) -> Result<Vec<Project>, MetaError> {
        let query = sqlx::query_as(concat!(
            "SELECT ",
            project_columns!(),
            " FROM projects WHERE ",
            project_filter!(),
            " ORDER BY created_at DESC, id DESC OFFSET $9 LIMIT $10"
        ));
        let rows: Vec<ProjectRow> = bind_filter(query, scope, filter)?
            .bind(i64::try_from(offset).unwrap_or(i64::MAX))
            .bind(i64::from(limit))
            .fetch_all(self.pool)
            .await?;
        rows.into_iter().map(Project::try_from).collect()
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
        let version_time = update.dataset_version_time();
        let (set_description, description) = patch_columns(update.description);
        let description = description.map(crate::json::replace_nul);
        let (set_end_time, end_time) = patch_columns(update.end_time);
        let (set_ttl, ttl) = patch_columns(update.heartbeat_ttl_seconds);
        let ttl = ttl.map(ttl_column).transpose()?;
        // The new extra is computed once (`n`), then gets the end mark.
        let row: Option<ProjectRow> = sqlx::query_as(concat!(
            "WITH n AS (SELECT id AS n_id, workspace_id AS n_workspace_id, \
               CASE WHEN $12::jsonb IS NULL THEN (",
            replaced_extra!(),
            ") ELSE jsonb_set((",
            replaced_extra!(),
            "), '{metadata}', $12::jsonb) END AS n_extra \
             FROM projects WHERE workspace_id = $1 AND id = $2 AND deleted_at IS NULL \
             FOR UPDATE) \
             UPDATE projects SET \
             name = coalesce($3, name), \
             description = CASE WHEN $4 THEN $5 ELSE description END, \
             extra = CASE WHEN $14 AND kind = 'experiment' THEN n_extra || \
               jsonb_build_object('__progress', coalesce(n_extra -> '__progress', '{}'::jsonb) \
                 || jsonb_build_object('ended_at', to_jsonb(now()))) \
               ELSE n_extra END, \
             end_time = CASE WHEN $7 THEN $8 ELSE end_time END, \
             heartbeat_ttl_seconds = CASE WHEN $9 THEN $10 ELSE heartbeat_ttl_seconds END, \
             reference_dataset_version = coalesce($11, \
               CASE WHEN $13::timestamptz IS NOT NULL AND reference_dataset_id IS NOT NULL THEN \
                 (SELECT max(v.version) FROM dataset_versions v \
                  WHERE v.dataset_id = reference_dataset_id AND v.created_at <= $13) END, \
               reference_dataset_version), \
             updated_at = now() \
             FROM n WHERE workspace_id = n_workspace_id AND id = n_id \
             RETURNING ",
            project_columns!()
        ))
        .bind(scope.workspace_id().as_uuid())
        .bind(id.as_uuid())
        .bind(update.name)
        .bind(set_description)
        .bind(description)
        .bind(
            update
                .extra
                .map(|extra| jsonb_object("extra", extra).map(Json))
                .transpose()?,
        )
        .bind(set_end_time)
        .bind(end_time.map(Timestamp::to_datetime))
        .bind(set_ttl)
        .bind(ttl)
        .bind(update.reference_dataset_version)
        .bind(
            update
                .metadata
                .map(|metadata| jsonb_object("metadata", metadata).map(Json))
                .transpose()?,
        )
        .bind(version_time.map(Timestamp::to_datetime))
        .bind(update.mark_ended)
        .fetch_optional(self.pool)
        .await?;
        row.map(TryInto::try_into).transpose()
    }

    /// Deletes the live project `id` (its name becomes free); `false` if
    /// there is no such project. The deletion fence stops dependent work;
    /// trace/blob history is retained.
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

/// The project's `extra` after replacing it with `$6` (if not NULL),
/// keeping the stored [`PROGRESS_KEY`] and ignoring one in `$6`.
macro_rules! replaced_extra {
    () => {
        "CASE WHEN $6::jsonb IS NULL THEN extra \
         ELSE ($6::jsonb - '__progress') || CASE WHEN extra ? '__progress' \
         THEN jsonb_build_object('__progress', extra -> '__progress') ELSE '{}'::jsonb END END"
    };
}
use replaced_extra;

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
    fn updates_name_the_dataset_version_time_they_set() {
        let object = |value: Value| match value {
            Value::Object(map) => map,
            _ => Map::new(),
        };
        let at = Timestamp::parse("2026-10-28T10:30:00Z").unwrap();
        let in_extra = ProjectUpdate {
            extra: Some(object(serde_json::json!({
                "metadata": {"dataset_version": "2026-10-28 10:30:00+00:00"}
            }))),
            ..ProjectUpdate::default()
        };
        assert_eq!(in_extra.dataset_version_time(), Some(at));
        // metadata applies after extra, so it decides.
        let both = ProjectUpdate {
            metadata: Some(object(serde_json::json!({"dataset_version": "v1"}))),
            ..in_extra.clone()
        };
        assert_eq!(both.dataset_version_time(), None);
        for extra in [
            serde_json::json!({}),
            serde_json::json!({"metadata": []}),
            serde_json::json!({"metadata": {"dataset_version": 5}}),
            serde_json::json!({"metadata": {"dataset_version": null}}),
        ] {
            let update = ProjectUpdate {
                extra: Some(object(extra.clone())),
                ..ProjectUpdate::default()
            };
            assert_eq!(update.dataset_version_time(), None, "{extra}");
        }
        assert_eq!(ProjectUpdate::default().dataset_version_time(), None);
    }

    #[test]
    fn projects_read_their_progress_and_end_mark() {
        let mut project = Project {
            id: ProjectId::new_v7(),
            workspace_id: WorkspaceId::new_v7(),
            name: "e".to_owned(),
            description: None,
            kind: ProjectKind::Experiment,
            extra: Map::new(),
            reference_dataset_id: None,
            reference_dataset_version: None,
            start_time: Timestamp::UNIX_EPOCH,
            end_time: None,
            heartbeat_ttl_seconds: None,
            created_at: Timestamp::UNIX_EPOCH,
            updated_at: Timestamp::UNIX_EPOCH,
        };
        assert_eq!(project.progress(), None);
        assert_eq!(project.ended_at(), None);
        assert_eq!(project.metadata(), None);
        project.extra.insert(
            PROGRESS_KEY.to_owned(),
            serde_json::json!({"ended_at": "2026-10-28T10:30:00.5+00:00"}),
        );
        project
            .extra
            .insert("metadata".to_owned(), serde_json::json!({"a": 1}));
        assert_eq!(
            project.ended_at(),
            Some(Timestamp::parse("2026-10-28T10:30:00.5Z").unwrap())
        );
        assert_eq!(project.metadata().map(Map::len), Some(1));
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
