//! The ingest pipeline (`docs/architecture.md` sections 5.1 and 5.2,
//! `docs/contracts/langsmith-compat.md` sections 2.4, 2.5 and 4).
//!
//! [`Ingest`] takes requests of every protocol from their body to
//! acknowledged events; the LangSmith endpoints are in [`langsmith`], the
//! OTLP one in [`otlp`]. Every request goes through the same steps:
//!
//! 1. **Receive**: the raw body is read within the size limit and the
//!    memory budget.
//! 2. **Decode**: the body is decompressed as a stream, every decoded
//!    byte charged to the memory budget, then ([`decode`], on the
//!    blocking pool) each operation's typed fields, event fields and draft
//!    placement are decoded. An invalid operation of a batch is dropped
//!    and counted; the single-operation endpoints answer it with 422.
//! 3. **Place** ([`place`]): projects are resolved (cached), stored
//!    identities are fetched where the request needs them, and each
//!    operation becomes a run event with its request's `event_id` and
//!    `seq`.
//! 4. **Offload** and 5. **commit** ([`commit`]): payloads over 64 KiB go
//!    to the blob store; the raw request is archived and the events,
//!    attachments and feedback are written, concurrently, through both
//!    group commits; the request is acknowledged when both succeeded. A
//!    single-operation request closes both groups at once: it is sent
//!    from the traced code itself, not from a background batcher.
//!
//! Updates whose project is still unknown are deferred and resolved in
//! the background ([`deferral`]).

mod commit;
mod decode;
mod deferral;
mod drops;
mod langsmith;
mod otlp;
mod place;
mod replay;
mod scrub;
mod scrub_langsmith;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use futures_util::Stream;
use orrery_blob::{ArchiveProtocol, ArchiveWriter, BlobStore};
use orrery_core::ids::{ProjectId, RequestId, RunId, TraceId, WorkspaceId, WorkspaceScope};
use orrery_core::job::{ProjectGrant, TraceGrant};
use orrery_core::metrics::{IngestLabels, ProtocolLabels, gauge_value, metrics};
use orrery_core::redaction::KeySet;
use orrery_core::seq::SeqBlock;
use orrery_core::time::Timestamp;
use orrery_meta::MetaStore;
use orrery_storage::Storage;
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tracing::Instrument as _;

use self::decode::{Candidate, Decoded};
use self::drops::DropSummary;
pub use self::otlp::{OtlpOutcome, OtlpRequest, OtlpTransport};
use self::place::Placed;
use self::replay::ReplayState;
pub use self::replay::{CORRUPT_SEGMENT, ReplayMode, ReplayReport, Replayed};
pub use self::scrub::{ScrubError, Scrubbed, Scrubber};
pub use self::scrub_langsmith::Tombstoned;
use crate::body::{self, BodyLimits, ContentEncoding};
use crate::budget::{MemoryBudget, Reservation};
use crate::counters::{CountersSnapshot, IngestCounters};
use crate::deferred::DeferredQueue;
use crate::error::{IngestError, RejectReason};
use crate::prices::PriceCache;
use crate::resolve::fence::TraceFence;
use crate::resolve::identities::IdentityCache;
use crate::resolve::projects::ProjectResolver;
use crate::resolve::redaction::RedactionCache;
use crate::shape::{LANGSMITH_JSON_TEXT_COPIES, Shape, decoding_bytes, repaired_bytes};

/// The parts a multipart request may hold per operation of
/// [`IngestConfig::max_operations`]: an operation's main part, its field
/// parts and its attachments.
pub const PARTS_PER_OPERATION: usize = 8;

/// The version of the mapping from LangSmith operations to run events,
/// recorded in the archive envelope of every LangSmith request so a replay
/// can tell which rules produced the stored events (OTLP has its own,
/// [`crate::otlp::MAPPING_RULES`]).
pub const MAPPING_RULES: u32 = 5;

/// The stores ingest writes to.
#[derive(Clone, Debug)]
pub struct IngestStores {
    /// The trace store.
    pub storage: Arc<dyn Storage>,
    /// The metadata store (projects).
    pub meta: MetaStore,
    /// The blob store (offloaded payloads, attachments).
    pub blob: BlobStore,
    /// The raw request archive.
    pub archive: Arc<ArchiveWriter>,
}

/// Tuning of ingest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IngestConfig {
    /// Body size limits.
    pub body: BodyLimits,
    /// Bytes requests in flight may hold together.
    pub buffer_bytes: usize,
    /// How long a request waits for buffer space before it gets 429.
    pub buffer_wait: Duration,
    /// The most operations (LangSmith runs and feedback entries, OTLP
    /// spans) one request may hold; a multipart request may also hold at
    /// most [`PARTS_PER_OPERATION`] times as many parts.
    pub max_operations: usize,
    /// The oldest start time accepted, before the receive time.
    pub max_start_age: Duration,
    /// The latest start time accepted, after the receive time.
    pub max_start_ahead: Duration,
    /// Runs whose identity is cached.
    pub identity_cache_runs: usize,
    /// How long project lookups are reused.
    pub project_cache_ttl: Duration,
    /// Bytes of deferred updates kept.
    pub deferred_bytes: usize,
    /// How often deferred updates are resolved again.
    pub deferred_interval: Duration,
    /// How often the model price table is checked for new rows
    /// ([`crate::prices`]).
    pub price_refresh_interval: Duration,
    /// How long a request waits for its archive and trace writes before it
    /// is answered as unavailable.
    pub commit_deadline: Duration,
}

impl Default for IngestConfig {
    fn default() -> Self {
        Self {
            body: BodyLimits::default(),
            buffer_bytes: 1024 * 1024 * 1024,
            buffer_wait: Duration::from_secs(5),
            max_operations: 100_000,
            max_start_age: Duration::from_secs(400 * 24 * 3600),
            max_start_ahead: Duration::from_secs(24 * 3600),
            identity_cache_runs: 262_144,
            project_cache_ttl: Duration::from_secs(60),
            deferred_bytes: 64 * 1024 * 1024,
            deferred_interval: Duration::from_millis(250),
            price_refresh_interval: Duration::from_secs(30),
            commit_deadline: Duration::from_secs(30),
        }
    }
}

/// What one request carried, as the transport saw it.
#[derive(Clone, Copy, Debug)]
pub struct RequestInfo<'a> {
    /// The authenticated workspace.
    pub scope: WorkspaceScope,
    /// For a leased job's key, the only trace and project the request may
    /// write (`docs/adr/0014-worker-tokens-and-lease-bound-job-keys.md`):
    /// any operation outside them, any feedback part and any attachment
    /// refuses the whole request ([`IngestError::Forbidden`]) before
    /// anything is stored.
    pub job_trace: Option<&'a TraceGrant>,
    /// The request path (recorded in the archive).
    pub path: &'a str,
    /// `Content-Type`.
    pub content_type: Option<&'a str>,
    /// `Content-Encoding`.
    pub content_encoding: Option<&'a str>,
    /// `Content-Length`, when the body is not chunked.
    pub content_length: Option<u64>,
}

/// What happened to the operations of an acknowledged request.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IngestOutcome {
    /// Operations written.
    pub accepted: usize,
    /// Operations and parts dropped.
    pub rejected: usize,
    /// Duplicate creates dropped.
    pub duplicates: usize,
    /// Updates deferred until their run is known.
    pub deferred: usize,
    /// Feedback entries written.
    pub feedback: usize,
}

/// A request whose body was read.
struct InFlight {
    scope: WorkspaceScope,
    /// The trace a job key may write ([`RequestInfo::job_trace`]).
    job_trace: Option<TraceGrant>,
    request_id: RequestId,
    received_at: Timestamp,
    protocol: ArchiveProtocol,
    path: String,
    content_type: Option<String>,
    content_encoding: Option<String>,
    encoding: ContentEncoding,
    raw: Bytes,
    reservation: Reservation,
    /// A single operation, sent from the caller's own code path: its group
    /// commits do not wait for others to group with.
    urgent: bool,
    /// The version of the mapping rules that turn the request into events.
    mapping_rules: u32,
    /// The project the request names as a whole (OTLP's
    /// `Langsmith-Project` header), recorded in the archive.
    project_hint: Option<String>,
    /// The request's span: its id, workspace and protocol on every log
    /// line of its placement and commit.
    span: tracing::Span,
    /// The `seq` block recorded in the archive, for a replayed request:
    /// its events get the same `seq` as when it was first ingested.
    pinned_seq: Option<SeqBlock>,
    /// A request replayed from the archive: it is not archived again.
    replay: bool,
    /// What the replay of this request's workspace keeps between records.
    replay_state: Option<Arc<ReplayState>>,
    /// The positions of the feedback entries refused when the request was
    /// received, for a replayed request ([`ArchiveEnvelope`]'s
    /// `rejected_feedback`).
    ///
    /// [`ArchiveEnvelope`]: orrery_blob::ArchiveEnvelope
    rejected_feedback: Vec<u32>,
    /// Replay uses resolved companion rows for feedback from this request.
    feedback_materialized: bool,
    /// For a replayed request, the attribute keys to remove (from its
    /// envelope); a live request reads its workspace's policy.
    redaction: Option<KeySet>,
    /// The attribute keys removed from this request, for the archive.
    removed_keys: Vec<String>,
    /// The positions a replay skips ([`ArchiveEnvelope`]'s `scrubbed_ops`).
    ///
    /// [`ArchiveEnvelope`]: orrery_blob::ArchiveEnvelope
    scrubbed_ops: Vec<u32>,
}

impl InFlight {
    /// What the replay of this request's workspace keeps, for a replayed
    /// request.
    fn replay(&self) -> Option<&ReplayState> {
        self.replay_state.as_deref()
    }
}

/// Trace ingest of every protocol. Cheap to clone; clones share the
/// memory budget, caches, counters and the deferred queue.
#[derive(Clone)]
pub struct Ingest {
    inner: Arc<Inner>,
    task: Arc<Mutex<Option<JoinHandle<()>>>>,
    /// The price refresh loop and the notification that stops it.
    price_task: Arc<Mutex<Option<JoinHandle<()>>>>,
    price_stop: Arc<Notify>,
}

struct Inner {
    stores: IngestStores,
    config: IngestConfig,
    budget: MemoryBudget,
    projects: ProjectResolver,
    identities: IdentityCache,
    counters: IngestCounters,
    deferred: DeferredQueue,
    prices: Arc<PriceCache>,
    redaction: RedactionCache,
    fence: TraceFence,
    stop: Notify,
}

impl std::fmt::Debug for Ingest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ingest")
            .field("config", &self.inner.config)
            .finish_non_exhaustive()
    }
}

/// Counts a finished ingest request of `protocol` by its result.
fn observed<T>(
    protocol: ArchiveProtocol,
    result: Result<T, IngestError>,
) -> Result<T, IngestError> {
    let label = match &result {
        Ok(_) => "ok",
        Err(err) => err.kind(),
    };
    metrics()
        .ingest_requests
        .get_or_create(&IngestLabels {
            protocol: protocol.as_str(),
            result: label,
        })
        .inc();
    result
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, IngestError> + Send + 'static,
) -> Result<T, IngestError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| IngestError::Internal("a decoding task failed"))?
}

impl Ingest {
    /// Starts ingest over `stores`, with its deferred-update resolver
    /// running on the current Tokio runtime.
    pub fn start(stores: IngestStores, config: IngestConfig) -> Self {
        let inner = Arc::new(Inner {
            budget: MemoryBudget::new(config.buffer_bytes, config.buffer_wait),
            projects: ProjectResolver::new(stores.meta.clone(), config.project_cache_ttl),
            identities: IdentityCache::new(config.identity_cache_runs),
            counters: IngestCounters::default(),
            deferred: DeferredQueue::new(config.deferred_bytes),
            prices: Arc::new(PriceCache::new(stores.meta.clone())),
            redaction: RedactionCache::new(stores.meta.clone()),
            fence: TraceFence::new(stores.meta.clone()),
            stop: Notify::new(),
            stores,
            config,
        });
        let task = tokio::spawn(deferral::resolve_loop(Arc::clone(&inner)));
        let price_stop = Arc::new(Notify::new());
        let price_task = tokio::spawn(crate::prices::refresh_loop(
            Arc::clone(&inner.prices),
            inner.config.price_refresh_interval,
            Arc::clone(&price_stop),
        ));
        Self {
            inner,
            task: Arc::new(Mutex::new(Some(task))),
            price_task: Arc::new(Mutex::new(Some(price_task))),
            price_stop,
        }
    }

    /// Loads the model prices now, whatever changed: at startup, and after
    /// this process added a price, so the next event is priced with it.
    /// Returns the number of rows.
    pub async fn reload_prices(&self) -> Result<usize, IngestError> {
        self.inner.prices.reload().await.map_err(|err| {
            tracing::warn!(error = %err, "model prices could not be loaded");
            IngestError::Unavailable("metadata store")
        })
    }

    /// The configuration.
    pub fn config(&self) -> &IngestConfig {
        &self.inner.config
    }

    /// The counters.
    pub fn counters(&self) -> CountersSnapshot {
        self.inner.counters.snapshot()
    }

    /// Forgets what this process cached about project `project_id`:
    /// call it after deleting or renaming the project, so runs sent next
    /// never land in the deleted project or under the old name.
    pub fn forget_project(&self, scope: &WorkspaceScope, project_id: ProjectId) {
        self.inner.projects.forget(scope.workspace_id(), project_id);
    }

    /// Forgets what this process cached about project `project_id` of
    /// `workspace_id` when another process renamed or deleted it (a
    /// [`orrery_meta::Notice::Project`]).
    pub fn forget_notified_project(&self, workspace_id: WorkspaceId, project_id: ProjectId) {
        self.inner.projects.forget(workspace_id, project_id);
    }

    /// Forgets every cached project lookup (notifications may have been
    /// missed).
    pub fn forget_all_projects(&self) {
        self.inner.projects.forget_all();
    }

    /// Forgets the cached redaction policy of `workspace_id` (it changed
    /// here, or a [`orrery_meta::Notice::RedactionPolicy`] says so
    /// elsewhere): the next request reads it again.
    pub fn forget_redaction_policy(&self, workspace_id: WorkspaceId) {
        self.inner.redaction.forget(workspace_id);
    }

    /// Forgets every cached redaction policy (notifications may have been
    /// missed); the last ones read stay as the fallback.
    pub fn forget_all_redaction_policies(&self) {
        self.inner.redaction.forget_all();
    }

    /// Records that `traces` of `scope` were just fenced, so this process
    /// stops writing them at once (others within the fence's lifetime).
    pub fn fence_traces(&self, scope: &WorkspaceScope, traces: &[TraceId]) {
        self.inner.fence.add(scope.workspace_id(), traces);
    }

    /// Number of updates waiting for their run's project.
    pub fn deferred_len(&self) -> usize {
        self.inner.deferred.len()
    }

    /// Sets ingest's gauges (the memory budget and the deferred updates);
    /// called when the metrics are scraped.
    pub fn record_gauges(&self) {
        self.inner.budget.record_gauges();
        metrics()
            .ingest_deferred_updates
            .set(gauge_value(self.deferred_len()));
    }

    /// Stops the deferred-update resolver and writes what it holds:
    /// resolved updates to their project, the rest to `default`. Call it
    /// after the HTTP server stopped and before the stores shut down.
    pub async fn shutdown(&self) {
        self.price_stop.notify_one();
        let price_task = self.price_task.lock().ok().and_then(|mut task| task.take());
        if let Some(task) = price_task {
            let _ = task.await;
        }
        self.inner.stop.notify_one();
        let task = self.task.lock().ok().and_then(|mut task| task.take());
        if let Some(task) = task
            && let Err(err) = task.await
        {
            tracing::error!(error = %err, "the deferred-update resolver failed");
        }
    }
}

/// Whether a job key may write `candidate`: an operation of the granted
/// trace naming the granted project, no reference example other than the
/// granted one, without attachments.
fn check_job_trace(grant: &TraceGrant, candidate: &Candidate) -> Result<(), IngestError> {
    let head = &candidate.head;
    let in_trace = head.trace_id == Some(grant.trace_id)
        || (head.trace_id.is_none()
            && head.parent_run_id.is_none()
            && TraceId::from_uuid(head.id.as_uuid()) == grant.trace_id);
    if !in_trace {
        return Err(IngestError::Forbidden("a run of another trace"));
    }
    // `session_id` wins over `session_name` when both are sent.
    let in_project = match &grant.project {
        ProjectGrant::Name(name) => {
            head.session_id.is_none() && head.session_name.as_deref() == Some(name.as_str())
        }
        ProjectGrant::Id(id) => head.session_id == Some(*id),
    };
    if !in_project {
        return Err(IngestError::Forbidden(
            "a run that does not name the job's project",
        ));
    }
    if candidate
        .fields
        .reference_example_id
        .is_some_and(|example| grant.reference_example_id != Some(example))
    {
        return Err(IngestError::Forbidden(
            "a run that names another reference example",
        ));
    }
    if !candidate.attachments.is_empty() {
        return Err(IngestError::Forbidden("attachments"));
    }
    Ok(())
}

impl Inner {
    /// Reads the body of a request.
    async fn receive<S, E>(
        &self,
        info: RequestInfo<'_>,
        body: S,
        protocol: ArchiveProtocol,
    ) -> Result<InFlight, IngestError>
    where
        S: Stream<Item = Result<Bytes, E>> + Unpin,
    {
        let encoding = ContentEncoding::from_header(info.content_encoding)?;
        let mut reservation = self.budget.reservation();
        let raw = body::read_raw(
            body,
            info.content_length,
            self.config.body,
            &mut reservation,
        )
        .await?;
        metrics()
            .ingest_body_bytes
            .get_or_create(&ProtocolLabels {
                protocol: protocol.as_str(),
            })
            .inc_by(u64::try_from(raw.len()).unwrap_or(u64::MAX));
        let request_id = RequestId::new_v7();
        let span = tracing::info_span!(
            "ingest_request",
            ingest_request_id = %request_id,
            workspace = %info.scope.workspace_id(),
            protocol = ?protocol,
        );
        Ok(InFlight {
            span,
            scope: info.scope,
            job_trace: info.job_trace.cloned(),
            request_id,
            received_at: Timestamp::now(),
            protocol,
            path: info.path.to_owned(),
            content_type: info.content_type.map(str::to_owned),
            content_encoding: info.content_encoding.map(str::to_owned),
            encoding,
            raw,
            reservation,
            urgent: matches!(
                protocol,
                ArchiveProtocol::LangsmithRun | ArchiveProtocol::LangsmithPatch
            ),
            mapping_rules: MAPPING_RULES,
            project_hint: None,
            pinned_seq: None,
            replay: false,
            replay_state: None,
            rejected_feedback: Vec::new(),
            feedback_materialized: false,
            redaction: None,
            removed_keys: Vec::new(),
            scrubbed_ops: Vec::new(),
        })
    }

    /// Admits what a request's body decodes into, before it is decoded:
    /// at most [`IngestConfig::max_operations`] operations (else
    /// [`IngestError::TooManyOperations`]), and their memory and that of
    /// its values, at `value_bytes` each, reserved on top of what the
    /// request holds ([`crate::shape`]). A request that would take more
    /// than the whole budget fails with [`IngestError::ExpandsTooMuch`].
    async fn admit(
        &self,
        request: &mut InFlight,
        shape: Shape,
        value_bytes: usize,
    ) -> Result<(), IngestError> {
        let limit = self.config.max_operations;
        if shape.operations > limit {
            return Err(IngestError::TooManyOperations { limit });
        }
        let total = request
            .reservation
            .reserved()
            .saturating_add(shape.memory(value_bytes));
        match request.reservation.ensure(total).await {
            Err(IngestError::BodyTooLarge { limit }) => Err(IngestError::ExpandsTooMuch { limit }),
            other => other,
        }
    }

    /// The decoded body of a JSON request, charged to its reservation.
    async fn decoded_body(&self, request: &mut InFlight) -> Result<Bytes, IngestError> {
        let held = request.raw.len();
        let body = body::decode_to_bytes(
            request.raw.clone(),
            request.encoding,
            self.config.body,
            &mut request.reservation,
            held,
        )
        .await?;
        self.reserve_text(request, &body, LANGSMITH_JSON_TEXT_COPIES)
            .await?;
        Ok(body)
    }

    /// Reserves what decoding `body` takes on top of the raw body, `copies`
    /// of its text, before anything is built from it: as text it can be
    /// three times its size. A request that would take more than the whole
    /// budget fails with [`IngestError::ExpandsTooMuch`].
    async fn reserve_text(
        &self,
        request: &mut InFlight,
        body: &Bytes,
        copies: usize,
    ) -> Result<(), IngestError> {
        let text = {
            let body = body.clone();
            blocking(move || Ok(repaired_bytes(&body))).await?
        };
        let max_decoded = self.config.body.max_decoded_bytes;
        let total = request
            .raw
            .len()
            .saturating_add(decoding_bytes(text, copies, max_decoded));
        match request.reservation.ensure(total).await {
            Err(IngestError::BodyTooLarge { limit }) => Err(IngestError::ExpandsTooMuch { limit }),
            other => other,
        }
    }

    /// Fails with [`IngestError::Conflict`] when a create of `run_id` is
    /// stored, once `request` is archived ([`Inner::archive_conflict`]).
    async fn check_not_created(
        &self,
        request: &InFlight,
        run_id: RunId,
    ) -> Result<(), IngestError> {
        let scope = &request.scope;
        if let Some(state) = &request.replay_state
            && state.has_pending([run_id])
        {
            state.flush(&self.identities).await;
        }
        let cached = self.identities.get(scope.workspace_id(), run_id);
        let created = cached.is_some_and(|c| c.has_start) || {
            let mut lookup = vec![run_id];
            if let Some(state) = &request.replay_state {
                state.before_lookup(&mut lookup, &self.identities).await;
            }
            !lookup.is_empty()
                && self
                    .stores
                    .storage
                    .ingest_identities(scope, &lookup)
                    .await?
                    .iter()
                    .any(|s| s.has_start)
        };
        if created {
            return Err(self
                .archive_conflict(request, self.seq_for(request, 1)?)
                .await);
        }
        Ok(())
    }

    /// The `seq` block of `request`'s `operations` operations: the
    /// recorded one when it is replayed (which must have as many values),
    /// else a fresh one.
    fn seq_for(&self, request: &InFlight, operations: u32) -> Result<SeqBlock, IngestError> {
        match request.pinned_seq {
            None => Ok(self.reserve(operations)),
            Some(seq) if seq.count == operations => Ok(seq),
            Some(_) => Err(IngestError::Invalid(
                "the archived request decodes to another number of operations",
            )),
        }
    }

    /// A fresh `seq` block of `operations` values.
    fn reserve(&self, operations: u32) -> SeqBlock {
        let block = self.stores.storage.seq_clock().reserve(operations);
        SeqBlock {
            base: block.base,
            count: operations,
        }
    }

    /// Places, commits and acknowledges a batch request.
    async fn ingest(
        &self,
        request: InFlight,
        decoded: Decoded,
    ) -> Result<IngestOutcome, IngestError> {
        if let Some(grant) = &request.job_trace {
            if !decoded.feedback.is_empty() {
                return Err(IngestError::Forbidden("feedback parts"));
            }
            for candidate in &decoded.candidates {
                check_job_trace(grant, candidate)?;
            }
        }
        let mut decoded = decoded;
        if !request.scrubbed_ops.is_empty() {
            decoded
                .candidates
                .retain(|candidate| !request.scrubbed_ops.contains(&candidate.index));
        }
        let span = request.span.clone();
        async move {
            // Feedback entries take the block's values after the
            // operations: their versions, recorded with the request.
            let feedback = u32::try_from(decoded.feedback.len())
                .map_err(|_| IngestError::Invalid("too much feedback"))?;
            let seq = self.seq_for(&request, decoded.operations.saturating_add(feedback))?;
            let mut placed = self.place(&request, seq, decoded.candidates).await?;
            self.fence_placed(&request, &mut placed).await?;
            let outcome = self
                .commit(request, seq, placed, decoded.feedback, decoded.drops)
                .await?;
            tracing::debug!(
                accepted = outcome.accepted,
                rejected = outcome.rejected,
                duplicates = outcome.duplicates,
                deferred = outcome.deferred,
                feedback = outcome.feedback,
                "LangSmith batch ingested"
            );
            Ok(outcome)
        }
        .instrument(span)
        .await
    }

    /// Places, commits and acknowledges a single-operation request,
    /// answering an operation that cannot be stored with an error.
    async fn ingest_single(
        &self,
        request: InFlight,
        candidate: Candidate,
    ) -> Result<(), IngestError> {
        let span = request.span.clone();
        async move { self.ingest_single_in_span(request, candidate).await }
            .instrument(span)
            .await
    }

    async fn ingest_single_in_span(
        &self,
        request: InFlight,
        candidate: Candidate,
    ) -> Result<(), IngestError> {
        if let Some(grant) = &request.job_trace {
            check_job_trace(grant, &candidate)?;
        }
        let seq = self.seq_for(&request, 1)?;
        let mut placed = self.place(&request, seq, vec![candidate]).await?;
        self.fence_placed(&request, &mut placed).await?;
        match placed.first() {
            Some(Placed::Dropped(dropped)) => {
                return Err(match (dropped.reason, dropped.detail) {
                    (RejectReason::UnknownProject, _) => IngestError::UnknownProject,
                    (RejectReason::OutOfWindow, _) => IngestError::OutOfWindow,
                    (RejectReason::UnknownRun, _) => IngestError::RunNotFound,
                    (RejectReason::TraceDeleted, _) => IngestError::TraceDeleted,
                    (_, Some(detail)) => IngestError::InvalidOperation(detail),
                    (_, None) => IngestError::Internal("an operation was dropped"),
                });
            }
            Some(Placed::Duplicate(_)) => return Err(self.archive_conflict(&request, seq).await),
            _ => {}
        }
        self.commit(request, seq, placed, Vec::new(), DropSummary::default())
            .await
            .map(|_| ())
    }
}
