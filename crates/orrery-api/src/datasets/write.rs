//! Writing examples: drafts from either API become one all-or-nothing
//! write of the metadata store ([`orrery_meta::Examples::write`]).
//!
//! Before the write, each draft is completed: its splits come from
//! `split`, else from `metadata.dataset_split` (which is never stored as
//! metadata), else `base`; an example made from a run gets the run's
//! merged inputs and outputs and copies of its attachments; inputs and
//! outputs become canonical JSON text, offloaded to the blob store over
//! 64 KiB. Every blob is written under the request's [`Upload`], and a
//! write that fails deletes them (best effort: a crash in between leaves
//! unreferenced blobs, never a reference to a missing one).

use std::collections::BTreeMap;

use orrery_blob::ExampleAttachmentTarget;
use orrery_blob::keys::ExampleField;
use orrery_core::dataset::normalize_splits;
use orrery_core::ids::{DatasetId, ExampleId, RunId, WorkspaceScope};
use orrery_core::patch::Patch;
use orrery_core::run::{Attachment, Payload, RunDetail};
use orrery_core::time::Timestamp;
use orrery_ingest::budget::Reservation;
use orrery_meta::{
    DatasetWrite, ExampleChange, ExampleUpdate, ExampleValue, KeptAttachments, NewExample,
    WrittenVersion,
};
use serde_json::{Map, Value};
use tracing::Instrument as _;
use uuid::Uuid;

use crate::datasets::Failure;
use crate::state::AppState;

/// The metadata key LangSmith returns an example's splits under.
pub const SPLIT_METADATA_KEY: &str = "dataset_split";

/// An example to create, as a request described it.
#[derive(Clone, Debug, PartialEq)]
pub struct DraftCreate {
    /// Its id.
    pub id: ExampleId,
    /// The client's creation time.
    pub created_at: Option<Timestamp>,
    /// Inputs (a JSON object); from the source run when `None`.
    pub inputs: Option<Value>,
    /// Reference outputs (a JSON object); from the source run when
    /// `None` and the run's IO is used.
    pub outputs: Option<Value>,
    /// User metadata.
    pub metadata: Map<String, Value>,
    /// Its splits, as named.
    pub split: Option<Vec<String>>,
    /// The run it was made from.
    pub source_run_id: Option<RunId>,
    /// The source run's trace, if known (a faster lookup).
    pub source_trace_id: Option<orrery_core::ids::TraceId>,
    /// Copy the source run's inputs, outputs and every attachment.
    pub use_source_run_io: bool,
    /// Copy these attachments of the source run.
    pub source_attachments: Vec<String>,
    /// Attachments uploaded with the request.
    pub attachments: BTreeMap<String, Attachment>,
}

impl DraftCreate {
    /// A create of example `id` with nothing set yet.
    pub fn new(id: ExampleId) -> Self {
        Self {
            id,
            created_at: None,
            inputs: None,
            outputs: None,
            metadata: Map::new(),
            split: None,
            source_run_id: None,
            source_trace_id: None,
            use_source_run_io: false,
            source_attachments: Vec::new(),
            attachments: BTreeMap::new(),
        }
    }
}

/// Changes to an example, as a request described them.
#[derive(Clone, Debug, PartialEq)]
pub struct DraftUpdate {
    /// The example.
    pub id: ExampleId,
    /// New inputs (a JSON object).
    pub inputs: Option<Value>,
    /// New outputs (a JSON object), or clear them.
    pub outputs: Patch<Value>,
    /// New metadata.
    pub metadata: Option<Map<String, Value>>,
    /// New splits, as named.
    pub split: Option<Vec<String>>,
    /// Attachments uploaded with the request.
    pub attachments: BTreeMap<String, Attachment>,
    /// LangSmith's `attachments_operations`.
    pub kept: Option<KeptAttachments>,
}

impl DraftUpdate {
    /// An update of example `id` that changes nothing yet.
    pub fn new(id: ExampleId) -> Self {
        Self {
            id,
            inputs: None,
            outputs: Patch::Unchanged,
            metadata: None,
            split: None,
            attachments: BTreeMap::new(),
            kept: None,
        }
    }
}

/// One change a request asks for.
#[derive(Clone, Debug, PartialEq)]
pub enum Draft {
    /// Create (or reopen) an example.
    Create(DraftCreate),
    /// Update a live example.
    Update(DraftUpdate),
    /// Delete a live example.
    Delete(ExampleId),
}

/// The blobs one write request uploads: keyed by its upload id, deleted
/// when the write fails.
#[derive(Debug)]
pub struct Upload {
    scope: WorkspaceScope,
    id: Uuid,
    keys: Vec<String>,
    next_part: u32,
}

impl Upload {
    /// A fresh upload of the workspace of `scope`.
    pub fn new(scope: WorkspaceScope) -> Self {
        Self {
            scope,
            id: Uuid::now_v7(),
            keys: Vec::new(),
            next_part: 0,
        }
    }

    /// Its id, the `{upload_id}` of its blob keys.
    pub const fn id(&self) -> Uuid {
        self.id
    }

    /// The workspace.
    pub const fn scope(&self) -> &WorkspaceScope {
        &self.scope
    }

    /// The next attachment position of the request.
    pub fn next_part(&mut self) -> u32 {
        let part = self.next_part;
        self.next_part = self.next_part.saturating_add(1);
        part
    }

    /// Records a blob written for the request.
    pub fn uploaded(&mut self, key: String) {
        self.keys.push(key);
    }

    /// Deletes what the request uploaded (its write failed).
    pub async fn discard(self, state: &AppState) {
        if self.keys.is_empty() {
            return;
        }
        if let Err(err) = state
            .blob()
            .delete_example_blobs(&self.scope, &self.keys)
            .await
        {
            tracing::warn!(
                error = %err,
                blobs = self.keys.len(),
                "deleting the blobs of a failed example write failed"
            );
        }
    }
}

/// The split names of a JSON value: a string, a list of strings, or
/// nothing (`null`).
pub fn split_names(field: &str, value: Option<&Value>) -> Result<Option<Vec<String>>, Failure> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(name)) => Ok(Some(vec![name.clone()])),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| match item {
                Value::String(name) => Ok(name.clone()),
                _ => Err(Failure::invalid(
                    field,
                    "must be a string or a list of strings",
                )),
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Some),
        Some(_) => Err(Failure::invalid(
            field,
            "must be a string or a list of strings",
        )),
    }
}

/// An example's splits: `split`, else the `dataset_split` of its
/// metadata, which is removed from the metadata either way; `None` when
/// neither names any.
fn resolve_splits(
    split: Option<Vec<String>>,
    metadata: Option<&mut Map<String, Value>>,
) -> Result<Option<Vec<String>>, Failure> {
    let from_metadata = metadata.and_then(|metadata| metadata.remove(SPLIT_METADATA_KEY));
    let names = match split {
        Some(names) => Some(names),
        None => split_names("metadata.dataset_split", from_metadata.as_ref())?,
    };
    names
        .map(|names| normalize_splits("split", names).map_err(Failure::from))
        .transpose()
}

/// Canonical JSON text of an object.
fn canonical_object(field: &str, value: &Value) -> Result<String, Failure> {
    if !value.is_object() {
        return Err(Failure::invalid(field, "must be a JSON object"));
    }
    Ok(orrery_ingest::json::canonical(value))
}

/// Stores a canonical JSON object as an example's `field`: inline up to
/// 64 KiB, else offloaded under the upload.
async fn store_value(
    state: &AppState,
    upload: &mut Upload,
    (dataset_id, example_id): (DatasetId, ExampleId),
    field: ExampleField,
    text: String,
) -> Result<ExampleValue, Failure> {
    let payload = state
        .blob()
        .store_example_payload(
            upload.scope(),
            dataset_id,
            example_id,
            upload.id(),
            field,
            text,
        )
        .await?;
    Ok(match payload.pointer {
        None => ExampleValue::Inline(payload.text),
        Some(pointer) => {
            upload.uploaded(pointer.key().to_owned());
            ExampleValue::Offloaded(pointer)
        }
    })
}

/// The full canonical text of a run payload that is a JSON object
/// (offloaded ones fetched within the read budget), or `None` when the run
/// has none.
async fn run_object(
    state: &AppState,
    scope: &WorkspaceScope,
    payload: Option<&Payload>,
    reservation: &mut Reservation,
    field: &str,
) -> Result<Option<String>, Failure> {
    let Some(payload) = payload else {
        return Ok(None);
    };
    let text = match &payload.pointer {
        None => payload.text.clone(),
        Some(pointer) => {
            state
                .reserve_read(reservation, pointer.size_bytes().saturating_mul(3))
                .await
                .ok_or_else(Failure::busy)?;
            state.blob().fetch_payload(scope, pointer).await?
        }
    };
    match orrery_core::json::parse(&text) {
        Ok(Value::Object(_)) => Ok(Some(text)),
        Ok(Value::Null) => Ok(None),
        _ => Err(Failure::invalid(
            field,
            "the source run's value is not a JSON object",
        )),
    }
}

/// Reads the source run of a create that copies from it.
async fn source_run(
    state: &AppState,
    scope: &WorkspaceScope,
    draft: &DraftCreate,
) -> Result<RunDetail, Failure> {
    let Some(run_id) = draft.source_run_id else {
        return Err(Failure::invalid(
            "source_run_id",
            "is required to copy from the source run",
        ));
    };
    state
        .storage()
        .get_run(scope, run_id, draft.source_trace_id)
        .await?
        .ok_or_else(|| Failure::not_found("source run"))
}

/// A create made ready for the store.
pub(crate) async fn prepare_create(
    state: &AppState,
    upload: &mut Upload,
    dataset_id: DatasetId,
    mut draft: DraftCreate,
    reservation: &mut Reservation,
) -> Result<NewExample, Failure> {
    let key = (dataset_id, draft.id);
    let copies = draft.use_source_run_io || !draft.source_attachments.is_empty();
    let run = if copies {
        Some(source_run(state, upload.scope(), &draft).await?)
    } else {
        None
    };
    let scope = *upload.scope();
    let mut inputs = draft
        .inputs
        .as_ref()
        .map(|value| canonical_object("inputs", value))
        .transpose()?;
    let mut outputs = draft
        .outputs
        .as_ref()
        .filter(|value| !value.is_null())
        .map(|value| canonical_object("outputs", value))
        .transpose()?;
    let mut attachments = BTreeMap::new();
    if let Some(run) = &run {
        if draft.use_source_run_io {
            if inputs.is_none() {
                inputs =
                    run_object(state, &scope, run.inputs.as_ref(), reservation, "inputs").await?;
            }
            if outputs.is_none() && draft.outputs.is_none() {
                outputs =
                    run_object(state, &scope, run.outputs.as_ref(), reservation, "outputs").await?;
            }
        }
        let wanted: Vec<&Attachment> = if draft.use_source_run_io {
            run.attachments.iter().collect()
        } else {
            draft
                .source_attachments
                .iter()
                .map(|name| {
                    run.attachments
                        .iter()
                        .find(|attachment| &attachment.name == name)
                        .ok_or_else(|| {
                            Failure::invalid(
                                "use_source_run_attachments",
                                "names an attachment the source run does not have",
                            )
                        })
                })
                .collect::<Result<_, _>>()?
        };
        for source in wanted {
            let target = ExampleAttachmentTarget {
                dataset_id,
                example_id: draft.id,
                upload: upload.id(),
                part_index: upload.next_part(),
            };
            let copy = state
                .blob()
                .copy_to_example_attachment(&scope, source, target)
                .await?;
            upload.uploaded(copy.blob_key.clone());
            attachments.insert(copy.name.clone(), copy);
        }
    }
    // Uploaded attachments win over copied ones.
    attachments.extend(std::mem::take(&mut draft.attachments));
    let Some(inputs) = inputs else {
        return Err(Failure::invalid(
            "inputs",
            "are required (or use_source_run_io with a run that has inputs)",
        ));
    };
    let inputs = store_value(state, upload, key, ExampleField::Inputs, inputs).await?;
    let outputs = match outputs {
        Some(text) => Some(store_value(state, upload, key, ExampleField::Outputs, text).await?),
        None => None,
    };
    let splits = resolve_splits(draft.split.take(), Some(&mut draft.metadata))?
        .unwrap_or_else(|| vec![orrery_core::dataset::DEFAULT_SPLIT.to_owned()]);
    Ok(NewExample {
        id: draft.id,
        created_at: draft.created_at,
        inputs,
        outputs,
        metadata: draft.metadata,
        splits,
        source_run_id: draft.source_run_id,
        attachments,
    })
}

/// An update made ready for the store.
async fn prepare_update(
    state: &AppState,
    upload: &mut Upload,
    dataset_id: DatasetId,
    mut draft: DraftUpdate,
) -> Result<ExampleUpdate, Failure> {
    let key = (dataset_id, draft.id);
    let inputs = match &draft.inputs {
        Some(value) => {
            let text = canonical_object("inputs", value)?;
            Some(store_value(state, upload, key, ExampleField::Inputs, text).await?)
        }
        None => None,
    };
    let outputs = match &draft.outputs {
        Patch::Unchanged => Patch::Unchanged,
        Patch::Clear | Patch::Set(Value::Null) => Patch::Clear,
        Patch::Set(value) => {
            let text = canonical_object("outputs", value)?;
            Patch::Set(store_value(state, upload, key, ExampleField::Outputs, text).await?)
        }
    };
    let splits = resolve_splits(draft.split.take(), draft.metadata.as_mut())?;
    Ok(ExampleUpdate {
        id: draft.id,
        inputs,
        outputs,
        metadata: draft.metadata,
        splits,
        added_attachments: draft.attachments,
        kept_attachments: draft.kept,
    })
}

/// Applies `writes` (drafts per dataset) as one write of the store; on
/// failure the upload's blobs are deleted.
pub async fn commit(
    state: &AppState,
    mut upload: Upload,
    writes: Vec<(DatasetId, Vec<Draft>)>,
    reservation: &mut Reservation,
) -> Result<Vec<WrittenVersion>, Failure> {
    let changes: usize = writes.iter().map(|(_, drafts)| drafts.len()).sum();
    let span = tracing::info_span!(
        "examples.write",
        datasets = writes.len(),
        changes,
        upload = %upload.id(),
    );
    async {
        let result = prepare_and_write(state, &mut upload, writes, reservation).await;
        match &result {
            Ok(written) => {
                for version in written {
                    tracing::debug!(
                        dataset = %version.dataset_id,
                        version = version.version,
                        examples = version.example_ids.len(),
                        "examples written"
                    );
                }
            }
            Err(failure) => {
                tracing::debug!(
                    code = failure.code.as_str(),
                    blobs = upload.keys.len(),
                    "example write refused"
                );
                upload.discard(state).await;
            }
        }
        result
    }
    .instrument(span)
    .await
}

async fn prepare_and_write(
    state: &AppState,
    upload: &mut Upload,
    writes: Vec<(DatasetId, Vec<Draft>)>,
    reservation: &mut Reservation,
) -> Result<Vec<WrittenVersion>, Failure> {
    let mut prepared = Vec::with_capacity(writes.len());
    for (dataset_id, drafts) in writes {
        // An unknown dataset is a 404 before anything is copied or stored.
        if state
            .meta()
            .datasets()
            .get(upload.scope(), dataset_id)
            .await?
            .is_none()
        {
            return Err(Failure::not_found("dataset"));
        }
        let mut changes = Vec::with_capacity(drafts.len());
        for draft in drafts {
            changes.push(match draft {
                Draft::Create(create) => ExampleChange::Create(
                    prepare_create(state, upload, dataset_id, create, reservation).await?,
                ),
                Draft::Update(update) => {
                    ExampleChange::Update(prepare_update(state, upload, dataset_id, update).await?)
                }
                Draft::Delete(id) => ExampleChange::Delete(id),
            });
        }
        prepared.push(DatasetWrite {
            dataset_id,
            changes,
        });
    }
    let scope = *upload.scope();
    orrery_core::failpoint::crash(orrery_core::failpoint::DATASETS_BLOBS_WRITTEN_BEFORE_COMMIT);
    let written = state.meta().examples().write(&scope, prepared).await?;
    Ok(written)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn map(value: &Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    #[test]
    fn splits_come_from_split_else_metadata() {
        assert_eq!(split_names("split", None).unwrap(), None);
        assert_eq!(split_names("split", Some(&Value::Null)).unwrap(), None);
        assert_eq!(
            split_names("split", Some(&json!("train"))).unwrap(),
            Some(vec!["train".to_owned()])
        );
        assert_eq!(
            split_names("split", Some(&json!(["a", "b"]))).unwrap(),
            Some(vec!["a".to_owned(), "b".to_owned()])
        );
        for bad in [json!(1), json!([1]), json!({"a": 1})] {
            assert!(split_names("split", Some(&bad)).is_err(), "{bad}");
        }

        let mut metadata = map(&json!({"k": 1, "dataset_split": ["test", "test"]}));
        assert_eq!(
            resolve_splits(None, Some(&mut metadata)).unwrap(),
            Some(vec!["test".to_owned()])
        );
        assert_eq!(metadata, map(&json!({"k": 1})));
        let mut metadata = map(&json!({"dataset_split": "x"}));
        assert_eq!(
            resolve_splits(Some(vec!["train".to_owned()]), Some(&mut metadata)).unwrap(),
            Some(vec!["train".to_owned()])
        );
        assert!(metadata.is_empty());
        assert_eq!(resolve_splits(None, None).unwrap(), None);
        let mut metadata = map(&json!({"dataset_split": 3}));
        assert!(resolve_splits(None, Some(&mut metadata)).is_err());
        assert!(resolve_splits(Some(vec![String::new()]), None).is_err());

        // An empty list is a value: it leaves `base`, and an empty `split`
        // still wins over the metadata, whose key goes either way.
        let mut metadata = map(&json!({"dataset_split": ["train"]}));
        assert_eq!(
            resolve_splits(Some(Vec::new()), Some(&mut metadata)).unwrap(),
            Some(vec!["base".to_owned()])
        );
        assert!(metadata.is_empty());
        let mut metadata = map(&json!({"dataset_split": []}));
        assert_eq!(
            resolve_splits(None, Some(&mut metadata)).unwrap(),
            Some(vec!["base".to_owned()])
        );
        assert!(metadata.is_empty());
    }

    #[test]
    fn values_must_be_objects() {
        assert_eq!(
            canonical_object("inputs", &json!({"b": 1, "a": "\u{0}"})).unwrap(),
            r#"{"a":"\u0000","b":1}"#
        );
        assert!(canonical_object("inputs", &json!([1])).is_err());
    }

    #[test]
    #[allow(clippy::disallowed_methods)]
    fn uploads_number_their_parts() {
        let scope = WorkspaceScope::new(orrery_core::ids::WorkspaceId::new_v7());
        let mut upload = Upload::new(scope);
        assert_eq!((upload.next_part(), upload.next_part()), (0, 1));
        upload.uploaded("examples/x".to_owned());
        assert_eq!(upload.keys.len(), 1);
        assert_eq!(upload.scope(), &scope);
    }
}
