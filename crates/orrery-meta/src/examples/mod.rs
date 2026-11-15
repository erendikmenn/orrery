//! Dataset examples (`docs/contracts/data-model.md` section 11): a stable
//! `examples` row per example and immutable revisions valid for the
//! dataset versions `[version_from, version_to)`.
//!
//! - **Writes** ([`Examples::write`], [`write`]) apply a request's creates,
//!   updates and deletes of one or more datasets all or nothing, each
//!   dataset's as its next version.
//! - **Reads** select the revisions valid at a version: one example
//!   ([`Examples::get`]), a dataset's examples newest first with filters
//!   ([`Examples::list`]), or examples named by id across datasets
//!   ([`Examples::list_by_ids`]).
//!
//! Inputs and outputs are canonical JSON text, or a pointer to the blob
//! that holds them when they were offloaded; the callers write and read
//! the blobs. Example ids are unique per workspace.

mod write;

use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, Utc};
use orrery_core::ids::{DatasetId, ExampleId, RunId, WorkspaceScope};
use orrery_core::page::Page;
use orrery_core::patch::Patch;
use orrery_core::run::{Attachment, BlobPointer};
use orrery_core::time::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sqlx::PgPool;
use sqlx::types::Json;
use uuid::Uuid;

use crate::cursor::{Cursor, paginate};
use crate::error::MetaError;
use crate::json::jsonb_object;
use crate::rows::timestamp;

pub use write::{DatasetWrite, WriteError, WriteRejection, WrittenVersion};

/// The most examples one write may change, over all its datasets.
pub const MAX_EXAMPLES_PER_WRITE: usize = 20_000;
/// The most examples [`Examples::list_by_ids`] may name.
pub const MAX_EXAMPLE_LOOKUP: usize = 1_000;

/// An example's inputs or outputs as stored: canonical JSON text of an
/// object, or the pointer to the blob that holds it (over 64 KiB).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExampleValue {
    /// The canonical JSON text.
    Inline(String),
    /// The blob holding the canonical JSON text.
    Offloaded(BlobPointer),
}

impl ExampleValue {
    /// The text and pointer columns.
    fn columns(&self) -> (Option<String>, Option<String>) {
        match self {
            Self::Inline(text) => (Some(text.clone()), None),
            Self::Offloaded(pointer) => (None, Some(pointer.to_string())),
        }
    }

    fn from_columns(
        text: Option<String>,
        pointer: Option<String>,
    ) -> Result<Option<Self>, MetaError> {
        match (text, pointer) {
            (Some(text), None) => Ok(Some(Self::Inline(text))),
            (None, Some(pointer)) => pointer
                .parse()
                .map(|pointer| Some(Self::Offloaded(pointer)))
                .map_err(|_| MetaError::Corrupt("an example payload pointer does not parse")),
            (None, None) => Ok(None),
            (Some(_), Some(_)) => Err(MetaError::Corrupt(
                "an example payload is both inline and offloaded",
            )),
        }
    }
}

/// An example as of a version: one revision.
#[derive(Clone, Debug, PartialEq)]
pub struct Example {
    /// Its id.
    pub id: ExampleId,
    /// Its dataset.
    pub dataset_id: DatasetId,
    /// The version the revision was created at.
    pub version: i64,
    /// Inputs.
    pub inputs: ExampleValue,
    /// Reference outputs.
    pub outputs: Option<ExampleValue>,
    /// User metadata.
    pub metadata: Map<String, Value>,
    /// The splits it belongs to (at least one).
    pub splits: Vec<String>,
    /// The run it was made from.
    pub source_run_id: Option<RunId>,
    /// Attachments, by name.
    pub attachments: Vec<Attachment>,
    /// When the example was created.
    pub created_at: Timestamp,
    /// When the revision was created: its version's `as_of`.
    pub modified_at: Timestamp,
}

/// The previews of an example's inputs and reference outputs (the first
/// [`PREVIEW_CHARS`] characters of their JSON text), as a comparison of
/// experiments shows them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExamplePreview {
    /// Inputs; `None` when they are offloaded.
    pub inputs: Option<String>,
    /// Reference outputs; `None` without them or when they are offloaded.
    pub outputs: Option<String>,
}

/// The characters of an example payload [`Examples::previews`] returns.
pub const PREVIEW_CHARS: i32 = 2_048;

/// An attachment as the `attachments` column stores it, under its name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct StoredAttachment {
    blob_key: String,
    content_type: String,
    size_bytes: u64,
    blake3: String,
}

impl StoredAttachment {
    fn of(attachment: &Attachment) -> Self {
        Self {
            blob_key: attachment.blob_key.clone(),
            content_type: attachment.content_type.clone(),
            size_bytes: attachment.size_bytes,
            blake3: attachment.blake3.clone(),
        }
    }

    fn named(self, name: String) -> Attachment {
        Attachment {
            name,
            content_type: self.content_type,
            size_bytes: self.size_bytes,
            blake3: self.blake3,
            blob_key: self.blob_key,
        }
    }
}

/// The `attachments` column of a set of attachments.
fn attachments_column(
    attachments: &BTreeMap<String, Attachment>,
) -> Json<BTreeMap<String, StoredAttachment>> {
    Json(
        attachments
            .iter()
            .map(|(name, attachment)| (name.clone(), StoredAttachment::of(attachment)))
            .collect(),
    )
}

/// An example to create.
#[derive(Clone, Debug, PartialEq)]
pub struct NewExample {
    /// Its id (client-supplied or generated by the caller).
    pub id: ExampleId,
    /// Its creation time; the write's version time when `None`.
    pub created_at: Option<Timestamp>,
    /// Inputs.
    pub inputs: ExampleValue,
    /// Reference outputs.
    pub outputs: Option<ExampleValue>,
    /// User metadata.
    pub metadata: Map<String, Value>,
    /// Its splits ([`orrery_core::dataset::normalize_splits`]).
    pub splits: Vec<String>,
    /// The run it was made from.
    pub source_run_id: Option<RunId>,
    /// Attachments, by name.
    pub attachments: BTreeMap<String, Attachment>,
}

/// Which of an example's attachments an update keeps, besides the ones it
/// adds (LangSmith's `attachments_operations`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeptAttachments {
    /// Kept under their names.
    pub retain: Vec<String>,
    /// Kept under a new name: `(old, new)`.
    pub rename: Vec<(String, String)>,
}

/// Changes to an example: a new revision.
#[derive(Clone, Debug, PartialEq)]
pub struct ExampleUpdate {
    /// The example.
    pub id: ExampleId,
    /// New inputs.
    pub inputs: Option<ExampleValue>,
    /// New outputs, or clear them.
    pub outputs: Patch<ExampleValue>,
    /// New metadata (replaces the old).
    pub metadata: Option<Map<String, Value>>,
    /// New splits.
    pub splits: Option<Vec<String>>,
    /// Attachments added; they replace kept ones of the same name.
    pub added_attachments: BTreeMap<String, Attachment>,
    /// The existing attachments kept: every one when `None`, else only
    /// these (an unknown name refuses the write).
    pub kept_attachments: Option<KeptAttachments>,
}

impl ExampleUpdate {
    /// An update of example `id` that changes nothing yet.
    pub fn of(id: ExampleId) -> Self {
        Self {
            id,
            inputs: None,
            outputs: Patch::Unchanged,
            metadata: None,
            splits: None,
            added_attachments: BTreeMap::new(),
            kept_attachments: None,
        }
    }
}

/// One change of a write.
#[derive(Clone, Debug, PartialEq)]
pub enum ExampleChange {
    /// Create an example, or reopen a deleted one of the same dataset.
    Create(NewExample),
    /// Replace fields of a live example.
    Update(ExampleUpdate),
    /// Delete a live example (its revision is closed; earlier versions
    /// still hold it).
    Delete(ExampleId),
}

impl ExampleChange {
    /// The example it changes.
    pub const fn example_id(&self) -> ExampleId {
        match self {
            Self::Create(example) => example.id,
            Self::Update(update) => update.id,
            Self::Delete(id) => *id,
        }
    }
}

/// Which examples of a version a list returns.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ExampleFilter {
    /// Only these examples.
    pub ids: Option<Vec<ExampleId>>,
    /// Only examples in at least one of these splits.
    pub splits: Option<Vec<String>>,
    /// Only examples whose metadata as read, `dataset_split` included,
    /// holds every key of this object with an equal value.
    pub metadata: Option<Map<String, Value>>,
}

/// How a list is paged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExamplePaging<'a> {
    /// Skip `offset` examples (LangSmith).
    Offset {
        /// Examples skipped.
        offset: u64,
        /// The most examples returned.
        limit: u32,
    },
    /// Continue after a cursor of a previous page (the orrery API).
    Cursor {
        /// The previous page's `next_cursor`.
        cursor: Option<&'a str>,
        /// The most examples returned.
        limit: u32,
    },
}

#[derive(sqlx::FromRow)]
struct RevisionRow {
    example_id: Uuid,
    dataset_id: Uuid,
    version_from: i64,
    inputs: Option<String>,
    inputs_ref: Option<String>,
    outputs: Option<String>,
    outputs_ref: Option<String>,
    /// The `jsonb` as text, parsed with [`orrery_core::json::parse`]: a
    /// write accepts metadata nested up to its 1,000 levels, deeper than
    /// what `sqlx`'s `Json` decoding (`serde_json`, 128 levels) reads.
    metadata: String,
    splits: Vec<String>,
    source_run_id: Option<Uuid>,
    attachments: Json<BTreeMap<String, StoredAttachment>>,
    modified_at: DateTime<Utc>,
    example_created_at: DateTime<Utc>,
}

impl TryFrom<RevisionRow> for Example {
    type Error = MetaError;

    fn try_from(row: RevisionRow) -> Result<Self, MetaError> {
        Ok(Self {
            id: ExampleId::from_uuid(row.example_id),
            dataset_id: DatasetId::from_uuid(row.dataset_id),
            version: row.version_from,
            inputs: ExampleValue::from_columns(row.inputs, row.inputs_ref)?
                .ok_or(MetaError::Corrupt("an example revision has no inputs"))?,
            outputs: ExampleValue::from_columns(row.outputs, row.outputs_ref)?,
            metadata: match orrery_core::json::parse(&row.metadata) {
                Ok(Value::Object(metadata)) => metadata,
                _ => return Err(MetaError::Corrupt("an example's metadata is not an object")),
            },
            splits: row.splits,
            source_run_id: row.source_run_id.map(RunId::from_uuid),
            attachments: row
                .attachments
                .0
                .into_iter()
                .map(|(name, stored)| stored.named(name))
                .collect(),
            created_at: timestamp(row.example_created_at),
            modified_at: timestamp(row.modified_at),
        })
    }
}

/// The columns of [`RevisionRow`] over `example_revisions r`.
macro_rules! revision_columns {
    () => {
        "r.example_id, r.dataset_id, r.version_from, r.inputs, r.inputs_ref, r.outputs, \
         r.outputs_ref, r.metadata::text AS metadata, r.splits, r.source_run_id, r.attachments, \
         r.modified_at, r.example_created_at"
    };
}

/// A page of a dataset's examples in two steps: the keys of the page
/// (`page`, newest first), read from an index alone when the filters
/// allow (`example_revisions_current_order_idx` at the latest version,
/// `example_revisions_order_idx` as of an older one), then the page's rows
/// by primary key.
///
/// The second step joins on the example id and version only: an example
/// never moves to another dataset, so they name one revision, and without
/// a condition on the dataset no index that starts with it can serve the
/// join. With one, a dataset written since `example_revisions` was last
/// analyzed (whose rows the planner then estimates at one) was joined
/// through such an index, reading all of the dataset's revisions for
/// every row of the page.
///
/// `$1` is the workspace, `$2` the dataset, `$3` the ids, `$4` the splits,
/// `$5` the metadata, `$6` the version; `$versions` selects the revisions
/// valid at `$6`, `$metadata` filters by `$5` (or only names it, so an
/// unfiltered page needs no table access), `$paging` orders and cuts.
macro_rules! example_page {
    ($versions:expr, $metadata:expr, $paging:expr) => {
        concat!(
            "WITH page AS (SELECT r.example_id, r.version_from, r.example_created_at \
             FROM example_revisions r WHERE r.dataset_id = $2 AND ",
            $versions,
            " AND ($3::uuid[] IS NULL OR r.example_id = ANY($3)) \
             AND ($4::text[] IS NULL OR r.splits && $4) AND ",
            $metadata,
            $paging,
            ") SELECT ",
            revision_columns!(),
            " FROM page p JOIN example_revisions r ON r.example_id = p.example_id \
             AND r.version_from = p.version_from \
             WHERE r.workspace_id = $1 \
             ORDER BY p.example_created_at DESC, p.example_id DESC"
        )
    };
}

/// The current revisions, as the statement sees them. A write that
/// commits after the version `$6` was resolved as the newest replaces some
/// of them; its revisions are read rather than none, so a page at the
/// latest version never misses an example a concurrent write updated.
macro_rules! current {
    () => {
        "r.version_to IS NULL AND $6::bigint IS NOT NULL"
    };
}

/// The revisions valid at version `$6`.
macro_rules! valid_at {
    () => {
        "r.version_from <= $6 AND (r.version_to IS NULL OR r.version_to > $6)"
    };
}

/// A metadata filter (`$5`).
macro_rules! by_metadata {
    () => {
        "(r.metadata || jsonb_build_object('dataset_split', to_jsonb(r.splits))) @> $5"
    };
}

/// No metadata filter (`$5` is NULL).
macro_rules! any_metadata {
    () => {
        "$5::jsonb IS NULL"
    };
}

/// Newest first, skipping `$7`, at most `$8`.
macro_rules! offset_page {
    () => {
        " ORDER BY r.example_created_at DESC, r.example_id DESC OFFSET $7 LIMIT $8"
    };
}

/// Newest first, the first `$9` (`$7` and `$8` are NULL).
macro_rules! first_page {
    () => {
        " AND $7::timestamptz IS NULL AND $8::uuid IS NULL \
          ORDER BY r.example_created_at DESC, r.example_id DESC LIMIT $9"
    };
}

/// Newest first, at most `$9` after the key (`$7`, `$8`).
macro_rules! next_page {
    () => {
        " AND (r.example_created_at, r.example_id) < ($7, $8) \
          ORDER BY r.example_created_at DESC, r.example_id DESC LIMIT $9"
    };
}

/// How a list query pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PageKind {
    Offset,
    First,
    Next,
}

/// The statement of a page of examples.
fn page_sql(latest: bool, metadata: bool, kind: PageKind) -> &'static str {
    match (latest, metadata, kind) {
        (true, false, PageKind::Offset) => {
            example_page!(current!(), any_metadata!(), offset_page!())
        }
        (true, false, PageKind::First) => example_page!(current!(), any_metadata!(), first_page!()),
        (true, false, PageKind::Next) => example_page!(current!(), any_metadata!(), next_page!()),
        (true, true, PageKind::Offset) => example_page!(current!(), by_metadata!(), offset_page!()),
        (true, true, PageKind::First) => example_page!(current!(), by_metadata!(), first_page!()),
        (true, true, PageKind::Next) => example_page!(current!(), by_metadata!(), next_page!()),
        (false, false, PageKind::Offset) => {
            example_page!(valid_at!(), any_metadata!(), offset_page!())
        }
        (false, false, PageKind::First) => {
            example_page!(valid_at!(), any_metadata!(), first_page!())
        }
        (false, false, PageKind::Next) => example_page!(valid_at!(), any_metadata!(), next_page!()),
        (false, true, PageKind::Offset) => {
            example_page!(valid_at!(), by_metadata!(), offset_page!())
        }
        (false, true, PageKind::First) => example_page!(valid_at!(), by_metadata!(), first_page!()),
        (false, true, PageKind::Next) => example_page!(valid_at!(), by_metadata!(), next_page!()),
    }
}

/// The filters of [`Examples::list_by_ids`] over `$3` (ids), `$4`
/// (splits) and `$5` (metadata).
macro_rules! revision_filter {
    () => {
        " AND ($3::uuid[] IS NULL OR r.example_id = ANY($3)) \
          AND ($4::text[] IS NULL OR r.splits && $4) \
          AND ($5::jsonb IS NULL OR (r.metadata || jsonb_build_object('dataset_split', to_jsonb(r.splits))) @> $5)"
    };
}

/// The bind values of an [`ExampleFilter`].
type FilterBinds = (
    Option<Vec<Uuid>>,
    Option<Vec<String>>,
    Option<Json<Map<String, Value>>>,
);

fn filter_binds(filter: &ExampleFilter) -> Result<FilterBinds, MetaError> {
    Ok((
        filter
            .ids
            .as_ref()
            .map(|ids| ids.iter().map(ExampleId::as_uuid).collect()),
        filter.splits.clone(),
        filter
            .metadata
            .clone()
            .map(|metadata| jsonb_object("metadata", metadata).map(Json))
            .transpose()?,
    ))
}

/// The examples repository.
#[derive(Clone, Copy, Debug)]
pub struct Examples<'a> {
    pool: &'a PgPool,
}

impl<'a> Examples<'a> {
    pub(crate) const fn new(pool: &'a PgPool) -> Self {
        Self { pool }
    }

    /// Applies `writes` (one per dataset) all or nothing: each dataset's
    /// changes become its next version. See [`write`].
    ///
    /// Counted and timed as the store operation `examples_write`
    /// (`orrery_store_queries_total`), with the outcome `ok`, `rejected`
    /// or the kind of failure.
    pub async fn write(
        &self,
        scope: &WorkspaceScope,
        writes: Vec<DatasetWrite>,
    ) -> Result<Vec<WrittenVersion>, WriteError> {
        let started = std::time::Instant::now();
        let result = write::apply(self.pool, scope, writes).await;
        let outcome = match &result {
            Ok(_) => "ok",
            Err(WriteError::Rejected(_)) => "rejected",
            Err(WriteError::Store(MetaError::Unavailable(_))) => "unavailable",
            Err(WriteError::Store(_)) => "error",
        };
        orrery_core::metrics::metrics().store_query("examples_write", outcome, started.elapsed());
        result
    }

    /// Writes revisions using the caller's transaction without committing it.
    /// The caller must roll back on any error. Dataset locks are acquired in ID
    /// order and remain held through the caller's related metadata changes.
    pub async fn write_with(
        tx: &mut crate::Transaction<'_>,
        scope: &WorkspaceScope,
        writes: Vec<DatasetWrite>,
    ) -> Result<Vec<WrittenVersion>, WriteError> {
        write::apply_with(tx, scope, writes).await
    }

    /// Which of `uploads` (an example and the write request that uploaded
    /// a blob of it, at most [`MAX_EXAMPLE_LOOKUP`]) a revision of the
    /// example in the workspace still points to, in any version: the
    /// orphaned-blob sweep deletes the blobs of the others.
    pub async fn referenced_uploads(
        &self,
        scope: &WorkspaceScope,
        uploads: &[(ExampleId, Uuid)],
    ) -> Result<std::collections::HashSet<(ExampleId, Uuid)>, MetaError> {
        if uploads.len() > MAX_EXAMPLE_LOOKUP {
            return Err(MetaError::Invalid {
                constraint: Some("example lookup size".to_owned()),
            });
        }
        let examples: Vec<Uuid> = uploads.iter().map(|(e, _)| e.as_uuid()).collect();
        let ids: Vec<String> = uploads
            .iter()
            .map(|(_, u)| format!("/{}/", u.as_hyphenated()))
            .collect();
        // A pointer holds the key, which holds `/{upload}/`.
        let rows: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT u.example_id, u.marker FROM unnest($2::uuid[], $3::text[]) AS u(example_id, marker) \
             WHERE EXISTS (SELECT 1 FROM example_revisions r \
                           WHERE r.example_id = u.example_id AND r.workspace_id = $1 \
                             AND (strpos(coalesce(r.inputs_ref, ''), u.marker) > 0 \
                                  OR strpos(coalesce(r.outputs_ref, ''), u.marker) > 0 \
                                  OR strpos(r.attachments::text, u.marker) > 0))",
        )
        .bind(scope.workspace_id().as_uuid())
        .bind(&examples)
        .bind(&ids)
        .fetch_all(self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(example, marker)| {
                let upload = Uuid::try_parse(marker.trim_matches('/')).ok()?;
                Some((ExampleId::from_uuid(example), upload))
            })
            .collect())
    }

    /// The live dataset of example `id`, if the example exists (live or
    /// deleted) in a live dataset of the workspace.
    pub async fn dataset_of(
        &self,
        scope: &WorkspaceScope,
        id: ExampleId,
    ) -> Result<Option<DatasetId>, MetaError> {
        let row: Option<(Uuid,)> = sqlx::query_as(
            "SELECT e.dataset_id FROM examples e \
             JOIN datasets d ON d.id = e.dataset_id AND d.deleted_at IS NULL \
             WHERE e.workspace_id = $1 AND e.id = $2",
        )
        .bind(scope.workspace_id().as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(self.pool)
        .await?;
        Ok(row.map(|(id,)| DatasetId::from_uuid(id)))
    }

    /// The live dataset of each of `ids` (at most [`MAX_EXAMPLE_LOOKUP`])
    /// that exists in a live dataset of the workspace; others are absent.
    pub async fn datasets_of(
        &self,
        scope: &WorkspaceScope,
        ids: &[ExampleId],
    ) -> Result<HashMap<ExampleId, DatasetId>, MetaError> {
        let uuids: Vec<Uuid> = ids.iter().map(ExampleId::as_uuid).collect();
        let rows: Vec<(Uuid, Uuid)> = sqlx::query_as(
            "SELECT e.id, e.dataset_id FROM examples e \
             JOIN datasets d ON d.id = e.dataset_id AND d.deleted_at IS NULL \
             WHERE e.workspace_id = $1 AND e.id = ANY($2)",
        )
        .bind(scope.workspace_id().as_uuid())
        .bind(&uuids)
        .fetch_all(self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(id, dataset)| (ExampleId::from_uuid(id), DatasetId::from_uuid(dataset)))
            .collect())
    }

    /// An attachment's original metadata in any retained revision of an
    /// example. Legacy signed URLs name the immutable blob key rather
    /// than a version or a mutable attachment name.
    pub async fn attachment_by_blob_key(
        &self,
        scope: &WorkspaceScope,
        dataset_id: DatasetId,
        id: ExampleId,
        key: &str,
    ) -> Result<Option<Attachment>, MetaError> {
        let row: Option<(String, Json<StoredAttachment>)> = sqlx::query_as(
            "SELECT a.key, a.value FROM example_revisions r \
             CROSS JOIN LATERAL jsonb_each(r.attachments) a \
             WHERE r.workspace_id = $1 AND r.dataset_id = $2 AND r.example_id = $3 \
               AND a.value->>'blob_key' = $4 LIMIT 1",
        )
        .bind(scope.workspace_id().as_uuid())
        .bind(dataset_id.as_uuid())
        .bind(id.as_uuid())
        .bind(key)
        .fetch_optional(self.pool)
        .await?;
        Ok(row.map(|(name, Json(stored))| stored.named(name)))
    }

    /// Example `id` of dataset `dataset_id` as of `version` (resolved by
    /// [`crate::Datasets::resolve`]; `latest` when it is the newest).
    pub async fn get(
        &self,
        scope: &WorkspaceScope,
        dataset_id: DatasetId,
        id: ExampleId,
        version: i64,
        latest: bool,
    ) -> Result<Option<Example>, MetaError> {
        let row: Option<RevisionRow> = if latest {
            sqlx::query_as(concat!(
                "SELECT ",
                revision_columns!(),
                " FROM example_revisions r \
                 WHERE r.workspace_id = $1 AND r.dataset_id = $2 AND r.example_id = $3 \
                   AND r.version_to IS NULL"
            ))
            .bind(scope.workspace_id().as_uuid())
            .bind(dataset_id.as_uuid())
            .bind(id.as_uuid())
            .fetch_optional(self.pool)
            .await?
        } else {
            sqlx::query_as(concat!(
                "SELECT ",
                revision_columns!(),
                " FROM example_revisions r \
                 WHERE r.workspace_id = $1 AND r.dataset_id = $2 AND r.example_id = $3 \
                   AND r.version_from <= $4 AND (r.version_to IS NULL OR r.version_to > $4)"
            ))
            .bind(scope.workspace_id().as_uuid())
            .bind(dataset_id.as_uuid())
            .bind(id.as_uuid())
            .bind(version)
            .fetch_optional(self.pool)
            .await?
        };
        row.map(Example::try_from).transpose()
    }

    /// The examples of dataset `dataset_id` valid at `version` (resolved
    /// by [`crate::Datasets::resolve`]; `latest` when it is the newest)
    /// that `filter` selects, newest first by creation time and id. At the
    /// latest version, the current revisions when the statement runs (a
    /// write committed since `version` was resolved shows).
    pub async fn list(
        &self,
        scope: &WorkspaceScope,
        dataset_id: DatasetId,
        (version, latest): (i64, bool),
        filter: &ExampleFilter,
        paging: ExamplePaging<'_>,
    ) -> Result<Page<Example>, MetaError> {
        let (ids, splits, metadata) = filter_binds(filter)?;
        let by_metadata = metadata.is_some();
        let query = |kind: PageKind| {
            sqlx::query_as::<_, RevisionRow>(page_sql(latest, by_metadata, kind))
                .bind(scope.workspace_id().as_uuid())
                .bind(dataset_id.as_uuid())
                .bind(ids.clone())
                .bind(splits.clone())
                .bind(metadata.clone())
                .bind(version)
        };
        let rows: Vec<RevisionRow> = match paging.clone() {
            ExamplePaging::Offset { offset, limit } => {
                query(PageKind::Offset)
                    .bind(i64::try_from(offset).unwrap_or(i64::MAX))
                    .bind(i64::from(limit))
                    .fetch_all(self.pool)
                    .await?
            }
            ExamplePaging::Cursor { cursor, limit } => {
                let after = cursor.map(Cursor::decode).transpose()?;
                let kind = if after.is_some() {
                    PageKind::Next
                } else {
                    PageKind::First
                };
                query(kind)
                    .bind(after.map(|c| c.created_at.to_datetime()))
                    .bind(after.map(|c| c.id))
                    .bind(i64::from(limit) + 1)
                    .fetch_all(self.pool)
                    .await?
            }
        };
        let examples = rows
            .into_iter()
            .map(Example::try_from)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(match paging {
            ExamplePaging::Offset { .. } => Page::last(examples),
            ExamplePaging::Cursor { limit, .. } => {
                let (items, next_cursor) = paginate(examples, limit, |example| Cursor {
                    created_at: example.created_at,
                    id: example.id.as_uuid(),
                });
                Page { items, next_cursor }
            }
        })
    }

    /// The previews of the examples `ids` (at most
    /// [`MAX_EXAMPLE_LOOKUP`]) of the live dataset `dataset_id`, each from
    /// its revision valid at `version`, else its newest revision before
    /// it (it was deleted by then), else its first (it was created
    /// after). Examples the dataset does not hold, and every example of a
    /// deleted dataset, are absent.
    pub async fn previews(
        &self,
        scope: &WorkspaceScope,
        dataset_id: DatasetId,
        ids: &[ExampleId],
        version: i64,
    ) -> Result<HashMap<ExampleId, ExamplePreview>, MetaError> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        if ids.len() > MAX_EXAMPLE_LOOKUP {
            return Err(MetaError::Invalid {
                constraint: Some("example lookup size".to_owned()),
            });
        }
        let uuids: Vec<Uuid> = ids.iter().map(ExampleId::as_uuid).collect();
        let rows: Vec<(Uuid, Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT DISTINCT ON (r.example_id) r.example_id, \
               left(r.inputs, $5), left(r.outputs, $5) \
             FROM example_revisions r \
             JOIN datasets d ON d.id = r.dataset_id AND d.deleted_at IS NULL \
             WHERE r.workspace_id = $1 AND r.dataset_id = $2 AND r.example_id = ANY($3) \
             ORDER BY r.example_id, (r.version_from <= $4) DESC, \
               CASE WHEN r.version_from <= $4 THEN -r.version_from ELSE r.version_from END",
        )
        .bind(scope.workspace_id().as_uuid())
        .bind(dataset_id.as_uuid())
        .bind(&uuids)
        .bind(version)
        .bind(PREVIEW_CHARS)
        .fetch_all(self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(id, inputs, outputs)| {
                (ExampleId::from_uuid(id), ExamplePreview { inputs, outputs })
            })
            .collect())
    }

    /// The examples named in `filter.ids` (at most
    /// [`MAX_EXAMPLE_LOOKUP`]), whatever their dataset (a live one of the
    /// workspace), each as of the newest version of its dataset created
    /// at or before `as_of`, or its newest version; newest first, skipping
    /// `offset`.
    pub async fn list_by_ids(
        &self,
        scope: &WorkspaceScope,
        as_of: Option<Timestamp>,
        filter: &ExampleFilter,
        offset: u64,
        limit: u32,
    ) -> Result<Vec<Example>, MetaError> {
        let (ids, splits, metadata) = filter_binds(filter)?;
        let ids = ids.unwrap_or_default();
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let rows: Vec<RevisionRow> = sqlx::query_as(concat!(
            "SELECT ",
            revision_columns!(),
            " FROM example_revisions r \
             JOIN datasets d ON d.id = r.dataset_id AND d.deleted_at IS NULL \
             CROSS JOIN LATERAL (SELECT CASE WHEN $2::timestamptz IS NULL THEN d.latest_version \
               ELSE coalesce((SELECT max(v.version) FROM dataset_versions v \
                 WHERE v.dataset_id = r.dataset_id AND v.created_at <= $2), 0) END AS version) at \
             WHERE r.workspace_id = $1 \
               AND r.version_from <= at.version \
               AND (r.version_to IS NULL OR r.version_to > at.version)",
            revision_filter!(),
            " ORDER BY r.example_created_at DESC, r.example_id DESC OFFSET $6 LIMIT $7"
        ))
        .bind(scope.workspace_id().as_uuid())
        .bind(as_of.map(Timestamp::to_datetime))
        .bind(Some(ids))
        .bind(splits)
        .bind(metadata)
        .bind(i64::try_from(offset).unwrap_or(i64::MAX))
        .bind(i64::from(limit))
        .fetch_all(self.pool)
        .await?;
        rows.into_iter().map(Example::try_from).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_map_to_their_columns_and_back() {
        let pointer: BlobPointer = format!("orrery-blob:v1:9:{}:examples/x/y", "a".repeat(64))
            .parse()
            .unwrap();
        for value in [
            ExampleValue::Inline("{}".to_owned()),
            ExampleValue::Offloaded(pointer),
        ] {
            let (text, reference) = value.columns();
            assert_eq!(
                ExampleValue::from_columns(text, reference).unwrap(),
                Some(value)
            );
        }
        assert_eq!(ExampleValue::from_columns(None, None).unwrap(), None);
        assert!(ExampleValue::from_columns(Some("{}".into()), Some("x".into())).is_err());
        assert!(ExampleValue::from_columns(None, Some("not a pointer".into())).is_err());
    }

    #[test]
    fn attachments_are_stored_by_name_without_it() {
        let attachment = Attachment {
            name: "doc".to_owned(),
            content_type: "text/plain".to_owned(),
            size_bytes: 3,
            blake3: "b".repeat(64),
            blob_key: "examples/w/d/e/u/attachments/0".to_owned(),
        };
        let column = attachments_column(&BTreeMap::from([("doc".to_owned(), attachment.clone())]));
        let text = serde_json::to_value(&column.0).unwrap();
        assert_eq!(
            text,
            serde_json::json!({"doc": {"blob_key": "examples/w/d/e/u/attachments/0",
                "content_type": "text/plain", "size_bytes": 3, "blake3": "b".repeat(64)}})
        );
        let stored = column.0.into_iter().next().unwrap();
        assert_eq!(stored.1.named(stored.0), attachment);
    }

    #[tokio::test]
    #[ignore = "needs containers: just test-integration"]
    async fn pages_of_a_dataset_written_since_the_last_analyze_read_rows_by_key() {
        let db = crate::testing::TestDatabase::create().await;
        let meta = &db.meta;
        let organization = meta.organizations().create("org").await.unwrap();
        #[allow(clippy::disallowed_methods)]
        let scope = meta
            .workspaces()
            .create(organization.id, "ws")
            .await
            .unwrap()
            .scope();
        let mut datasets = Vec::new();
        for name in ["analyzed", "fresh"] {
            let dataset = meta
                .datasets()
                .create(
                    &scope,
                    crate::NewDataset {
                        name: name.to_owned(),
                        ..crate::NewDataset::default()
                    },
                )
                .await
                .unwrap()
                .id;
            let changes = (0..2_000)
                .map(|_| {
                    ExampleChange::Create(NewExample {
                        id: ExampleId::new_v7(),
                        created_at: None,
                        inputs: ExampleValue::Inline("{}".to_owned()),
                        outputs: None,
                        metadata: Map::new(),
                        splits: vec!["base".to_owned()],
                        source_run_id: None,
                        attachments: BTreeMap::new(),
                    })
                })
                .collect();
            meta.examples()
                .write(
                    &scope,
                    vec![DatasetWrite {
                        dataset_id: dataset,
                        changes,
                    }],
                )
                .await
                .unwrap();
            if name == "analyzed" {
                sqlx::query("ANALYZE example_revisions")
                    .execute(meta.pool())
                    .await
                    .unwrap();
            }
            datasets.push(dataset);
        }
        // The statistics know nothing of the fresh dataset: the planner
        // estimates its rows at one.
        let plan: Vec<(String,)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "EXPLAIN {}",
            page_sql(true, false, PageKind::Offset)
        )))
        .bind(scope.workspace_id().as_uuid())
        .bind(datasets[1].as_uuid())
        .bind(None::<Vec<Uuid>>)
        .bind(None::<Vec<String>>)
        .bind(None::<Json<Map<String, Value>>>)
        .bind(1_i64)
        .bind(0_i64)
        .bind(1_000_i64)
        .fetch_all(meta.pool())
        .await
        .unwrap();
        let plan: Vec<String> = plan.into_iter().map(|(line,)| line).collect();
        let text = plan.join("\n");
        assert!(
            text.contains("example_revisions_pkey")
                && !text.contains("example_revisions_dataset_idx"),
            "{text}"
        );
        let page = meta
            .examples()
            .list(
                &scope,
                datasets[1],
                (1, true),
                &ExampleFilter::default(),
                ExamplePaging::Offset {
                    offset: 0,
                    limit: 1_000,
                },
            )
            .await
            .unwrap();
        assert_eq!(page.items.len(), 1_000);
        assert!(page.items.iter().all(|e| e.dataset_id == datasets[1]));
        db.drop().await;
    }
}
