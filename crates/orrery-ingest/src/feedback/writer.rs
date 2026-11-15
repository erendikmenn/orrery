//! Single feedback changes: LangSmith's `POST /feedback`, `PATCH
//! /feedback/{id}` and `DELETE /feedback/{id}`, and orrery's own API
//! (`docs/contracts/langsmith-compat.md` section 6,
//! `docs/contracts/data-model.md` sections 8.4 and 10).
//!
//! A change is checked ([`super::checks`]), stamped with its receive time
//! and a fresh `seq` (its version), turned into the complete row it
//! writes, then archived and stored concurrently; it is acknowledged once
//! both succeeded, so an acknowledged change is durable, visible and
//! replayable. LangSmith's changes are archived as received
//! (`langsmith-feedback`, `langsmith-feedback-update`,
//! `langsmith-feedback-delete`), orrery's as the row they write
//! (`orrery-feedback`). Replay goes through the same decoding with the
//! recorded receive time and `seq`, without the config checks (the change
//! was accepted when it was received), so it writes the same rows.
//!
//! Every product writer serializes IDs across processes using Postgres advisory
//! locks. Mapping version 4 keeps raw requests and archives resolved companion
//! rows so replay never re-resolves first filing against later run identities.

use std::sync::Arc;

use bytes::Bytes;
use orrery_blob::{ArchiveEnvelope, ArchiveProtocol, ArchiveRecord, ArchiveWriter, BlobError};
use orrery_core::error::{ErrorCode, HasErrorCode, ValidationError};
use orrery_core::feedback::{Feedback, FeedbackChange, FeedbackStamp, FeedbackUpdate, NewFeedback};
use orrery_core::ids::{FeedbackId, RequestId, WorkspaceScope};
use orrery_core::patch::Patch;
use orrery_core::time::Timestamp;
use orrery_meta::{MetaError, MetaStore, TraceDeletions};
use orrery_storage::{FeedbackWrite, Storage, StorageError, WriteBatch};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::checks::{StartWindow, check_configs, check_hints};
use crate::error::IngestError;
use crate::json;
use crate::langsmith::feedback::decode_feedback;
use crate::pipeline::MAPPING_RULES;

/// The largest body of a single feedback change.
pub const MAX_FEEDBACK_BODY: usize = 1 << 20;

/// Why a single feedback change failed.
#[derive(Debug, thiserror::Error)]
pub enum FeedbackError {
    /// The body or one of its fields is invalid.
    #[error("{0}")]
    Invalid(ValidationError),
    /// The feedback does not fit its key's feedback config.
    #[error("{0}")]
    Unfit(ValidationError),
    /// A project the feedback is about does not exist in the workspace.
    #[error("the project does not exist")]
    UnknownProject,
    /// The feedback entry does not exist.
    #[error("feedback not found")]
    NotFound,
    /// The feedback is about a deleted trace (ADR 0034).
    #[error("the trace was deleted")]
    TraceDeleted,
    /// The body could not be read, or a store failed.
    #[error(transparent)]
    Ingest(#[from] IngestError),
}

impl HasErrorCode for FeedbackError {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::Invalid(_) | Self::Unfit(_) | Self::UnknownProject => ErrorCode::Unprocessable,
            Self::NotFound | Self::TraceDeleted => ErrorCode::NotFound,
            Self::Ingest(err) => err.error_code(),
        }
    }
}

impl From<StorageError> for FeedbackError {
    fn from(err: StorageError) -> Self {
        match err {
            StorageError::Invalid(invalid) => Self::Invalid(invalid),
            other => Self::Ingest(IngestError::from(other)),
        }
    }
}

impl From<MetaError> for FeedbackError {
    fn from(err: MetaError) -> Self {
        Self::Ingest(IngestError::from(err))
    }
}

impl From<BlobError> for FeedbackError {
    fn from(err: BlobError) -> Self {
        Self::Ingest(IngestError::from(err))
    }
}

/// What a single feedback request carried, as the transport saw it
/// (recorded in the archive).
#[derive(Clone, Copy, Debug)]
pub struct FeedbackRequest<'a> {
    /// The authenticated workspace.
    pub scope: WorkspaceScope,
    /// The request path.
    pub path: &'a str,
    /// `Content-Type`.
    pub content_type: Option<&'a str>,
    /// `Content-Encoding`.
    pub content_encoding: Option<&'a str>,
}

/// What an `orrery-feedback` record holds: the complete row written.
#[derive(Serialize, Deserialize)]
struct NormalizedWrite {
    op: WriteOp,
    /// The row's version ([`Feedback`] does not serialize it).
    version: u64,
    feedback: Feedback,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum WriteOp {
    Create,
    Update,
    Delete,
}

/// Refuses a body that is not sent as is (single feedback changes are
/// small; the SDKs never compress them), naming the header: the error of
/// the run endpoints would tell the client to use gzip or zstd.
fn identity_only(encoding: Option<&str>) -> Result<(), FeedbackError> {
    match encoding.map(str::trim) {
        None | Some("" | "identity") => Ok(()),
        Some(_) => Err(FeedbackError::Invalid(ValidationError::new(
            "Content-Encoding",
            "must be identity or absent: single feedback changes are sent uncompressed",
        ))),
    }
}

/// The JSON object of a body.
fn object(body: &[u8]) -> Result<serde_json::Map<String, Value>, FeedbackError> {
    match json::parse(body) {
        Ok(Value::Object(object)) => Ok(object),
        Ok(_) => Err(FeedbackError::Invalid(ValidationError::new(
            "body",
            "must be a JSON object",
        ))),
        Err(err) => Err(FeedbackError::Invalid(ValidationError::new(
            "body",
            format!("is not valid JSON ({err})"),
        ))),
    }
}

/// A LangSmith feedback object (`POST /feedback`). `id` is optional, as
/// in LangSmith's API: without one the entry gets the id of the request
/// that created it (`request`, a `UUIDv7` the archive records, so a replay
/// assigns the same).
fn langsmith_entry(body: &[u8], request: RequestId) -> Result<NewFeedback, FeedbackError> {
    let mut object = object(body)?;
    if object.get("id").is_none_or(Value::is_null) {
        object.insert("id".to_owned(), Value::String(request.to_string()));
    }
    decode_feedback(object, None)
        .map_err(|err| FeedbackError::Invalid(ValidationError::new(err.field, err.problem)))
}

/// A merge patch (`PATCH /feedback/{id}`).
fn update_of(body: &[u8]) -> Result<FeedbackUpdate, FeedbackError> {
    serde_json::from_value(Value::Object(object(body)?)).map_err(|_| {
        FeedbackError::Invalid(ValidationError::new(
            "body",
            "score must be a boolean or a finite number; comment a string",
        ))
    })
}

/// An archived `orrery-feedback` record, parsed at any nesting its row
/// can hold ([`orrery_core::json::MAX_DEPTH`], not `serde_json`'s 128).
fn normalized_write(body: &[u8]) -> Result<NormalizedWrite, FeedbackError> {
    let invalid = || IngestError::Invalid("an archived feedback row does not decode");
    let value = json::parse(body).map_err(|_| invalid())?;
    Ok(serde_json::from_value(value).map_err(|_| invalid())?)
}

/// The feedback id of a `/feedback/{id}` path.
fn path_id(path: &str) -> Option<FeedbackId> {
    path.rsplit('/').next()?.parse().ok()
}

/// What replaying one feedback record did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FeedbackReplay {
    /// Its row was written.
    Written,
    /// Not replayed, for this reason.
    Skipped(&'static str),
}

/// Single feedback changes, archived and stored. Cheap to clone.
#[derive(Clone)]
pub struct FeedbackWriter {
    storage: Arc<dyn Storage>,
    meta: MetaStore,
    archive: Arc<ArchiveWriter>,
    window: StartWindow,
    /// For a replay, what its tombstones deleted.
    replay_fence: Option<ReplayFence>,
}

/// What a replay's tombstones deleted: the traces, and the runs that were
/// stored when they were deleted.
#[derive(Clone, Debug, Default)]
pub(crate) struct ReplayFence {
    /// The deleted traces.
    pub(crate) traces: std::collections::HashSet<orrery_core::ids::TraceId>,
    /// Their runs.
    pub(crate) runs: std::collections::HashSet<orrery_core::ids::RunId>,
}

impl ReplayFence {
    fn covers(&self, feedback: &Feedback) -> bool {
        feedback.trace_id.is_some_and(|t| self.traces.contains(&t))
            || feedback.run_id.is_some_and(|run| {
                self.runs.contains(&run)
                    || self
                        .traces
                        .contains(&orrery_core::ids::TraceId::from_uuid(run.as_uuid()))
            })
    }
}

impl std::fmt::Debug for FeedbackWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FeedbackWriter")
            .field("window", &self.window)
            .finish_non_exhaustive()
    }
}

impl FeedbackWriter {
    /// A writer over the stores; `window` bounds the start times feedback
    /// may be filed under (the window ingest accepts runs in).
    pub fn new(
        storage: Arc<dyn Storage>,
        meta: MetaStore,
        archive: Arc<ArchiveWriter>,
        window: StartWindow,
    ) -> Self {
        Self {
            storage,
            meta,
            archive,
            window,
            replay_fence: None,
        }
    }

    /// For a replay: skip changes of `fence`'s traces and runs, whatever
    /// the metadata store says.
    #[must_use]
    pub(crate) fn with_replay_fence(mut self, fence: Option<ReplayFence>) -> Self {
        self.replay_fence = fence;
        self
    }

    /// Refuses a write about a deleted trace (ADR 0034).
    async fn check_fence(
        held: &mut orrery_meta::Transaction<'_>,
        scope: &WorkspaceScope,
        writes: &[FeedbackWrite],
    ) -> Result<(), FeedbackError> {
        // The id of a root run is its trace's: a run-only write can name a
        // deleted root even when its rows are gone. Other runs are in the
        // run fence once their rows have been removed.
        let mut traces: Vec<_> = writes.iter().filter_map(|w| w.feedback.trace_id).collect();
        let runs: Vec<_> = writes.iter().filter_map(|w| w.feedback.run_id).collect();
        traces.extend(
            runs.iter()
                .map(|run| orrery_core::ids::TraceId::from_uuid(run.as_uuid())),
        );
        // Read on the connection that holds the stripe lock: a second
        // connection of the lock pool would let as many concurrent writers
        // as it has connections each hold one and wait for another (chaos
        // C-PG-03), and a review's transaction may be its pool's only one.
        if !TraceDeletions::fenced_among_with(&mut *held, scope, &traces)
            .await?
            .is_empty()
            || !TraceDeletions::fenced_runs_among_with(&mut *held, scope, &runs)
                .await?
                .is_empty()
        {
            return Err(FeedbackError::TraceDeleted);
        }
        Ok(())
    }

    /// Whether the live project `project` exists.
    async fn project_exists(
        &self,
        scope: &WorkspaceScope,
        project: orrery_core::ids::ProjectId,
    ) -> Result<bool, IngestError> {
        Ok(self.meta.projects().get(scope, project).await?.is_some())
    }

    /// Drops the filing hints of `entry` that point nowhere; fails when
    /// the project it is about does not exist, or (`strict`) when any
    /// project it names does not.
    async fn file(
        &self,
        scope: &WorkspaceScope,
        entry: &mut NewFeedback,
        received_at: Timestamp,
        strict: bool,
    ) -> Result<(), FeedbackError> {
        let named = entry.project_id;
        let unknown = check_hints(
            std::slice::from_mut(entry),
            received_at,
            self.window,
            |project| self.project_exists(scope, project),
        )
        .await?;
        if !unknown.is_empty() || (strict && named.is_some() && entry.project_id.is_none()) {
            return Err(FeedbackError::UnknownProject);
        }
        Ok(())
    }

    /// Fails when `entry` does not fit its key's feedback config (storing
    /// the config it carries when the key has none).
    async fn check_fits(
        &self,
        scope: &WorkspaceScope,
        entry: &NewFeedback,
    ) -> Result<(), FeedbackError> {
        match check_configs(&self.meta, scope, &[entry]).await?.pop() {
            Some(Some(err)) => Err(FeedbackError::Unfit(err)),
            _ => Ok(()),
        }
    }

    /// Fails when `update` changes the score or value of the row
    /// `feedback` (as changed) so that it does not fit its key's stored
    /// feedback config. A change of the comment or correction alone is
    /// not checked: feedback stored before its key's config was set (or
    /// changed) can still be annotated.
    async fn check_changed_fits(
        tx: &mut orrery_meta::Transaction<'_>,
        scope: &WorkspaceScope,
        update: &FeedbackUpdate,
        feedback: &Feedback,
    ) -> Result<(), FeedbackError> {
        if update.score == Patch::Unchanged && update.value == Patch::Unchanged {
            return Ok(());
        }
        let configs = orrery_meta::FeedbackConfigs::lock_many_with(
            tx,
            scope,
            std::slice::from_ref(&feedback.key),
        )
        .await?;
        if let Some(stored) = configs.first() {
            stored
                .config
                .check(feedback.score, feedback.value.as_ref())
                .map_err(FeedbackError::Unfit)?;
        }
        Ok(())
    }

    /// A fresh version.
    fn version(&self) -> u64 {
        self.storage.seq_clock().reserve(1).base
    }

    /// The archive record of a change, received as request `request_id`.
    fn record(
        request: &FeedbackRequest<'_>,
        request_id: RequestId,
        (protocol, stamp): (ArchiveProtocol, FeedbackStamp),
        body: Bytes,
    ) -> ArchiveRecord {
        ArchiveRecord {
            envelope: ArchiveEnvelope {
                request_id,
                received_at: stamp.at,
                workspace_id: request.scope.workspace_id(),
                protocol,
                path: request.path.to_owned(),
                content_type: request.content_type.map(str::to_owned),
                content_encoding: request.content_encoding.map(str::to_owned),
                project_hint: None,
                seq_base: stamp.version,
                seq_count: 1,
                mapping_rules: MAPPING_RULES,
                rejected_feedback: Vec::new(),
                feedback_materialized: false,
                redacted_keys: Vec::new(),
                scrubbed_ops: Vec::new(),
                scrubbed: false,
            },
            body,
        }
    }

    /// Archive resolved-row companions without changing raw body bytes, as
    /// one batch, so they share a segment rather than one for each handful
    /// of rows. `writes` is one bounded chunk, and the archive's byte budget
    /// holds back what does not fit.
    pub(crate) async fn archive_companions(
        archive: &ArchiveWriter,
        scope: &WorkspaceScope,
        writes: &[FeedbackWrite],
    ) -> Result<(), FeedbackError> {
        let records = writes
            .iter()
            .map(|write| {
                let op = if write.deleted {
                    WriteOp::Delete
                } else {
                    WriteOp::Create
                };
                Self::normalized(scope, "/internal/feedback-materialization", op, write)
            })
            .collect::<Result<Vec<_>, _>>()?;
        archive.append_all_urgent(records).await?;
        Ok(())
    }

    /// Archives original bytes and resolved companions alongside the trace write.
    async fn commit(
        &self,
        held: &mut orrery_meta::Transaction<'_>,
        scope: &WorkspaceScope,
        mut record: ArchiveRecord,
        writes: Vec<FeedbackWrite>,
    ) -> Result<(), FeedbackError> {
        Self::check_fence(held, scope, &writes).await?;
        let companion = record.envelope.protocol != ArchiveProtocol::OrreryFeedback;
        record.envelope.feedback_materialized = companion;
        // As in a request's commit: a retry cannot complete an archive that
        // refuses a record for its size, so nothing else may take it.
        self.archive.check(&record)?;
        let archived = async {
            let original = self.archive.append_urgent(record);
            let resolved = async {
                if companion {
                    Self::archive_companions(&self.archive, scope, &writes).await?;
                }
                Ok::<(), FeedbackError>(())
            };
            let (raw, snapshots) = tokio::join!(original, resolved);
            raw?;
            snapshots?;
            orrery_core::failpoint::crash(orrery_core::failpoint::FEEDBACK_ARCHIVED_BEFORE_INSERT);
            Ok::<(), FeedbackError>(())
        };
        let written = async {
            orrery_core::failpoint::hold(orrery_core::failpoint::FEEDBACK_ARCHIVED_BEFORE_INSERT)
                .await;
            let mut batch = WriteBatch::new(*scope);
            batch.feedback = writes.clone();
            batch.urgent = true;
            self.storage.write(batch).await
        };
        let (archived, written) = tokio::join!(archived, written);
        archived?;
        written?;
        Ok(())
    }

    /// The row a create of `entry` writes.
    async fn prepare(
        &self,
        scope: &WorkspaceScope,
        entry: NewFeedback,
    ) -> Result<Feedback, FeedbackError> {
        self.storage
            .prepare_feedback(scope, vec![entry])
            .await?
            .pop()
            .ok_or(FeedbackError::Ingest(IngestError::Internal(
                "a feedback create prepared no row",
            )))
    }

    /// LangSmith's `POST /feedback`: creates feedback, idempotently by id,
    /// for runs whether they are stored yet or not.
    pub async fn create_langsmith(
        &self,
        request: FeedbackRequest<'_>,
        body: Bytes,
    ) -> Result<Feedback, FeedbackError> {
        identity_only(request.content_encoding)?;
        let scope = request.scope;
        let received_at = Timestamp::now();
        let request_id = RequestId::new_v7();
        let mut entry = langsmith_entry(&body, request_id)?;
        self.file(&scope, &mut entry, received_at, false).await?;
        self.check_fits(&scope, &entry).await?;
        let mut held = self.meta.lock_feedback(&scope, &[entry.id]).await?;
        let stamp = FeedbackStamp {
            at: received_at,
            version: self.version(),
        };
        entry.written = Some(stamp);
        let row = self.prepare(&scope, entry).await?;
        let record = Self::record(
            &request,
            request_id,
            (ArchiveProtocol::LangsmithFeedback, stamp),
            body,
        );
        let write = FeedbackWrite {
            feedback: row.clone(),
            deleted: false,
        };
        self.commit(&mut held, &scope, record, vec![write]).await?;
        tracing::debug!(feedback = %row.id, "feedback created");
        Ok(row)
    }

    /// LangSmith's `PATCH /feedback/{id}`: applies a merge patch of
    /// `score`, `value`, `comment` and `correction`.
    pub async fn update_langsmith(
        &self,
        request: FeedbackRequest<'_>,
        id: FeedbackId,
        body: Bytes,
    ) -> Result<Feedback, FeedbackError> {
        identity_only(request.content_encoding)?;
        let update = update_of(&body)?;
        let scope = request.scope;
        let mut held = self.meta.lock_feedback(&scope, &[id]).await?;
        // Stamped once the change holds the id: a later change gets a
        // later version.
        let stamp = FeedbackStamp {
            at: Timestamp::now(),
            version: self.version(),
        };
        let change = FeedbackChange::Update(update.clone());
        let writes = self
            .storage
            .prepare_feedback_change(&scope, id, &change, Some(stamp))
            .await?;
        let row = writes
            .first()
            .map(|write| write.feedback.clone())
            .ok_or(FeedbackError::NotFound)?;
        Self::check_changed_fits(&mut held, &scope, &update, &row).await?;
        let record = Self::record(
            &request,
            RequestId::new_v7(),
            (ArchiveProtocol::LangsmithFeedbackUpdate, stamp),
            body,
        );
        self.commit(&mut held, &scope, record, writes).await?;
        Ok(row)
    }

    /// LangSmith's `DELETE /feedback/{id}`.
    pub async fn delete_langsmith(
        &self,
        request: FeedbackRequest<'_>,
        id: FeedbackId,
    ) -> Result<(), FeedbackError> {
        let scope = request.scope;
        let mut held = self.meta.lock_feedback(&scope, &[id]).await?;
        let stamp = FeedbackStamp {
            at: Timestamp::now(),
            version: self.version(),
        };
        let writes = self
            .storage
            .prepare_feedback_change(&scope, id, &FeedbackChange::Delete, Some(stamp))
            .await?;
        if writes.is_empty() {
            return Err(FeedbackError::NotFound);
        }
        let record = Self::record(
            &request,
            RequestId::new_v7(),
            (ArchiveProtocol::LangsmithFeedbackDelete, stamp),
            Bytes::new(),
        );
        self.commit(&mut held, &scope, record, writes).await
    }

    /// The archive record of an orrery API change: the row it writes.
    fn normalized(
        scope: &WorkspaceScope,
        path: &str,
        op: WriteOp,
        write: &FeedbackWrite,
    ) -> Result<ArchiveRecord, FeedbackError> {
        let body = serde_json::to_vec(&NormalizedWrite {
            op,
            version: write.feedback.version,
            feedback: write.feedback.clone(),
        })
        .map_err(|_| IngestError::Internal("a feedback row did not serialize"))?;
        let request = FeedbackRequest {
            scope: *scope,
            path,
            content_type: Some("application/json"),
            content_encoding: None,
        };
        let stamp = FeedbackStamp {
            at: write.feedback.modified_at,
            version: write.feedback.version,
        };
        Ok(Self::record(
            &request,
            RequestId::new_v7(),
            (ArchiveProtocol::OrreryFeedback, stamp),
            Bytes::from(body),
        ))
    }

    /// orrery's `POST /feedback`: creates feedback (idempotently by id).
    /// Every project it names must exist.
    pub async fn create(
        &self,
        scope: &WorkspaceScope,
        entry: NewFeedback,
    ) -> Result<Feedback, FeedbackError> {
        self.create_filed(scope, entry, true).await
    }

    /// The feedback of a leased job, on a run its grants name: a project
    /// deleted since the job was enqueued is a hint it drops, as LangSmith
    /// feedback does, because a tombstone does not invalidate the target
    /// (data model 12.1, rows 10 and 17).
    pub async fn create_for_job(
        &self,
        scope: &WorkspaceScope,
        entry: NewFeedback,
    ) -> Result<Feedback, FeedbackError> {
        self.create_filed(scope, entry, false).await
    }

    /// Validates and writes `entry`, filed as [`Self::file`] says.
    async fn create_filed(
        &self,
        scope: &WorkspaceScope,
        mut entry: NewFeedback,
        strict: bool,
    ) -> Result<Feedback, FeedbackError> {
        entry.validate().map_err(FeedbackError::Invalid)?;
        let received_at = Timestamp::now();
        self.file(scope, &mut entry, received_at, strict).await?;
        self.check_fits(scope, &entry).await?;
        let mut held = self.meta.lock_feedback(scope, &[entry.id]).await?;
        self.write_entry(&mut held, scope, entry, received_at).await
    }

    /// Writes an already validated entry; its caller serializes the id.
    async fn write_entry(
        &self,
        held: &mut orrery_meta::Transaction<'_>,
        scope: &WorkspaceScope,
        mut entry: NewFeedback,
        received_at: Timestamp,
    ) -> Result<Feedback, FeedbackError> {
        entry.written = Some(FeedbackStamp {
            at: received_at,
            version: self.version(),
        });
        let row = self.prepare(scope, entry).await?;
        let write = FeedbackWrite {
            feedback: row,
            deleted: false,
        };
        let record = Self::normalized(scope, "/api/v1/feedback", WriteOp::Create, &write)?;
        let row = write.feedback.clone();
        self.commit(held, scope, record, vec![write]).await?;
        Ok(row)
    }

    /// Writes a bounded annotation review under the caller's queue/item
    /// transaction. All validation uses that connection, including shared
    /// config/project locks, so a pool with one connection cannot deadlock.
    /// The caller marks the item only after every durable write succeeds.
    pub async fn create_review(
        &self,
        tx: &mut orrery_meta::Transaction<'_>,
        scope: &WorkspaceScope,
        mut entries: Vec<NewFeedback>,
    ) -> Result<Vec<Feedback>, FeedbackError> {
        use orrery_core::feedback::FeedbackSourceType;
        use orrery_meta::{FeedbackConfigs, Projects};
        use std::collections::{BTreeSet, HashMap};

        if entries.len() > 100 {
            return Err(FeedbackError::Invalid(ValidationError::new(
                "scores",
                "at most 100 entries",
            )));
        }
        let mut projects = BTreeSet::new();
        let mut keys = BTreeSet::new();
        for entry in &entries {
            entry.validate().map_err(FeedbackError::Invalid)?;
            if entry.source_type != FeedbackSourceType::App || entry.feedback_config.is_some() {
                return Err(FeedbackError::Invalid(ValidationError::new(
                    "scores",
                    "reviews use existing configs and app feedback",
                )));
            }
            projects.insert(entry.project_id.ok_or(FeedbackError::UnknownProject)?);
            keys.insert(entry.key.clone());
        }
        for project in &projects {
            if !Projects::exists_with(tx, scope, *project).await? {
                return Err(FeedbackError::UnknownProject);
            }
        }
        let keys: Vec<String> = keys.into_iter().collect();
        let configs: HashMap<String, _> = FeedbackConfigs::lock_many_with(tx, scope, &keys)
            .await?
            .into_iter()
            .map(|row| (row.feedback_key, row.config))
            .collect();
        let received_at = Timestamp::now();
        let unknown = check_hints(&mut entries, received_at, self.window, |id| {
            std::future::ready(Ok(projects.contains(&id)))
        })
        .await?;
        if !unknown.is_empty() {
            return Err(FeedbackError::UnknownProject);
        }
        for entry in &entries {
            let config = configs.get(&entry.key).ok_or_else(|| {
                FeedbackError::Invalid(ValidationError::new(
                    "key",
                    "review key has no feedback config",
                ))
            })?;
            config
                .check(entry.score, entry.value.as_ref())
                .map_err(FeedbackError::Unfit)?;
        }
        let ids: Vec<_> = entries.iter().map(|entry| entry.id).collect();
        orrery_meta::lock_feedback_with(tx, scope, &ids).await?;
        let mut written = Vec::with_capacity(entries.len());
        for entry in entries {
            // Reuse the caller's transaction, including its feedback stripes;
            // a one-connection pool never needs another connection here.
            written.push(self.write_entry(tx, scope, entry, received_at).await?);
        }
        Ok(written)
    }

    /// orrery's `PATCH /feedback/{id}`.
    pub async fn update(
        &self,
        scope: &WorkspaceScope,
        id: FeedbackId,
        update: FeedbackUpdate,
    ) -> Result<Feedback, FeedbackError> {
        let change = FeedbackChange::Update(update.clone());
        let mut held = self.meta.lock_feedback(scope, &[id]).await?;
        let mut writes = self
            .storage
            .prepare_feedback_change(scope, id, &change, None)
            .await?;
        let write = writes.pop().ok_or(FeedbackError::NotFound)?;
        Self::check_changed_fits(&mut held, scope, &update, &write.feedback).await?;
        let path = format!("/api/v1/feedback/{id}");
        let record = Self::normalized(scope, &path, WriteOp::Update, &write)?;
        let row = write.feedback.clone();
        self.commit(&mut held, scope, record, vec![write]).await?;
        Ok(row)
    }

    /// orrery's `DELETE /feedback/{id}`.
    pub async fn delete(
        &self,
        scope: &WorkspaceScope,
        id: FeedbackId,
    ) -> Result<(), FeedbackError> {
        let mut held = self.meta.lock_feedback(scope, &[id]).await?;
        let writes = self
            .storage
            .prepare_feedback_change(scope, id, &FeedbackChange::Delete, None)
            .await?;
        // The record is the newest row's tombstone; replay tombstones it
        // (the rows of an id filed twice share it but for the filing).
        let first = writes.first().ok_or(FeedbackError::NotFound)?;
        let path = format!("/api/v1/feedback/{id}");
        let record = Self::normalized(scope, &path, WriteOp::Delete, first)?;
        self.commit(&mut held, scope, record, writes).await
    }

    /// Replays an archived feedback change: writes the row it wrote, with
    /// its recorded receive time and version, without archiving it again.
    pub(crate) async fn replay(
        &self,
        envelope: &ArchiveEnvelope,
        body: &[u8],
    ) -> Result<FeedbackReplay, FeedbackError> {
        if envelope.feedback_materialized {
            return Ok(FeedbackReplay::Skipped(
                "feedback is materialized in companion records",
            ));
        }
        let scope = WorkspaceScope::new(envelope.workspace_id);
        if envelope.seq_count != 1 {
            return Err(
                IngestError::Invalid("an archived feedback change has another seq block").into(),
            );
        }
        identity_only(envelope.content_encoding.as_deref())?;
        let stamp = FeedbackStamp {
            at: envelope.received_at,
            version: envelope.seq_base,
        };
        let _held;
        let write = match envelope.protocol {
            ArchiveProtocol::LangsmithFeedback => {
                let mut entry = json::with_mapping_rules(envelope.mapping_rules, || {
                    langsmith_entry(body, envelope.request_id)
                })?;
                match self.file(&scope, &mut entry, stamp.at, false).await {
                    Err(FeedbackError::UnknownProject) => {
                        return Ok(FeedbackReplay::Skipped("project deleted since"));
                    }
                    other => other?,
                }
                entry.written = Some(stamp);
                entry.legacy_filing = envelope.mapping_rules < 4;
                _held = self.meta.lock_feedback(&scope, &[entry.id]).await?;
                vec![FeedbackWrite {
                    feedback: self.prepare(&scope, entry).await?,
                    deleted: false,
                }]
            }
            ArchiveProtocol::LangsmithFeedbackUpdate | ArchiveProtocol::LangsmithFeedbackDelete => {
                let id = path_id(&envelope.path)
                    .ok_or(IngestError::Invalid("the archived path names no feedback"))?;
                _held = self.meta.lock_feedback(&scope, &[id]).await?;
                let change = if envelope.protocol == ArchiveProtocol::LangsmithFeedbackUpdate {
                    FeedbackChange::Update(json::with_mapping_rules(
                        envelope.mapping_rules,
                        || update_of(body),
                    )?)
                } else {
                    FeedbackChange::Delete
                };
                let writes = self
                    .storage
                    .prepare_feedback_change(&scope, id, &change, Some(stamp))
                    .await?;
                if writes.is_empty() {
                    return Ok(FeedbackReplay::Skipped("feedback not found"));
                }
                writes
            }
            ArchiveProtocol::OrreryFeedback => {
                let normalized =
                    json::with_mapping_rules(envelope.mapping_rules, || normalized_write(body))?;
                let mut feedback = normalized.feedback;
                _held = self.meta.lock_feedback(&scope, &[feedback.id]).await?;
                feedback.version = normalized.version;
                vec![FeedbackWrite {
                    feedback,
                    deleted: normalized.op == WriteOp::Delete,
                }]
            }
            _ => return Ok(FeedbackReplay::Skipped("not a feedback change")),
        };
        if let Some(fence) = &self.replay_fence
            && write.iter().any(|w| fence.covers(&w.feedback))
        {
            return Ok(FeedbackReplay::Skipped("trace deleted since"));
        }
        let mut batch = WriteBatch::new(scope);
        batch.feedback = write;
        batch.urgent = true;
        self.storage.write(batch).await?;
        Ok(FeedbackReplay::Written)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn bodies_decode_or_name_what_is_wrong() {
        assert!(identity_only(None).is_ok());
        assert!(identity_only(Some("identity")).is_ok());
        match identity_only(Some("gzip")) {
            Err(FeedbackError::Invalid(err)) => {
                assert_eq!(err.field, "Content-Encoding");
                assert!(!err.to_string().contains("use gzip"), "{err}");
            }
            other => panic!("{other:?}"),
        }
        let run = orrery_core::ids::RunId::new_v7();
        let request = RequestId::new_v7();
        let id = FeedbackId::new_v7();
        let entry = langsmith_entry(
            json!({"id": id.to_string(), "run_id": run.to_string(), "key": "k"})
                .to_string()
                .as_bytes(),
            request,
        )
        .unwrap();
        assert_eq!((entry.run_id, entry.id), (Some(run), id));
        // Without an id, the entry gets the request's.
        for body in [
            json!({"run_id": run.to_string(), "key": "k"}),
            json!({"id": null, "run_id": run.to_string(), "key": "k"}),
        ] {
            let entry = langsmith_entry(body.to_string().as_bytes(), request).unwrap();
            assert_eq!(entry.id.to_string(), request.to_string());
        }
        for (body, field) in [
            (&b"[]"[..], "body"),
            (b"{", "body"),
            (br#"{"id": "not-a-uuid", "key": "k"}"#, "id"),
        ] {
            match langsmith_entry(body, request) {
                Err(FeedbackError::Invalid(err)) => assert_eq!(err.field, field),
                other => panic!("{other:?}"),
            }
        }
        let update = update_of(br#"{"score": 0.5, "comment": null}"#).unwrap();
        assert_eq!(
            update.score,
            orrery_core::patch::Patch::Set(orrery_core::feedback::Score::Number(0.5))
        );
        assert!(update_of(br#"{"score": "high"}"#).is_err());
        let id = FeedbackId::new_v7();
        assert_eq!(path_id(&format!("/langsmith/feedback/{id}")), Some(id));
        assert_eq!(path_id("/langsmith/feedback/x"), None);
        assert_eq!(
            FeedbackError::Unfit(ValidationError::new("score", "x")).error_code(),
            ErrorCode::Unprocessable
        );
        assert_eq!(FeedbackError::NotFound.error_code(), ErrorCode::NotFound);
    }

    #[test]
    fn normalized_rows_round_trip_with_their_version() {
        let mut entry = NewFeedback::new(FeedbackId::new_v7(), "k");
        entry.project_id = Some(orrery_core::ids::ProjectId::new_v7());
        entry.score = Some(orrery_core::feedback::Score::Bool(true));
        entry.value = Some(json!({"label": "x"}));
        let feedback = entry.into_feedback(Timestamp::now(), 42).unwrap();
        let text = serde_json::to_string(&NormalizedWrite {
            op: WriteOp::Delete,
            version: feedback.version,
            feedback: feedback.clone(),
        })
        .unwrap();
        let back = normalized_write(text.as_bytes()).unwrap();
        assert!(back.op == WriteOp::Delete);
        assert_eq!(back.version, 42);
        let mut restored = back.feedback;
        restored.version = back.version;
        assert_eq!(restored, feedback);

        // Rows hold values nested deeper than serde_json's own limit.
        let mut deep = json!(1);
        for _ in 0..300 {
            deep = json!([deep]);
        }
        let mut entry = NewFeedback::new(FeedbackId::new_v7(), "k");
        entry.run_id = Some(orrery_core::ids::RunId::new_v7());
        entry.value = Some(deep.clone());
        entry.correction = Some(deep.clone());
        let feedback = entry.into_feedback(Timestamp::now(), 7).unwrap();
        let text = serde_json::to_vec(&NormalizedWrite {
            op: WriteOp::Create,
            version: feedback.version,
            feedback,
        })
        .unwrap();
        let back = normalized_write(&text).unwrap();
        assert_eq!(back.feedback.value, Some(deep.clone()));
        assert_eq!(back.feedback.correction, Some(deep));
        assert!(normalized_write(b"{}").is_err());
    }
}
