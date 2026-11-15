//! Datasets, their versions and version tags
//! (`docs/contracts/data-model.md` section 11).
//!
//! Every query is scoped to one workspace and sees only live datasets: a
//! deleted dataset keeps its row (experiments keep their link to it), but
//! its name is free again and nothing else reads it. A dataset's version
//! is created by each write of its examples ([`crate::Examples`]); its
//! `created_at` is the version's `as_of`. "As of" a time means the newest
//! version created at or before it, for reads and for setting a tag alike.

use std::collections::HashMap;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Utc};
use orrery_core::dataset::{DataType, LATEST_TAG, VersionRef};
use orrery_core::ids::{DatasetId, WorkspaceId, WorkspaceScope};
use orrery_core::page::{MAX_CURSOR_LEN, Page};
use orrery_core::patch::Patch;
use orrery_core::time::Timestamp;
use serde_json::{Map, Value};
use sqlx::PgPool;
use sqlx::postgres::{PgArguments, Postgres};
use sqlx::query::QueryAs;
use sqlx::types::Json;
use uuid::Uuid;

use crate::cursor::{Cursor, paginate};
use crate::error::MetaError;
use crate::json::{jsonb_object, jsonb_value};
use crate::rows::{optional_timestamp, timestamp};

/// The unique index on live dataset names within a workspace.
pub const DATASET_NAME_CONSTRAINT: &str = "datasets_name_idx";

/// A dataset.
#[derive(Clone, Debug, PartialEq)]
pub struct Dataset {
    /// Its id.
    pub id: DatasetId,
    /// Its workspace.
    pub workspace_id: WorkspaceId,
    /// Name, unique among the workspace's live datasets.
    pub name: String,
    /// Description.
    pub description: Option<String>,
    /// What its examples hold.
    pub data_type: DataType,
    /// JSON schema of example inputs.
    pub inputs_schema: Option<Value>,
    /// JSON schema of example outputs.
    pub outputs_schema: Option<Value>,
    /// LangSmith's dataset transformations, kept as sent.
    pub transformations: Option<Value>,
    /// User metadata.
    pub metadata: Map<String, Value>,
    /// The newest version; 0 before the first example write.
    pub latest_version: i64,
    /// When the newest version was created.
    pub latest_version_at: Option<Timestamp>,
    /// Examples at the newest version.
    pub example_count: i64,
    /// When it was created.
    pub created_at: Timestamp,
    /// The later of its last change and its newest version.
    pub modified_at: Timestamp,
}

/// A dataset to create.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NewDataset {
    /// Name.
    pub name: String,
    /// Description.
    pub description: Option<String>,
    /// What its examples hold.
    pub data_type: DataType,
    /// JSON schema of example inputs.
    pub inputs_schema: Option<Value>,
    /// JSON schema of example outputs.
    pub outputs_schema: Option<Value>,
    /// LangSmith's dataset transformations.
    pub transformations: Option<Value>,
    /// User metadata.
    pub metadata: Map<String, Value>,
}

/// Changes to a dataset (JSON Merge Patch semantics).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DatasetUpdate {
    /// A new name.
    pub name: Option<String>,
    /// A new description, or clear it.
    pub description: Patch<String>,
    /// A new inputs schema, or clear it.
    pub inputs_schema: Patch<Value>,
    /// A new outputs schema, or clear it.
    pub outputs_schema: Patch<Value>,
    /// New metadata (replaces the old).
    pub metadata: Option<Map<String, Value>>,
}

/// Which datasets to list.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DatasetFilter {
    /// Only these datasets.
    pub ids: Option<Vec<DatasetId>>,
    /// Only the dataset with exactly this name.
    pub name: Option<String>,
    /// Only datasets whose name contains this, ignoring case.
    pub name_contains: Option<String>,
    /// Only datasets of this data type.
    pub data_type: Option<DataType>,
    /// Only datasets whose metadata holds every key of this object with an
    /// equal value (JSON containment).
    pub metadata: Option<Map<String, Value>>,
}

/// What reading a dataset adds from other tables: its experiments and the
/// splits of its examples at the newest version.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DatasetSummary {
    /// Live experiments on it (LangSmith's `session_count`).
    pub experiment_count: i64,
    /// The newest start time of those experiments.
    pub last_experiment_start: Option<Timestamp>,
    /// The splits of its examples at the newest version, sorted.
    pub splits: Vec<String>,
}

/// A version of a dataset.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DatasetVersion {
    /// Its number (from 1).
    pub version: i64,
    /// When it was created: its `as_of`.
    pub created_at: Timestamp,
    /// The tags pointing at it, sorted.
    pub tags: Vec<String>,
}

/// A [`VersionRef`] resolved for one dataset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResolvedVersion {
    /// The version number; 0 before the dataset's first example write
    /// (nothing to read).
    pub version: i64,
    /// Whether it is the dataset's newest version.
    pub latest: bool,
}

#[derive(sqlx::FromRow)]
struct DatasetRow {
    id: Uuid,
    workspace_id: Uuid,
    name: String,
    description: Option<String>,
    data_type: String,
    inputs_schema: Option<Json<Value>>,
    outputs_schema: Option<Json<Value>>,
    transformations: Option<Json<Value>>,
    metadata: Json<Map<String, Value>>,
    latest_version: i64,
    latest_version_at: Option<DateTime<Utc>>,
    example_count: i64,
    created_at: DateTime<Utc>,
    modified_at: DateTime<Utc>,
}

impl TryFrom<DatasetRow> for Dataset {
    type Error = MetaError;

    fn try_from(row: DatasetRow) -> Result<Self, MetaError> {
        Ok(Self {
            id: DatasetId::from_uuid(row.id),
            workspace_id: WorkspaceId::from_uuid(row.workspace_id),
            name: row.name,
            description: row.description,
            data_type: DataType::parse(&row.data_type)
                .ok_or(MetaError::Corrupt("unknown dataset data type"))?,
            inputs_schema: row.inputs_schema.map(|json| json.0),
            outputs_schema: row.outputs_schema.map(|json| json.0),
            transformations: row.transformations.map(|json| json.0),
            metadata: row.metadata.0,
            latest_version: row.latest_version,
            latest_version_at: optional_timestamp(row.latest_version_at),
            example_count: row.example_count,
            created_at: timestamp(row.created_at),
            modified_at: timestamp(row.modified_at),
        })
    }
}

/// The columns of [`DatasetRow`] over `datasets d` joined with its newest
/// version `v`, as a literal for `concat!`.
macro_rules! dataset_columns {
    () => {
        "d.id, d.workspace_id, d.name, d.description, d.data_type, d.inputs_schema, \
         d.outputs_schema, d.transformations, d.metadata, d.latest_version, \
         v.created_at AS latest_version_at, d.example_count, d.created_at, \
         greatest(d.modified_at, v.created_at) AS modified_at"
    };
}

/// `datasets d` with its newest version `v`.
macro_rules! dataset_from {
    () => {
        " FROM datasets d LEFT JOIN dataset_versions v \
          ON v.dataset_id = d.id AND v.version = d.latest_version "
    };
}

/// The rows of a data-modifying `WITH d AS (... RETURNING *)` with their
/// newest version `v`.
macro_rules! written_from {
    () => {
        " FROM d LEFT JOIN dataset_versions v \
          ON v.dataset_id = d.id AND v.version = d.latest_version"
    };
}

/// The conditions of a [`DatasetFilter`] over `$1` (the workspace) to
/// `$6`, bound by [`bind_filter`].
macro_rules! dataset_filter {
    () => {
        "d.workspace_id = $1 AND d.deleted_at IS NULL \
         AND ($2::uuid[] IS NULL OR d.id = ANY($2)) \
         AND ($3::text IS NULL OR d.name = $3) \
         AND ($4::text IS NULL OR strpos(lower(d.name), lower($4)) > 0) \
         AND ($5::text IS NULL OR d.data_type = $5) \
         AND ($6::jsonb IS NULL OR d.metadata @> $6)"
    };
}

fn bind_filter<'q, O>(
    query: QueryAs<'q, Postgres, O, PgArguments>,
    scope: &WorkspaceScope,
    filter: &DatasetFilter,
) -> Result<QueryAs<'q, Postgres, O, PgArguments>, MetaError> {
    let metadata = filter
        .metadata
        .clone()
        .map(|metadata| jsonb_object("metadata", metadata))
        .transpose()?;
    Ok(query
        .bind(scope.workspace_id().as_uuid())
        .bind(
            filter
                .ids
                .as_ref()
                .map(|ids| ids.iter().map(DatasetId::as_uuid).collect::<Vec<_>>()),
        )
        .bind(filter.name.clone())
        .bind(filter.name_contains.clone())
        .bind(filter.data_type.map(DataType::as_str))
        .bind(metadata.map(Json)))
}

/// `field` of a dataset as its `jsonb` column stores it.
fn jsonb(field: &'static str, value: Option<Value>) -> Result<Option<Json<Value>>, MetaError> {
    value
        .map(|value| jsonb_value(field, value).map(Json))
        .transpose()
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

const VERSION_CURSOR: &str = "d1";

/// The cursor after version `version` of a newest-first list.
fn encode_version_cursor(version: i64) -> String {
    URL_SAFE_NO_PAD.encode(format!("{VERSION_CURSOR}:{version}"))
}

fn decode_version_cursor(text: &str) -> Result<i64, MetaError> {
    if text.is_empty() || text.len() > MAX_CURSOR_LEN {
        return Err(MetaError::InvalidCursor);
    }
    let bytes = URL_SAFE_NO_PAD
        .decode(text)
        .map_err(|_| MetaError::InvalidCursor)?;
    let text = std::str::from_utf8(&bytes).map_err(|_| MetaError::InvalidCursor)?;
    crate::cursor::refuse_newer(VERSION_CURSOR, text)?;
    let version = text
        .strip_prefix(VERSION_CURSOR)
        .and_then(|rest| rest.strip_prefix(':'))
        .ok_or(MetaError::InvalidCursor)?;
    let version: i64 = version.parse().map_err(|_| MetaError::InvalidCursor)?;
    if version < 1 {
        return Err(MetaError::InvalidCursor);
    }
    Ok(version)
}

/// A dataset's id, experiment count, newest experiment start and splits.
type SummaryRow = (Uuid, i64, Option<DateTime<Utc>>, Vec<String>);

#[derive(sqlx::FromRow)]
struct VersionRow {
    version: i64,
    created_at: DateTime<Utc>,
    tags: Vec<String>,
}

impl From<VersionRow> for DatasetVersion {
    fn from(row: VersionRow) -> Self {
        Self {
            version: row.version,
            created_at: timestamp(row.created_at),
            tags: row.tags,
        }
    }
}

/// The columns of [`VersionRow`] over `dataset_versions v`.
macro_rules! version_columns {
    () => {
        "v.version, v.created_at, \
         coalesce(array(SELECT t.tag FROM dataset_version_tags t \
           WHERE t.dataset_id = v.dataset_id AND t.version = v.version ORDER BY t.tag), \
           '{}'::text[]) AS tags"
    };
}

/// Datasets of one workspace at a time.
#[derive(Clone, Copy, Debug)]
pub struct Datasets<'a> {
    pool: &'a PgPool,
}

impl<'a> Datasets<'a> {
    pub(crate) const fn new(pool: &'a PgPool) -> Self {
        Self { pool }
    }

    /// Creates a dataset. Fails with [`MetaError::Conflict`] on
    /// [`DATASET_NAME_CONSTRAINT`] when a live dataset has the name.
    pub async fn create(
        &self,
        scope: &WorkspaceScope,
        dataset: NewDataset,
    ) -> Result<Dataset, MetaError> {
        let row: DatasetRow = sqlx::query_as(concat!(
            "WITH d AS (INSERT INTO datasets (workspace_id, name, description, data_type, \
               inputs_schema, outputs_schema, transformations, metadata) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8) RETURNING *) \
             SELECT ",
            dataset_columns!(),
            written_from!()
        ))
        .bind(scope.workspace_id().as_uuid())
        .bind(&dataset.name)
        .bind(dataset.description.map(crate::json::replace_nul))
        .bind(dataset.data_type.as_str())
        .bind(jsonb("inputs_schema", dataset.inputs_schema)?)
        .bind(jsonb("outputs_schema", dataset.outputs_schema)?)
        .bind(jsonb("transformations", dataset.transformations)?)
        .bind(Json(jsonb_object("metadata", dataset.metadata)?))
        .fetch_one(self.pool)
        .await?;
        row.try_into()
    }

    /// The live dataset `id`.
    pub async fn get(
        &self,
        scope: &WorkspaceScope,
        id: DatasetId,
    ) -> Result<Option<Dataset>, MetaError> {
        let row: Option<DatasetRow> = sqlx::query_as(concat!(
            "SELECT ",
            dataset_columns!(),
            dataset_from!(),
            "WHERE d.workspace_id = $1 AND d.id = $2 AND d.deleted_at IS NULL"
        ))
        .bind(scope.workspace_id().as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(self.pool)
        .await?;
        row.map(TryInto::try_into).transpose()
    }

    /// A page of live datasets, newest first. `limit` is checked by the
    /// caller ([`orrery_core::page::validate_limit`]).
    pub async fn list(
        &self,
        scope: &WorkspaceScope,
        filter: &DatasetFilter,
        limit: u32,
        cursor: Option<&str>,
    ) -> Result<Page<Dataset>, MetaError> {
        let after = cursor.map(Cursor::decode).transpose()?;
        let query = sqlx::query_as(concat!(
            "SELECT ",
            dataset_columns!(),
            dataset_from!(),
            "WHERE ",
            dataset_filter!(),
            " AND ($7::timestamptz IS NULL OR (d.created_at, d.id) < ($7, $8)) \
             ORDER BY d.created_at DESC, d.id DESC LIMIT $9"
        ));
        let rows: Vec<DatasetRow> = bind_filter(query, scope, filter)?
            .bind(after.map(|c| c.created_at.to_datetime()))
            .bind(after.map(|c| c.id))
            .bind(i64::from(limit) + 1)
            .fetch_all(self.pool)
            .await?;
        let datasets = rows
            .into_iter()
            .map(Dataset::try_from)
            .collect::<Result<Vec<_>, _>>()?;
        let (items, next_cursor) = paginate(datasets, limit, |dataset| Cursor {
            created_at: dataset.created_at,
            id: dataset.id.as_uuid(),
        });
        Ok(Page { items, next_cursor })
    }

    /// Live datasets, newest first, skipping `offset` of them (LangSmith's
    /// offset pagination). `limit` is checked by the caller.
    pub async fn list_offset(
        &self,
        scope: &WorkspaceScope,
        filter: &DatasetFilter,
        offset: u64,
        limit: u32,
    ) -> Result<Vec<Dataset>, MetaError> {
        let query = sqlx::query_as(concat!(
            "SELECT ",
            dataset_columns!(),
            dataset_from!(),
            "WHERE ",
            dataset_filter!(),
            " ORDER BY d.created_at DESC, d.id DESC OFFSET $7 LIMIT $8"
        ));
        let rows: Vec<DatasetRow> = bind_filter(query, scope, filter)?
            .bind(i64::try_from(offset).unwrap_or(i64::MAX))
            .bind(i64::from(limit))
            .fetch_all(self.pool)
            .await?;
        rows.into_iter().map(Dataset::try_from).collect()
    }

    /// The experiments and splits of each of `ids` (live datasets of the
    /// workspace; others are absent).
    pub async fn summaries(
        &self,
        scope: &WorkspaceScope,
        ids: &[DatasetId],
    ) -> Result<HashMap<DatasetId, DatasetSummary>, MetaError> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let uuids: Vec<Uuid> = ids.iter().map(DatasetId::as_uuid).collect();
        let rows: Vec<SummaryRow> = sqlx::query_as(
            "SELECT d.id, \
               (SELECT count(*) FROM projects p WHERE p.workspace_id = d.workspace_id \
                 AND p.reference_dataset_id = d.id AND p.deleted_at IS NULL), \
               (SELECT max(p.start_time) FROM projects p WHERE p.workspace_id = d.workspace_id \
                 AND p.reference_dataset_id = d.id AND p.deleted_at IS NULL), \
               coalesce(array(SELECT s.split FROM dataset_splits s \
                 WHERE s.dataset_id = d.id ORDER BY s.split), '{}'::text[]) \
             FROM datasets d \
             WHERE d.workspace_id = $1 AND d.id = ANY($2) AND d.deleted_at IS NULL",
        )
        .bind(scope.workspace_id().as_uuid())
        .bind(&uuids)
        .fetch_all(self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(id, experiments, last, splits)| {
                (
                    DatasetId::from_uuid(id),
                    DatasetSummary {
                        experiment_count: experiments,
                        last_experiment_start: optional_timestamp(last),
                        splits,
                    },
                )
            })
            .collect())
    }

    /// Applies `update` to the live dataset `id`; `None` if there is no
    /// such dataset. Fails with [`MetaError::Conflict`] when the new name
    /// is taken.
    pub async fn update(
        &self,
        scope: &WorkspaceScope,
        id: DatasetId,
        update: DatasetUpdate,
    ) -> Result<Option<Dataset>, MetaError> {
        let (set_description, description) = patch_columns(update.description);
        let description = description.map(crate::json::replace_nul);
        let (set_inputs, inputs_schema) = patch_columns(update.inputs_schema);
        let (set_outputs, outputs_schema) = patch_columns(update.outputs_schema);
        let row: Option<DatasetRow> = sqlx::query_as(concat!(
            "WITH d AS (UPDATE datasets SET \
               name = coalesce($3, name), \
               description = CASE WHEN $4 THEN $5 ELSE description END, \
               inputs_schema = CASE WHEN $6 THEN $7 ELSE inputs_schema END, \
               outputs_schema = CASE WHEN $8 THEN $9 ELSE outputs_schema END, \
               metadata = coalesce($10, metadata), \
               modified_at = now() \
             WHERE workspace_id = $1 AND id = $2 AND deleted_at IS NULL RETURNING *) \
             SELECT ",
            dataset_columns!(),
            written_from!()
        ))
        .bind(scope.workspace_id().as_uuid())
        .bind(id.as_uuid())
        .bind(update.name)
        .bind(set_description)
        .bind(description)
        .bind(set_inputs)
        .bind(jsonb("inputs_schema", inputs_schema)?)
        .bind(set_outputs)
        .bind(jsonb("outputs_schema", outputs_schema)?)
        .bind(
            update
                .metadata
                .map(|metadata| jsonb_object("metadata", metadata).map(Json))
                .transpose()?,
        )
        .fetch_optional(self.pool)
        .await?;
        row.map(TryInto::try_into).transpose()
    }

    /// Shares the live dataset row lock with a caller's metadata transaction.
    pub async fn lock_live_with(
        conn: &mut sqlx::PgConnection,
        scope: &WorkspaceScope,
        id: DatasetId,
    ) -> Result<bool, MetaError> {
        let found: Option<Uuid> = sqlx::query_scalar("SELECT id FROM datasets WHERE workspace_id=$1 AND id=$2 AND deleted_at IS NULL FOR SHARE")
            .bind(scope.workspace_id().as_uuid()).bind(id.as_uuid()).fetch_optional(conn).await?;
        Ok(found.is_some())
    }

    /// Locks a live dataset for a caller-owned example write. Acquire this
    /// exclusive lock directly rather than upgrading a shared lock later.
    pub async fn lock_write_with(
        conn: &mut sqlx::PgConnection,
        scope: &WorkspaceScope,
        id: DatasetId,
    ) -> Result<bool, MetaError> {
        let found: Option<Uuid> = sqlx::query_scalar("SELECT id FROM datasets WHERE workspace_id=$1 AND id=$2 AND deleted_at IS NULL FOR UPDATE")
            .bind(scope.workspace_id().as_uuid()).bind(id.as_uuid()).fetch_optional(conn).await?;
        Ok(found.is_some())
    }

    /// Deletes the live dataset `id` (its name becomes free; experiments
    /// keep their link); `false` if there is no such dataset.
    pub async fn delete(&self, scope: &WorkspaceScope, id: DatasetId) -> Result<bool, MetaError> {
        let result = sqlx::query(
            "UPDATE datasets SET deleted_at = now(), modified_at = now() \
             WHERE workspace_id = $1 AND id = $2 AND deleted_at IS NULL",
        )
        .bind(scope.workspace_id().as_uuid())
        .bind(id.as_uuid())
        .execute(self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    /// The version `at` names in the live dataset `id`: `None` when the
    /// dataset does not exist or names no such version (an unknown tag or
    /// number). A time before the first version resolves to version 0.
    pub async fn resolve(
        &self,
        scope: &WorkspaceScope,
        id: DatasetId,
        at: &VersionRef,
    ) -> Result<Option<ResolvedVersion>, MetaError> {
        let at = match at {
            VersionRef::Tag(tag) if tag == LATEST_TAG => &VersionRef::Latest,
            other => other,
        };
        let (number, time, tag) = match at {
            VersionRef::Latest => (None, None, None),
            VersionRef::Number(n) => (Some(*n), None, None),
            VersionRef::AsOf(time) => (None, Some(time.to_datetime()), None),
            VersionRef::Tag(tag) => (None, None, Some(tag.as_str())),
        };
        let row: Option<(i64, Option<i64>)> = sqlx::query_as(
            "SELECT d.latest_version, \
               CASE \
                 WHEN $3::bigint IS NOT NULL THEN \
                   (SELECT v.version FROM dataset_versions v \
                    WHERE v.dataset_id = d.id AND v.version = $3) \
                 WHEN $4::timestamptz IS NOT NULL THEN \
                   coalesce((SELECT v.version FROM dataset_versions v \
                    WHERE v.dataset_id = d.id AND v.created_at <= $4 \
                    ORDER BY v.created_at DESC LIMIT 1), 0) \
                 WHEN $5::text IS NOT NULL THEN \
                   (SELECT t.version FROM dataset_version_tags t \
                    WHERE t.dataset_id = d.id AND t.tag = $5) \
                 ELSE d.latest_version \
               END \
             FROM datasets d \
             WHERE d.workspace_id = $1 AND d.id = $2 AND d.deleted_at IS NULL",
        )
        .bind(scope.workspace_id().as_uuid())
        .bind(id.as_uuid())
        .bind(number)
        .bind(time)
        .bind(tag)
        .fetch_optional(self.pool)
        .await?;
        Ok(row.and_then(|(latest, version)| {
            version.map(|version| ResolvedVersion {
                version,
                latest: version == latest,
            })
        }))
    }

    /// Version `version` of the live dataset `id`, with its tags.
    pub async fn version(
        &self,
        scope: &WorkspaceScope,
        id: DatasetId,
        version: i64,
    ) -> Result<Option<DatasetVersion>, MetaError> {
        let row: Option<VersionRow> = sqlx::query_as(concat!(
            "SELECT ",
            version_columns!(),
            " FROM dataset_versions v JOIN datasets d ON d.id = v.dataset_id \
             WHERE d.workspace_id = $1 AND d.id = $2 AND d.deleted_at IS NULL \
               AND v.version = $3"
        ))
        .bind(scope.workspace_id().as_uuid())
        .bind(id.as_uuid())
        .bind(version)
        .fetch_optional(self.pool)
        .await?;
        Ok(row.map(DatasetVersion::from))
    }

    /// Versions of the live dataset `id`, newest first, skipping `offset`
    /// (LangSmith's pagination); with `search`, only versions with a tag
    /// containing it, ignoring case. `None` if there is no such dataset.
    pub async fn versions_offset(
        &self,
        scope: &WorkspaceScope,
        id: DatasetId,
        search: Option<&str>,
        offset: u64,
        limit: u32,
    ) -> Result<Option<Vec<DatasetVersion>>, MetaError> {
        if self.get(scope, id).await?.is_none() {
            return Ok(None);
        }
        let rows: Vec<VersionRow> = sqlx::query_as(concat!(
            "SELECT ",
            version_columns!(),
            " FROM dataset_versions v \
             WHERE v.workspace_id = $1 AND v.dataset_id = $2 \
               AND ($3::text IS NULL OR EXISTS (SELECT 1 FROM dataset_version_tags t \
                 WHERE t.dataset_id = v.dataset_id AND t.version = v.version \
                   AND strpos(lower(t.tag), lower($3)) > 0)) \
             ORDER BY v.version DESC OFFSET $4 LIMIT $5"
        ))
        .bind(scope.workspace_id().as_uuid())
        .bind(id.as_uuid())
        .bind(search)
        .bind(i64::try_from(offset).unwrap_or(i64::MAX))
        .bind(i64::from(limit))
        .fetch_all(self.pool)
        .await?;
        Ok(Some(rows.into_iter().map(DatasetVersion::from).collect()))
    }

    /// A page of the versions of the live dataset `id`, newest first.
    /// `None` if there is no such dataset.
    pub async fn versions(
        &self,
        scope: &WorkspaceScope,
        id: DatasetId,
        limit: u32,
        cursor: Option<&str>,
    ) -> Result<Option<Page<DatasetVersion>>, MetaError> {
        let before = cursor.map(decode_version_cursor).transpose()?;
        if self.get(scope, id).await?.is_none() {
            return Ok(None);
        }
        let rows: Vec<VersionRow> = sqlx::query_as(concat!(
            "SELECT ",
            version_columns!(),
            " FROM dataset_versions v \
             WHERE v.workspace_id = $1 AND v.dataset_id = $2 \
               AND ($3::bigint IS NULL OR v.version < $3) \
             ORDER BY v.version DESC LIMIT $4"
        ))
        .bind(scope.workspace_id().as_uuid())
        .bind(id.as_uuid())
        .bind(before)
        .bind(i64::from(limit) + 1)
        .fetch_all(self.pool)
        .await?;
        let mut items: Vec<DatasetVersion> = rows.into_iter().map(DatasetVersion::from).collect();
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        let next_cursor = if items.len() > limit {
            items.truncate(limit);
            items.last().map(|v| encode_version_cursor(v.version))
        } else {
            None
        };
        Ok(Some(Page { items, next_cursor }))
    }

    /// Points `tag` (checked by the caller) of the live dataset `id` at
    /// `version`, moving it if it pointed elsewhere. `None` when the
    /// dataset or the version does not exist.
    pub async fn put_tag(
        &self,
        scope: &WorkspaceScope,
        id: DatasetId,
        tag: &str,
        version: i64,
    ) -> Result<Option<DatasetVersion>, MetaError> {
        let tagged: Option<(i64,)> = sqlx::query_as(
            "INSERT INTO dataset_version_tags (dataset_id, tag, version, workspace_id) \
             SELECT v.dataset_id, $3, v.version, v.workspace_id \
             FROM dataset_versions v JOIN datasets d ON d.id = v.dataset_id \
             WHERE d.workspace_id = $1 AND d.id = $2 AND d.deleted_at IS NULL \
               AND v.version = $4 \
             ON CONFLICT (dataset_id, tag) DO UPDATE \
               SET version = excluded.version, updated_at = now() \
             RETURNING version",
        )
        .bind(scope.workspace_id().as_uuid())
        .bind(id.as_uuid())
        .bind(tag)
        .bind(version)
        .fetch_optional(self.pool)
        .await?;
        match tagged {
            Some((version,)) => self.version(scope, id, version).await,
            None => Ok(None),
        }
    }

    /// Deletes `tag` of the live dataset `id`; `false` if it has no such
    /// tag.
    pub async fn delete_tag(
        &self,
        scope: &WorkspaceScope,
        id: DatasetId,
        tag: &str,
    ) -> Result<bool, MetaError> {
        let result = sqlx::query(
            "DELETE FROM dataset_version_tags t USING datasets d \
             WHERE d.id = t.dataset_id AND d.workspace_id = $1 AND d.id = $2 \
               AND d.deleted_at IS NULL AND t.tag = $3",
        )
        .bind(scope.workspace_id().as_uuid())
        .bind(id.as_uuid())
        .bind(tag)
        .execute(self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_version_cursor_of_a_newer_version_is_refused_as_such() {
        assert!(matches!(
            decode_version_cursor(&URL_SAFE_NO_PAD.encode("d2:3")),
            Err(MetaError::CursorVersionUnsupported)
        ));
    }

    #[test]
    fn version_cursors_round_trip() {
        assert_eq!(
            decode_version_cursor(&encode_version_cursor(42)).unwrap(),
            42
        );
        for bad in [
            String::new(),
            "!!".to_owned(),
            URL_SAFE_NO_PAD.encode("d1:0"),
            URL_SAFE_NO_PAD.encode("d1:x"),
            URL_SAFE_NO_PAD.encode("m1:3"),
            "a".repeat(MAX_CURSOR_LEN + 1),
        ] {
            assert!(
                matches!(decode_version_cursor(&bad), Err(MetaError::InvalidCursor)),
                "{bad}"
            );
        }
    }

    #[test]
    fn patches_become_bind_values() {
        assert_eq!(patch_columns::<u8>(Patch::Unchanged), (false, None));
        assert_eq!(patch_columns::<u8>(Patch::Clear), (true, None));
        assert_eq!(patch_columns(Patch::Set(1_u8)), (true, Some(1)));
        assert_eq!(jsonb("metadata", None).unwrap(), None);
    }
}
