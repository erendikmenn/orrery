//! The LangSmith ingest pipeline (`docs/architecture.md` section 5.1,
//! `docs/contracts/langsmith-compat.md` sections 2.4, 2.5 and 4).
//!
//! Every request goes through the same steps:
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
mod place;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use futures_util::Stream;
use orrery_blob::{ArchiveProtocol, ArchiveWriter, BlobStore};
use orrery_core::ids::{RequestId, RunId, WorkspaceScope};
use orrery_core::seq::SeqBlock;
use orrery_core::time::Timestamp;
use orrery_meta::MetaStore;
use orrery_storage::Storage;
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tracing::Instrument as _;

use self::decode::{Candidate, Decoded, decode_batch, decode_multipart, decode_single};
use self::place::Placed;
use crate::body::{self, BodyLimits, ContentEncoding};
use crate::budget::{MemoryBudget, Reservation};
use crate::counters::{CountersSnapshot, IngestCounters};
use crate::deferred::DeferredQueue;
use crate::error::{IngestError, RejectReason};
use crate::langsmith::multipart::{AttachmentSink, read_multipart};
use crate::langsmith::op::OpKind;
use crate::resolve::identities::IdentityCache;
use crate::resolve::projects::ProjectResolver;

/// The version of the mapping from wire operations to run events,
/// recorded in every archive envelope so a replay can tell which rules
/// produced the stored events.
pub const MAPPING_RULES: u32 = 1;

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
}

impl Default for IngestConfig {
    fn default() -> Self {
        Self {
            body: BodyLimits::default(),
            buffer_bytes: 1024 * 1024 * 1024,
            buffer_wait: Duration::from_secs(5),
            max_start_age: Duration::from_secs(400 * 24 * 3600),
            max_start_ahead: Duration::from_secs(24 * 3600),
            identity_cache_runs: 262_144,
            project_cache_ttl: Duration::from_secs(60),
            deferred_bytes: 64 * 1024 * 1024,
            deferred_interval: Duration::from_millis(250),
        }
    }
}

/// What one request carried, as the transport saw it.
#[derive(Clone, Copy, Debug)]
pub struct RequestInfo<'a> {
    /// The authenticated workspace.
    pub scope: WorkspaceScope,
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
    /// The request's span: its id, workspace and protocol on every log
    /// line of its placement and commit.
    span: tracing::Span,
}

/// LangSmith ingest. Cheap to clone; clones share caches, counters and
/// the deferred queue.
#[derive(Clone)]
pub struct LangSmithIngest {
    inner: Arc<Inner>,
    task: Arc<Mutex<Option<JoinHandle<()>>>>,
}

struct Inner {
    stores: IngestStores,
    config: IngestConfig,
    budget: MemoryBudget,
    projects: ProjectResolver,
    identities: IdentityCache,
    counters: IngestCounters,
    deferred: DeferredQueue,
    stop: Notify,
}

impl std::fmt::Debug for LangSmithIngest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LangSmithIngest")
            .field("config", &self.inner.config)
            .finish_non_exhaustive()
    }
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, IngestError> + Send + 'static,
) -> Result<T, IngestError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| IngestError::Internal("a decoding task failed"))?
}

impl LangSmithIngest {
    /// Starts ingest over `stores`, with its deferred-update resolver
    /// running on the current Tokio runtime.
    pub fn start(stores: IngestStores, config: IngestConfig) -> Self {
        let inner = Arc::new(Inner {
            budget: MemoryBudget::new(config.buffer_bytes, config.buffer_wait),
            projects: ProjectResolver::new(stores.meta.clone(), config.project_cache_ttl),
            identities: IdentityCache::new(config.identity_cache_runs),
            counters: IngestCounters::default(),
            deferred: DeferredQueue::new(config.deferred_bytes),
            stop: Notify::new(),
            stores,
            config,
        });
        let task = tokio::spawn(deferral::resolve_loop(Arc::clone(&inner)));
        Self {
            inner,
            task: Arc::new(Mutex::new(Some(task))),
        }
    }

    /// The configuration.
    pub fn config(&self) -> &IngestConfig {
        &self.inner.config
    }

    /// The counters.
    pub fn counters(&self) -> CountersSnapshot {
        self.inner.counters.snapshot()
    }

    /// Number of updates waiting for their run's project.
    pub fn deferred_len(&self) -> usize {
        self.inner.deferred.len()
    }

    /// `POST /runs/multipart`.
    pub async fn multipart<S, E>(
        &self,
        info: RequestInfo<'_>,
        body: S,
    ) -> Result<IngestOutcome, IngestError>
    where
        S: Stream<Item = Result<Bytes, E>> + Unpin,
    {
        let boundary = info
            .content_type
            .and_then(|content_type| multer::parse_boundary(content_type).ok())
            .ok_or(IngestError::Invalid(
                "the body must be multipart/form-data with a boundary",
            ))?;
        let mut request = self
            .inner
            .receive(info, body, ArchiveProtocol::LangsmithMultipart)
            .await?;
        let limits = self.inner.config.body;
        let held = request.raw.len();
        let stream = body::decode_stream(request.raw.clone(), request.encoding, limits);
        let sink = AttachmentSink {
            blob: &self.inner.stores.blob,
            scope: request.scope,
            request_id: request.request_id,
            limit: u64::try_from(limits.max_decoded_bytes).unwrap_or(u64::MAX),
        };
        let parts =
            read_multipart(stream, &boundary, &sink, &mut request.reservation, held).await?;
        let decoded = blocking(move || Ok(decode_multipart(parts))).await?;
        self.inner.ingest(request, decoded).await
    }

    /// `POST /runs/batch`.
    pub async fn batch<S, E>(
        &self,
        info: RequestInfo<'_>,
        body: S,
    ) -> Result<IngestOutcome, IngestError>
    where
        S: Stream<Item = Result<Bytes, E>> + Unpin,
    {
        let mut request = self
            .inner
            .receive(info, body, ArchiveProtocol::LangsmithBatch)
            .await?;
        let body = self.inner.decoded_body(&mut request).await?;
        let decoded = blocking(move || decode_batch(&body)).await?;
        self.inner.ingest(request, decoded).await
    }

    /// `POST /runs`: one create. Fails with [`IngestError::Conflict`] when
    /// the run was created before.
    pub async fn create_run<S, E>(&self, info: RequestInfo<'_>, body: S) -> Result<(), IngestError>
    where
        S: Stream<Item = Result<Bytes, E>> + Unpin,
    {
        let mut request = self
            .inner
            .receive(info, body, ArchiveProtocol::LangsmithRun)
            .await?;
        let body = self.inner.decoded_body(&mut request).await?;
        let candidate = blocking(move || decode_single(&body, OpKind::Post, None)).await?;
        self.inner
            .check_not_created(&request.scope, candidate.head.id)
            .await?;
        self.inner.ingest_single(request, candidate).await
    }

    /// `PATCH /runs/{run_id}`: one update. Fails with
    /// [`IngestError::RunNotFound`] when it has no `dotted_order` and the
    /// run is not stored.
    pub async fn update_run<S, E>(
        &self,
        info: RequestInfo<'_>,
        run_id: RunId,
        body: S,
    ) -> Result<(), IngestError>
    where
        S: Stream<Item = Result<Bytes, E>> + Unpin,
    {
        let mut request = self
            .inner
            .receive(info, body, ArchiveProtocol::LangsmithPatch)
            .await?;
        let body = self.inner.decoded_body(&mut request).await?;
        let candidate = blocking(move || decode_single(&body, OpKind::Patch, Some(run_id))).await?;
        self.inner.ingest_single(request, candidate).await
    }

    /// Stops the deferred-update resolver and writes what it holds:
    /// resolved updates to their project, the rest to `default`. Call it
    /// after the HTTP server stopped and before the stores shut down.
    pub async fn shutdown(&self) {
        self.inner.stop.notify_one();
        let task = self.task.lock().ok().and_then(|mut task| task.take());
        if let Some(task) = task
            && let Err(err) = task.await
        {
            tracing::error!(error = %err, "the deferred-update resolver failed");
        }
    }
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
        let request_id = RequestId::new_v7();
        let span = tracing::info_span!(
            "langsmith_request",
            %request_id,
            workspace = %info.scope.workspace_id(),
            protocol = ?protocol,
        );
        Ok(InFlight {
            span,
            scope: info.scope,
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
        })
    }

    /// The decoded body of a JSON request, charged to its reservation.
    async fn decoded_body(&self, request: &mut InFlight) -> Result<Bytes, IngestError> {
        let held = request.raw.len();
        body::decode_to_bytes(
            request.raw.clone(),
            request.encoding,
            self.config.body,
            &mut request.reservation,
            held,
        )
        .await
    }

    /// Fails with [`IngestError::Conflict`] when a create of `run_id` is
    /// stored.
    async fn check_not_created(
        &self,
        scope: &WorkspaceScope,
        run_id: RunId,
    ) -> Result<(), IngestError> {
        let cached = self.identities.get(scope.workspace_id(), run_id);
        if cached.is_some_and(|c| c.has_start) {
            return Err(IngestError::Conflict);
        }
        let stored = self.stores.storage.run_identities(scope, &[run_id]).await?;
        if stored.iter().any(|s| s.has_start) {
            return Err(IngestError::Conflict);
        }
        Ok(())
    }

    /// The `seq` block of a request with `operations` operations.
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
        let span = request.span.clone();
        async move {
            let seq = self.reserve(decoded.operations);
            let mut placed = self.place(&request, seq, decoded.candidates).await?;
            placed.extend(decoded.dropped.into_iter().map(Placed::Dropped));
            let outcome = self.commit(request, seq, placed, decoded.feedback).await?;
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
        let seq = self.reserve(1);
        let placed = self.place(&request, seq, vec![candidate]).await?;
        match placed.first() {
            Some(Placed::Dropped(dropped)) => {
                return Err(match (dropped.reason, dropped.detail) {
                    (RejectReason::UnknownProject, _) => IngestError::UnknownProject,
                    (RejectReason::OutOfWindow, _) => IngestError::OutOfWindow,
                    (RejectReason::UnknownRun, _) => IngestError::RunNotFound,
                    (_, Some(detail)) => IngestError::InvalidOperation(detail),
                    (_, None) => IngestError::Internal("an operation was dropped"),
                });
            }
            Some(Placed::Duplicate(_)) => return Err(IngestError::Conflict),
            _ => {}
        }
        self.commit(request, seq, placed, Vec::new())
            .await
            .map(|_| ())
    }
}
