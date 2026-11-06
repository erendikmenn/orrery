//! Applying a write to examples: one transaction, all or nothing.
//!
//! 1. The written datasets' rows are locked in id order, which serializes
//!    the writes of a dataset (versions are assigned in commit order) and
//!    keeps two writes of overlapping datasets from deadlocking.
//! 2. Each change is checked against the examples its ids name in the
//!    workspace (`docs/contracts/langsmith-compat.md` section 7.2): a
//!    create needs an unknown id, or a deleted example of the same dataset
//!    (it is reopened); an update or delete needs a live example of the
//!    dataset. Anything else refuses the whole write.
//! 3. Each dataset gets its next version, created at the current time cut
//!    to milliseconds and at least a millisecond after the previous
//!    version, so versions are strictly ordered by time and the JS SDK's
//!    millisecond `Date` round-trips an `as_of` exactly.
//! 4. Revisions are closed and opened in bulk (`unnest`), an update's
//!    unchanged fields copied from its closed revision inside Postgres,
//!    and the dataset's example and split counts adjusted.

use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::{DateTime, Utc};
use orrery_core::dataset::MAX_ATTACHMENTS_PER_EXAMPLE;
use orrery_core::ids::{DatasetId, ExampleId, WorkspaceScope};
use orrery_core::patch::Patch;
use orrery_core::run::Attachment;
use orrery_core::time::Timestamp;
use serde_json::{Map, Value};
use sqlx::types::Json;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use super::{
    ExampleChange, ExampleUpdate, ExampleValue, KeptAttachments, MAX_EXAMPLES_PER_WRITE,
    NewExample, StoredAttachment, attachments_column,
};
use crate::error::MetaError;
use crate::json::jsonb_object;
use crate::rows::timestamp;

/// The primary key of `examples`: an id taken in the workspace.
const EXAMPLE_ID_CONSTRAINT: &str = "examples_pkey";

/// The changes a write makes to one dataset.
#[derive(Clone, Debug, PartialEq)]
pub struct DatasetWrite {
    /// The dataset.
    pub dataset_id: DatasetId,
    /// Its changes, in order.
    pub changes: Vec<ExampleChange>,
}

/// The version a write created for one dataset.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WrittenVersion {
    /// The dataset.
    pub dataset_id: DatasetId,
    /// The version.
    pub version: i64,
    /// Its `as_of`.
    pub created_at: Timestamp,
    /// The examples the write changed, in the order of its changes.
    pub example_ids: Vec<ExampleId>,
}

/// Why a write was refused; nothing was written.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum WriteRejection {
    /// The dataset does not exist in the workspace (or was deleted).
    #[error("the dataset does not exist")]
    DatasetNotFound(DatasetId),
    /// The write changes no example.
    #[error("the write changes no example")]
    Empty,
    /// The write changes more than [`MAX_EXAMPLES_PER_WRITE`] examples.
    #[error("a write changes at most {MAX_EXAMPLES_PER_WRITE} examples")]
    TooManyExamples,
    /// An example id appears twice in the write.
    #[error("example {0} appears more than once in the write")]
    DuplicateExample(ExampleId),
    /// A create names a live example of the dataset.
    #[error("example {0} already exists")]
    ExampleExists(ExampleId),
    /// A change names an example of another dataset of the workspace
    /// (examples do not move between datasets).
    #[error("example {0} belongs to another dataset")]
    ExampleInOtherDataset(ExampleId),
    /// A concurrent write created an example id of this write.
    #[error("an example id of the write was just taken by another write")]
    ExampleIdTaken,
    /// An update or delete names no live example of the dataset.
    #[error("example {0} does not exist in the dataset")]
    ExampleNotFound(ExampleId),
    /// An update keeps or renames an attachment the example does not have.
    #[error("example {0}: attachments_operations names an attachment the example does not have")]
    UnknownAttachment(ExampleId),
    /// An update would leave two kept attachments with one name.
    #[error("example {0}: attachments_operations keeps two attachments under one name")]
    AttachmentNameClash(ExampleId),
    /// A create or update would leave an example more attachments than
    /// [`MAX_ATTACHMENTS_PER_EXAMPLE`].
    #[error("example {0}: an example has at most {MAX_ATTACHMENTS_PER_EXAMPLE} attachments")]
    TooManyAttachments(ExampleId),
}

/// A failed write.
#[derive(Debug, thiserror::Error)]
pub enum WriteError {
    /// The write was refused.
    #[error(transparent)]
    Rejected(WriteRejection),
    /// The store failed.
    #[error(transparent)]
    Store(MetaError),
}

impl From<MetaError> for WriteError {
    fn from(error: MetaError) -> Self {
        Self::Store(error)
    }
}

impl From<sqlx::Error> for WriteError {
    fn from(error: sqlx::Error) -> Self {
        Self::Store(error.into())
    }
}

fn rejected<T>(rejection: WriteRejection) -> Result<T, WriteError> {
    Err(WriteError::Rejected(rejection))
}

/// What the examples a write names hold now.
#[derive(sqlx::FromRow)]
struct ExistingRow {
    id: Uuid,
    dataset_id: Uuid,
    live: bool,
    splits: Option<Vec<String>>,
    attachments: Option<Json<BTreeMap<String, StoredAttachment>>>,
}

/// Applies `writes` (see the module documentation).
pub(super) async fn apply(
    pool: &PgPool,
    scope: &WorkspaceScope,
    writes: Vec<DatasetWrite>,
) -> Result<Vec<WrittenVersion>, WriteError> {
    let mut tx = pool.begin().await?;
    let written = apply_with(&mut tx, scope, writes).await?;
    tx.commit().await?;
    Ok(written)
}

/// Applies within a caller-owned transaction; callers must roll it back on error.
pub(super) async fn apply_with(
    tx: &mut Transaction<'_, Postgres>,
    scope: &WorkspaceScope,
    writes: Vec<DatasetWrite>,
) -> Result<Vec<WrittenVersion>, WriteError> {
    let writes = merged(writes);
    check_shape(&writes)?;
    let mut dataset_ids: Vec<Uuid> = writes.iter().map(|w| w.dataset_id.as_uuid()).collect();
    dataset_ids.sort_unstable();
    let locked: Vec<(Uuid, i64)> = sqlx::query_as(
        "SELECT id, latest_version FROM datasets \
         WHERE workspace_id = $1 AND id = ANY($2) AND deleted_at IS NULL \
         ORDER BY id FOR UPDATE",
    )
    .bind(scope.workspace_id().as_uuid())
    .bind(&dataset_ids)
    .fetch_all(&mut **tx)
    .await?;
    let latest: HashMap<Uuid, i64> = locked.into_iter().collect();
    let mut written = Vec::with_capacity(writes.len());
    for write in writes {
        let Some(&version) = latest.get(&write.dataset_id.as_uuid()) else {
            return rejected(WriteRejection::DatasetNotFound(write.dataset_id));
        };
        written.push(apply_one(tx, scope, write, version + 1).await?);
    }
    Ok(written)
}

/// `writes` with one entry per dataset, in first-seen order.
fn merged(writes: Vec<DatasetWrite>) -> Vec<DatasetWrite> {
    let mut out: Vec<DatasetWrite> = Vec::with_capacity(writes.len());
    for write in writes {
        match out.iter_mut().find(|w| w.dataset_id == write.dataset_id) {
            Some(existing) => existing.changes.extend(write.changes),
            None => out.push(write),
        }
    }
    out
}

/// Refuses a write that changes nothing, too much, or an example twice.
fn check_shape(writes: &[DatasetWrite]) -> Result<(), WriteError> {
    let total: usize = writes.iter().map(|w| w.changes.len()).sum();
    if total == 0 || writes.iter().any(|w| w.changes.is_empty()) {
        return rejected(WriteRejection::Empty);
    }
    if total > MAX_EXAMPLES_PER_WRITE {
        return rejected(WriteRejection::TooManyExamples);
    }
    let mut seen = HashSet::with_capacity(total);
    for change in writes.iter().flat_map(|w| &w.changes) {
        if !seen.insert(change.example_id()) {
            return rejected(WriteRejection::DuplicateExample(change.example_id()));
        }
    }
    Ok(())
}

/// The revisions, rows and counts one dataset's changes add.
#[derive(Default)]
struct Plan {
    /// New `examples` rows: id and client creation time.
    new_examples: Vec<(Uuid, Option<DateTime<Utc>>)>,
    /// Revisions to open from scratch (creates and reopens).
    created: Vec<NewExample>,
    /// Revisions to open from the closed one, with their attachments.
    updated: Vec<(ExampleUpdate, BTreeMap<String, Attachment>)>,
    /// Examples whose current revision is closed.
    closing: Vec<Uuid>,
    /// Change of the example count.
    count_delta: i64,
    /// Change of each split's count.
    split_deltas: BTreeMap<String, i64>,
}

impl Plan {
    fn count(&mut self, splits: &[String], sign: i64) {
        for split in splits {
            *self.split_deltas.entry(split.clone()).or_default() += sign;
        }
        self.count_delta += sign;
    }
}

/// The attachments an update leaves: the kept ones (all, or those it
/// retains and renames), then the added ones over them.
fn merged_attachments(
    id: ExampleId,
    current: BTreeMap<String, Attachment>,
    update: &ExampleUpdate,
) -> Result<BTreeMap<String, Attachment>, WriteError> {
    let mut result = match &update.kept_attachments {
        None => current,
        Some(KeptAttachments { retain, rename }) => {
            let mut kept: BTreeMap<String, Attachment> = BTreeMap::new();
            let renamed = rename.iter().map(|(old, new)| (old.as_str(), new.as_str()));
            let retained = retain.iter().map(|name| (name.as_str(), name.as_str()));
            for (old, new) in retained.chain(renamed) {
                let Some(attachment) = current.get(old) else {
                    return rejected(WriteRejection::UnknownAttachment(id));
                };
                let attachment = Attachment {
                    name: new.to_owned(),
                    ..attachment.clone()
                };
                if let Some(previous) = kept.insert(new.to_owned(), attachment) {
                    // Retaining a name twice is harmless; two different
                    // attachments under one name are not.
                    if previous.blob_key != kept.get(new).map_or("", |a| a.blob_key.as_str()) {
                        return rejected(WriteRejection::AttachmentNameClash(id));
                    }
                }
            }
            kept
        }
    };
    for (name, attachment) in &update.added_attachments {
        result.insert(name.clone(), attachment.clone());
    }
    if result.len() > MAX_ATTACHMENTS_PER_EXAMPLE {
        return rejected(WriteRejection::TooManyAttachments(id));
    }
    Ok(result)
}

/// Classifies `changes` against what their examples hold now.
fn plan(
    dataset_id: DatasetId,
    changes: Vec<ExampleChange>,
    existing: Vec<ExistingRow>,
) -> Result<Plan, WriteError> {
    let existing: HashMap<Uuid, ExistingRow> =
        existing.into_iter().map(|row| (row.id, row)).collect();
    let mut plan = Plan::default();
    for change in changes {
        let id = change.example_id();
        let row = existing.get(&id.as_uuid());
        if let Some(row) = row
            && row.dataset_id != dataset_id.as_uuid()
        {
            return rejected(WriteRejection::ExampleInOtherDataset(id));
        }
        let current = row.filter(|row| row.live);
        match change {
            ExampleChange::Create(example) => {
                if current.is_some() {
                    return rejected(WriteRejection::ExampleExists(id));
                }
                if example.attachments.len() > MAX_ATTACHMENTS_PER_EXAMPLE {
                    return rejected(WriteRejection::TooManyAttachments(id));
                }
                plan.count(&example.splits, 1);
                // A deleted example of this dataset is reopened: its row
                // (and creation time) stays.
                if row.is_none() {
                    plan.new_examples
                        .push((id.as_uuid(), example.created_at.map(Timestamp::to_datetime)));
                }
                plan.created.push(example);
            }
            ExampleChange::Update(update) => {
                let Some(row) = current else {
                    return rejected(WriteRejection::ExampleNotFound(id));
                };
                let old_splits = row.splits.clone().unwrap_or_default();
                let new_splits = update.splits.clone().unwrap_or_else(|| old_splits.clone());
                plan.count(&old_splits, -1);
                plan.count(&new_splits, 1);
                let current_attachments = row
                    .attachments
                    .as_ref()
                    .map(|json| {
                        json.0
                            .iter()
                            .map(|(name, stored)| {
                                (name.clone(), stored.clone().named(name.clone()))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let attachments = merged_attachments(id, current_attachments, &update)?;
                plan.closing.push(id.as_uuid());
                plan.updated.push((update, attachments));
            }
            ExampleChange::Delete(_) => {
                let Some(row) = current else {
                    return rejected(WriteRejection::ExampleNotFound(id));
                };
                plan.count(&row.splits.clone().unwrap_or_default(), -1);
                plan.closing.push(id.as_uuid());
            }
        }
    }
    Ok(plan)
}

/// Columns of new revisions, as arrays for `unnest`.
#[derive(Default)]
struct RevisionArrays {
    ids: Vec<Uuid>,
    set_inputs: Vec<bool>,
    inputs: Vec<Option<String>>,
    inputs_refs: Vec<Option<String>>,
    set_outputs: Vec<bool>,
    outputs: Vec<Option<String>>,
    outputs_refs: Vec<Option<String>>,
    metadata: Vec<Option<Json<Map<String, Value>>>>,
    splits: Vec<Option<Json<Vec<String>>>>,
    source_runs: Vec<Option<Uuid>>,
    attachments: Vec<Json<BTreeMap<String, StoredAttachment>>>,
}

impl RevisionArrays {
    fn push_value(&mut self, inputs: Option<&ExampleValue>, outputs: &Patch<ExampleValue>) {
        let (text, reference) = inputs.map(ExampleValue::columns).unwrap_or_default();
        self.set_inputs.push(inputs.is_some());
        self.inputs.push(text);
        self.inputs_refs.push(reference);
        let (set, (text, reference)) = match outputs {
            Patch::Unchanged => (false, (None, None)),
            Patch::Clear => (true, (None, None)),
            Patch::Set(value) => (true, value.columns()),
        };
        self.set_outputs.push(set);
        self.outputs.push(text);
        self.outputs_refs.push(reference);
    }

    fn create(&mut self, example: &NewExample) -> Result<(), MetaError> {
        self.ids.push(example.id.as_uuid());
        let outputs = example.outputs.clone().map_or(Patch::Clear, Patch::Set);
        self.push_value(Some(&example.inputs), &outputs);
        self.metadata.push(Some(Json(jsonb_object(
            "metadata",
            example.metadata.clone(),
        )?)));
        self.splits.push(Some(Json(example.splits.clone())));
        self.source_runs
            .push(example.source_run_id.map(|id| id.as_uuid()));
        self.attachments
            .push(attachments_column(&example.attachments));
        Ok(())
    }

    fn update(
        &mut self,
        update: &ExampleUpdate,
        attachments: &BTreeMap<String, Attachment>,
    ) -> Result<(), MetaError> {
        self.ids.push(update.id.as_uuid());
        self.push_value(update.inputs.as_ref(), &update.outputs);
        self.metadata.push(
            update
                .metadata
                .clone()
                .map(|metadata| jsonb_object("metadata", metadata).map(Json))
                .transpose()?,
        );
        self.splits.push(update.splits.clone().map(Json));
        self.source_runs.push(None);
        self.attachments.push(attachments_column(attachments));
        Ok(())
    }
}

async fn apply_one(
    tx: &mut Transaction<'_, Postgres>,
    scope: &WorkspaceScope,
    write: DatasetWrite,
    version: i64,
) -> Result<WrittenVersion, WriteError> {
    let workspace = scope.workspace_id().as_uuid();
    let dataset = write.dataset_id.as_uuid();
    let example_ids: Vec<ExampleId> = write
        .changes
        .iter()
        .map(ExampleChange::example_id)
        .collect();
    let uuids: Vec<Uuid> = example_ids.iter().map(ExampleId::as_uuid).collect();
    let existing: Vec<ExistingRow> = sqlx::query_as(
        "SELECT e.id, e.dataset_id, r.example_id IS NOT NULL AS live, \
           r.splits, r.attachments \
         FROM examples e LEFT JOIN example_revisions r \
           ON r.example_id = e.id AND r.dataset_id = e.dataset_id AND r.version_to IS NULL \
         WHERE e.workspace_id = $1 AND e.id = ANY($2)",
    )
    .bind(workspace)
    .bind(&uuids)
    .fetch_all(&mut **tx)
    .await?;
    let plan = plan(write.dataset_id, write.changes, existing)?;

    let created_at = insert_version(tx, workspace, dataset, version).await?;

    if !plan.new_examples.is_empty() {
        let (ids, times): (Vec<Uuid>, Vec<Option<DateTime<Utc>>>) =
            plan.new_examples.iter().copied().unzip();
        sqlx::query(
            "INSERT INTO examples (id, dataset_id, workspace_id, created_at) \
             SELECT t.id, $2, $1, coalesce(t.created_at, $3) \
             FROM unnest($4::uuid[], $5::timestamptz[]) AS t (id, created_at)",
        )
        .bind(workspace)
        .bind(dataset)
        .bind(created_at)
        .bind(&ids)
        .bind(&times)
        .execute(&mut **tx)
        .await
        .map_err(|err| match MetaError::from(err) {
            err if err.violates(EXAMPLE_ID_CONSTRAINT) => {
                WriteError::Rejected(WriteRejection::ExampleIdTaken)
            }
            err => WriteError::Store(err),
        })?;
    }

    if !plan.closing.is_empty() {
        let closed = sqlx::query(
            "UPDATE example_revisions SET version_to = $3 \
             WHERE dataset_id = $2 AND workspace_id = $1 AND example_id = ANY($4) \
               AND version_to IS NULL",
        )
        .bind(workspace)
        .bind(dataset)
        .bind(version)
        .bind(&plan.closing)
        .execute(&mut **tx)
        .await?;
        if usize::try_from(closed.rows_affected()).ok() != Some(plan.closing.len()) {
            return Err(WriteError::Store(MetaError::Corrupt(
                "a locked dataset's current revisions changed during a write",
            )));
        }
    }

    if !plan.created.is_empty() {
        let mut rows = RevisionArrays::default();
        for example in &plan.created {
            rows.create(example)?;
        }
        insert_created(tx, workspace, dataset, (version, created_at), &rows).await?;
    }
    if !plan.updated.is_empty() {
        let mut rows = RevisionArrays::default();
        for (update, attachments) in &plan.updated {
            rows.update(update, attachments)?;
        }
        insert_updated(tx, workspace, dataset, (version, created_at), &rows).await?;
    }

    adjust_counts(
        tx,
        workspace,
        dataset,
        version,
        plan.count_delta,
        plan.split_deltas,
    )
    .await?;
    Ok(WrittenVersion {
        dataset_id: write.dataset_id,
        version,
        created_at: timestamp(created_at),
        example_ids,
    })
}

/// Creates version `version` of `dataset`: now, cut to milliseconds, and
/// at least a millisecond after the previous version. Returns its time.
async fn insert_version(
    tx: &mut Transaction<'_, Postgres>,
    workspace: Uuid,
    dataset: Uuid,
    version: i64,
) -> Result<DateTime<Utc>, WriteError> {
    let (created_at,): (DateTime<Utc>,) = sqlx::query_as(
        "INSERT INTO dataset_versions (dataset_id, version, workspace_id, created_at) \
         SELECT $2, $3, $1, greatest(date_trunc('milliseconds', clock_timestamp()), \
           coalesce((SELECT p.created_at + interval '1 millisecond' FROM dataset_versions p \
             WHERE p.dataset_id = $2 AND p.version = $3 - 1), '-infinity')) \
         RETURNING created_at",
    )
    .bind(workspace)
    .bind(dataset)
    .bind(version)
    .fetch_one(&mut **tx)
    .await?;
    Ok(created_at)
}

/// Makes `version` the newest of `dataset` and adjusts its example and
/// split counts; a split's row goes when its count reaches 0.
async fn adjust_counts(
    tx: &mut Transaction<'_, Postgres>,
    workspace: Uuid,
    dataset: Uuid,
    version: i64,
    count_delta: i64,
    split_deltas: BTreeMap<String, i64>,
) -> Result<(), WriteError> {
    let (splits, deltas): (Vec<String>, Vec<i64>) = split_deltas
        .into_iter()
        .filter(|(_, delta)| *delta != 0)
        .unzip();
    if !splits.is_empty() {
        sqlx::query(
            "WITH t AS (SELECT * FROM unnest($3::text[], $4::bigint[]) AS t (split, delta)), \
             u AS (UPDATE dataset_splits s SET example_count = s.example_count + t.delta \
               FROM t WHERE s.dataset_id = $2 AND s.split = t.split RETURNING s.split) \
             INSERT INTO dataset_splits (dataset_id, split, workspace_id, example_count) \
             SELECT $2, t.split, $1, t.delta FROM t WHERE t.split NOT IN (SELECT split FROM u)",
        )
        .bind(workspace)
        .bind(dataset)
        .bind(&splits)
        .bind(&deltas)
        .execute(&mut **tx)
        .await?;
        sqlx::query("DELETE FROM dataset_splits WHERE dataset_id = $1 AND example_count = 0")
            .bind(dataset)
            .execute(&mut **tx)
            .await?;
    }
    sqlx::query(
        "UPDATE datasets SET latest_version = $3, example_count = example_count + $4 \
         WHERE workspace_id = $1 AND id = $2",
    )
    .bind(workspace)
    .bind(dataset)
    .bind(version)
    .bind(count_delta)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Opens the revisions of creates and reopens.
async fn insert_created(
    tx: &mut Transaction<'_, Postgres>,
    workspace: Uuid,
    dataset: Uuid,
    (version, at): (i64, DateTime<Utc>),
    rows: &RevisionArrays,
) -> Result<(), WriteError> {
    sqlx::query(
        "INSERT INTO example_revisions (example_id, dataset_id, workspace_id, version_from, \
           inputs, inputs_ref, outputs, outputs_ref, metadata, splits, source_run_id, \
           attachments, modified_at, example_created_at) \
         SELECT u.id, $2, $1, $3, u.inputs, u.inputs_ref, u.outputs, u.outputs_ref, \
           u.metadata, array(SELECT jsonb_array_elements_text(u.splits)), u.source_run_id, \
           u.attachments, $4, e.created_at \
         FROM unnest($5::uuid[], $6::text[], $7::text[], $8::text[], $9::text[], \
           $10::jsonb[], $11::jsonb[], $12::uuid[], $13::jsonb[]) \
           AS u (id, inputs, inputs_ref, outputs, outputs_ref, metadata, splits, \
             source_run_id, attachments) \
         JOIN examples e ON e.id = u.id AND e.workspace_id = $1",
    )
    .bind(workspace)
    .bind(dataset)
    .bind(version)
    .bind(at)
    .bind(&rows.ids)
    .bind(&rows.inputs)
    .bind(&rows.inputs_refs)
    .bind(&rows.outputs)
    .bind(&rows.outputs_refs)
    .bind(&rows.metadata)
    .bind(&rows.splits)
    .bind(&rows.source_runs)
    .bind(&rows.attachments)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Opens the revisions of updates, copying unchanged fields from the
/// revisions this write just closed.
async fn insert_updated(
    tx: &mut Transaction<'_, Postgres>,
    workspace: Uuid,
    dataset: Uuid,
    (version, at): (i64, DateTime<Utc>),
    rows: &RevisionArrays,
) -> Result<(), WriteError> {
    sqlx::query(
        "INSERT INTO example_revisions (example_id, dataset_id, workspace_id, version_from, \
           inputs, inputs_ref, outputs, outputs_ref, metadata, splits, source_run_id, \
           attachments, modified_at, example_created_at) \
         SELECT u.id, $2, $1, $3, \
           CASE WHEN u.set_inputs THEN u.inputs ELSE o.inputs END, \
           CASE WHEN u.set_inputs THEN u.inputs_ref ELSE o.inputs_ref END, \
           CASE WHEN u.set_outputs THEN u.outputs ELSE o.outputs END, \
           CASE WHEN u.set_outputs THEN u.outputs_ref ELSE o.outputs_ref END, \
           coalesce(u.metadata, o.metadata), \
           CASE WHEN u.splits IS NULL THEN o.splits \
             ELSE array(SELECT jsonb_array_elements_text(u.splits)) END, \
           o.source_run_id, u.attachments, $4, o.example_created_at \
         FROM unnest($5::uuid[], $6::bool[], $7::text[], $8::text[], $9::bool[], \
           $10::text[], $11::text[], $12::jsonb[], $13::jsonb[], $14::jsonb[]) \
           AS u (id, set_inputs, inputs, inputs_ref, set_outputs, outputs, outputs_ref, \
             metadata, splits, attachments) \
         JOIN example_revisions o ON o.example_id = u.id AND o.dataset_id = $2 \
           AND o.version_to = $3",
    )
    .bind(workspace)
    .bind(dataset)
    .bind(version)
    .bind(at)
    .bind(&rows.ids)
    .bind(&rows.set_inputs)
    .bind(&rows.inputs)
    .bind(&rows.inputs_refs)
    .bind(&rows.set_outputs)
    .bind(&rows.outputs)
    .bind(&rows.outputs_refs)
    .bind(&rows.metadata)
    .bind(&rows.splits)
    .bind(&rows.attachments)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attachment(name: &str, key: &str) -> Attachment {
        Attachment {
            name: name.to_owned(),
            content_type: "text/plain".to_owned(),
            size_bytes: 1,
            blake3: "a".repeat(64),
            blob_key: key.to_owned(),
        }
    }

    fn current() -> BTreeMap<String, Attachment> {
        ["a", "b", "c"]
            .into_iter()
            .map(|name| (name.to_owned(), attachment(name, name)))
            .collect()
    }

    fn update(kept: Option<KeptAttachments>, added: &[&str]) -> ExampleUpdate {
        ExampleUpdate {
            kept_attachments: kept,
            added_attachments: added
                .iter()
                .map(|name| ((*name).to_owned(), attachment(name, "new")))
                .collect(),
            ..ExampleUpdate::of(ExampleId::new_v7())
        }
    }

    #[test]
    fn updates_leave_at_most_the_attachment_limit() {
        // Three kept and the rest added: exactly the limit passes.
        let names: Vec<String> = (3..MAX_ATTACHMENTS_PER_EXAMPLE)
            .map(|i| format!("n{i}"))
            .collect();
        let added: Vec<&str> = names.iter().map(String::as_str).collect();
        let up = update(None, &added);
        let merged = merged_attachments(up.id, current(), &up).unwrap();
        assert_eq!(merged.len(), MAX_ATTACHMENTS_PER_EXAMPLE);
        let mut more = added.clone();
        more.push("one-too-many");
        let up = update(None, &more);
        assert!(matches!(
            merged_attachments(up.id, current(), &up),
            Err(WriteError::Rejected(WriteRejection::TooManyAttachments(id))) if id == up.id
        ));
    }

    fn keys(map: &BTreeMap<String, Attachment>) -> Vec<(String, String)> {
        map.iter()
            .map(|(name, a)| (name.clone(), a.blob_key.clone()))
            .collect()
    }

    #[test]
    fn updates_keep_every_attachment_without_operations() {
        let up = update(None, &["b", "d"]);
        let merged = merged_attachments(up.id, current(), &up).unwrap();
        assert_eq!(
            keys(&merged),
            [("a", "a"), ("b", "new"), ("c", "c"), ("d", "new")]
                .map(|(n, k)| (n.to_owned(), k.to_owned()))
        );
    }

    #[test]
    fn operations_keep_only_what_they_retain_or_rename() {
        let kept = KeptAttachments {
            retain: vec!["a".to_owned()],
            rename: vec![("b".to_owned(), "z".to_owned())],
        };
        let up = update(Some(kept), &["a"]);
        let merged = merged_attachments(up.id, current(), &up).unwrap();
        assert_eq!(
            keys(&merged),
            [("a", "new"), ("z", "b")].map(|(n, k)| (n.to_owned(), k.to_owned()))
        );
        assert_eq!(merged["z"].name, "z");
        // Nothing kept: only the added ones remain.
        let up = update(Some(KeptAttachments::default()), &[]);
        assert!(
            merged_attachments(up.id, current(), &up)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn unknown_names_and_clashes_are_refused() {
        let up = update(
            Some(KeptAttachments {
                retain: vec!["missing".to_owned()],
                rename: Vec::new(),
            }),
            &[],
        );
        assert!(matches!(
            merged_attachments(up.id, current(), &up),
            Err(WriteError::Rejected(WriteRejection::UnknownAttachment(_)))
        ));
        let up = update(
            Some(KeptAttachments {
                retain: vec!["a".to_owned()],
                rename: vec![("b".to_owned(), "a".to_owned())],
            }),
            &[],
        );
        assert!(matches!(
            merged_attachments(up.id, current(), &up),
            Err(WriteError::Rejected(WriteRejection::AttachmentNameClash(_)))
        ));
        // Retaining a name twice, or renaming one to two names, is fine.
        let up = update(
            Some(KeptAttachments {
                retain: vec!["a".to_owned(), "a".to_owned()],
                rename: vec![("a".to_owned(), "y".to_owned())],
            }),
            &[],
        );
        let merged = merged_attachments(up.id, current(), &up).unwrap();
        assert_eq!(merged.len(), 2);
    }

    #[test]
    fn writes_are_merged_per_dataset_and_checked() {
        let dataset = DatasetId::new_v7();
        let id = ExampleId::new_v7();
        let writes = merged(vec![
            DatasetWrite {
                dataset_id: dataset,
                changes: vec![ExampleChange::Delete(id)],
            },
            DatasetWrite {
                dataset_id: DatasetId::new_v7(),
                changes: vec![ExampleChange::Delete(ExampleId::new_v7())],
            },
            DatasetWrite {
                dataset_id: dataset,
                changes: vec![ExampleChange::Delete(id)],
            },
        ]);
        assert_eq!(writes.len(), 2);
        assert_eq!(writes[0].changes.len(), 2);
        assert!(matches!(
            check_shape(&writes),
            Err(WriteError::Rejected(WriteRejection::DuplicateExample(dup))) if dup == id
        ));
        assert!(matches!(
            check_shape(&[]),
            Err(WriteError::Rejected(WriteRejection::Empty))
        ));
        let many = DatasetWrite {
            dataset_id: dataset,
            changes: (0..=MAX_EXAMPLES_PER_WRITE)
                .map(|_| ExampleChange::Delete(ExampleId::new_v7()))
                .collect(),
        };
        assert!(matches!(
            check_shape(&[many]),
            Err(WriteError::Rejected(WriteRejection::TooManyExamples))
        ));
    }
}
