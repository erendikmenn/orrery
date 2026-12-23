//! Replaying the raw event archive (`docs/architecture.md` section 6.6,
//! `docs/contracts/data-model.md` section 8.4).
//!
//! An archived request goes through the same decoding, placement, pricing,
//! offload and writes as when it was received, with the request id,
//! receive time and `seq` block its envelope recorded, so its events get
//! the same event ids, `seq` and receive times (and costs: prices are
//! taken as of the receive time). It is not archived again. Records are
//! placed one at a time in archive order (by receive hour, node and
//! segment), so a create is known before the updates that follow it.
//!
//! A workspace's replay does not wait for each record's writes
//! ([`ReplayState`]'s pipeline, `docs/adr/0042-parallel-batched-archive-replay.md`):
//! a record's events go to the trace store's group commit and the replay
//! moves on, with pending identities kept apart from the durable cache. It waits
//! for every write in flight before using an affected identity or reading the trace store, before
//! a record with feedback, when the window of writes in flight is full and
//! at the end, so every read sees the records before it, as a replay one
//! record at a time did. Into a database that held none of the workspace's
//! events, the replay knows every run it stored, and a run it never wrote is
//! not looked up at all.
//!
//! A workspace's replay remembers the runs whose create it refused and drops
//! their updates, whatever project those name ([`ReplayState`]). An update of
//! a run it does not know yet waits, named or not: records of one hour are
//! ordered by node, so the run's create can still come and refuse it. These
//! deferred updates stay out of the live queue, which expires by the wall
//! clock: they are released by receive time.

use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::task::JoinHandle;

use orrery_blob::{ArchiveEnvelope, ArchiveProtocol, ArchiveRecord, BlobError};
use orrery_core::ids::{RunId, TraceId, WorkspaceId, WorkspaceScope};
use orrery_core::redaction::KeySet;
use orrery_core::seq::SeqBlock;
use orrery_core::time::Timestamp;

use tracing::Instrument as _;
use uuid::Uuid;

use super::langsmith::boundary_of;
use super::{InFlight, Ingest, MAPPING_RULES};
use crate::body::ContentEncoding;
use crate::deferred::{DEFER_WINDOW, DeferredEvent};
use crate::error::IngestError;
use crate::feedback::StartWindow;
use crate::feedback::writer::{FeedbackError, FeedbackReplay, FeedbackWriter, ReplayFence};
use crate::otlp::{self, OtlpFormat};
use crate::resolve::identities::{CachedIdentity, IdentityCache};

/// How a replay treats what it writes (`docs/contracts/data-model.md`
/// section 8.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayMode {
    /// Into the tables that already hold the original events: each record
    /// removes exactly its recorded `redacted_keys` and writes the same
    /// bytes, so the merged rows do not change.
    InPlace,
    /// Into fresh tables that replace the live ones: each record also
    /// removes the workspace's current effective set, and offloaded
    /// payloads go under `replays/{replay_id}/`, never over a key the live
    /// tables point to.
    Fresh,
}

/// What replaying one record did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Replayed {
    /// Its events (and feedback) were written.
    Written,
    /// A create of a run that was already created (answered 409 when it
    /// was received): nothing was written, as then.
    Duplicate,
    /// Not replayed, for this reason.
    Skipped(&'static str),
}

/// What replaying a workspace's archive did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReplayReport {
    /// Segments read.
    pub segments: usize,
    /// Records read.
    pub records: usize,
    /// Records whose events were written.
    pub written: usize,
    /// Creates of runs already created.
    pub duplicates: usize,
    /// Records not replayed, by reason.
    pub skipped: BTreeMap<&'static str, usize>,
    /// Records that failed, by error kind, and segments that failed their
    /// integrity check ([`CORRUPT_SEGMENT`]).
    pub failed: BTreeMap<&'static str, usize>,
}

/// Why an operation whose project is gone is skipped.
const PROJECT_DELETED_REASON: &str = "project deleted since";
/// A single operation of a tombstoned trace.
const TRACE_DELETED: Replayed = Replayed::Skipped("trace deleted since");
/// A single operation whose project is gone, like a feedback change's.
const PROJECT_DELETED: Replayed = Replayed::Skipped(PROJECT_DELETED_REASON);
/// What a segment that fails its integrity check counts as, among failures.
pub const CORRUPT_SEGMENT: &str = "corrupt_segment";
/// Why updates that could not be written are counted as failed.
const UNWRITTEN_REASON: &str = "deferred_update";
/// The microseconds of an archive segment's receive hour.
const HOUR_MICROS: i64 = 3_600_000_000;
/// The most records whose writes a replay keeps in flight.
const PIPELINE_RECORDS: usize = 8_192;
/// The most events whose writes a replay keeps in flight: well below the
/// identity cache's capacity, so every run written in the window is still
/// cached when a later record of the window looks for it.
const PIPELINE_EVENTS: usize = 32_768;
/// The most archived bytes whose writes a replay keeps in flight.
const PIPELINE_BYTES: usize = 64 * 1024 * 1024;
/// How long a replay keeps trying to admit one record while the ingest
/// budget is full: past the storage writer's deadline, by when whatever
/// other replays had in flight has settled and given its budget back.
const OVERLOAD_PATIENCE: Duration = Duration::from_secs(120);
/// The first and the longest pause between two of those tries.
const OVERLOAD_PAUSES: (Duration, Duration) =
    (Duration::from_millis(10), Duration::from_millis(250));

/// The receive hour of `at`, as archive segments split them.
fn receive_hour(at: Timestamp) -> i64 {
    at.as_micros().div_euclid(HOUR_MICROS)
}

/// What a workspace's replay keeps between its records. The set of refused
/// runs lives in memory, about 50 bytes a run.
#[derive(Debug, Default)]
pub(super) struct ReplayState {
    inner: Mutex<ReplayMemory>,
    /// For a [`ReplayMode::Fresh`] replay, the workspace's current effective
    /// set and this replay's id.
    fresh: Option<(KeySet, Uuid)>,
    /// Whether a record's writes are left in flight ([`Pipeline`]); a
    /// record replayed on its own waits for them.
    pipelined: bool,
    /// The writes in flight.
    pipeline: Mutex<Pipeline>,
    /// For a replay into a database that held none of the workspace's
    /// events, every run this replay wrote an event of: any other run is
    /// not stored, so it is never looked up. About 50 bytes a run.
    written: Option<Mutex<HashSet<RunId>>>,
}

/// The writes of a replay's records handed to the trace store and not
/// waited for yet.
#[derive(Debug, Default)]
struct Pipeline {
    writes: Vec<PendingWrite>,
    /// Runs whose identity depends on a write not settled yet.
    pending: HashSet<RunId>,
    events: usize,
    bytes: usize,
    /// Writes that failed, by error kind.
    failed: BTreeMap<&'static str, usize>,
}

/// Cache entries become durable only when their write succeeds. Keeping
/// them beside the join handle also publishes them in archive order.
#[derive(Debug)]
struct PendingWrite {
    write: JoinHandle<Result<(), IngestError>>,
    workspace: WorkspaceId,
    identities: Vec<(RunId, CachedIdentity)>,
}

#[derive(Debug, Default)]
struct ReplayMemory {
    /// Traces deleted, from the workspace's tombstones.
    fenced: HashSet<TraceId>,
    /// Their runs, as far as they were stored when deleted.
    fenced_runs: HashSet<RunId>,
    /// The runs whose create was refused.
    refused: HashSet<RunId>,
    /// Updates whose run is not known yet.
    deferred: Vec<DeferredEvent>,
    /// Updates of a batch dropped because their project is gone.
    dropped: usize,
}

impl ReplayState {
    /// The keys to remove from a record whose envelope lists `recorded`.
    fn keys_for(&self, recorded: Vec<String>) -> KeySet {
        let mut keys: std::collections::HashSet<String> = recorded.into_iter().collect();
        if let Some((current, _)) = &self.fresh {
            keys.extend(current.iter().cloned());
        }
        Arc::new(keys)
    }

    /// The id a fresh replay offloads its payloads under.
    pub(super) fn replay_id(&self) -> Option<Uuid> {
        self.fresh.as_ref().map(|(_, id)| *id)
    }

    /// Whether trace `trace` was deleted, by the tombstones.
    pub(super) fn is_fenced(&self, trace: TraceId) -> bool {
        self.inner
            .lock()
            .is_ok_and(|memory| memory.fenced.contains(&trace))
    }

    /// Whether run `run` belongs to a deleted trace, by the tombstones.
    pub(super) fn is_run_fenced(&self, run: RunId) -> bool {
        self.inner
            .lock()
            .is_ok_and(|memory| memory.fenced_runs.contains(&run))
    }

    /// Sets the deleted traces and runs.
    fn fence(&self, traces: HashSet<TraceId>, runs: HashSet<RunId>) {
        if let Ok(mut memory) = self.inner.lock() {
            memory.fenced = traces;
            memory.fenced_runs = runs;
        }
    }

    /// What the tombstones deleted.
    fn replay_fence(&self) -> ReplayFence {
        self.inner
            .lock()
            .map(|memory| ReplayFence {
                traces: memory.fenced.clone(),
                runs: memory.fenced_runs.clone(),
            })
            .unwrap_or_default()
    }

    /// Records that the create of `run` was refused.
    pub(super) fn refuse(&self, run: RunId) {
        if let Ok(mut memory) = self.inner.lock() {
            memory.refused.insert(run);
        }
    }

    /// Whether the create of `run` was refused.
    pub(super) fn is_refused(&self, run: RunId) -> bool {
        self.inner
            .lock()
            .is_ok_and(|memory| memory.refused.contains(&run))
    }

    /// Counts `updates` dropped with their refused run.
    pub(super) fn count_dropped(&self, updates: usize) {
        if let Ok(mut memory) = self.inner.lock() {
            memory.dropped += updates;
        }
    }

    /// Keeps `events` until their run can be known.
    pub(super) fn defer(&self, events: Vec<DeferredEvent>) {
        if let Ok(mut memory) = self.inner.lock() {
            memory.deferred.extend(events);
        }
    }

    /// Takes the deferred updates that are due: with `hour`, those whose
    /// [`DEFER_WINDOW`] ended before that receive hour, which is how far
    /// the archive's order is reliable across nodes; without, all of them.
    fn due(&self, hour: Option<i64>) -> Vec<DeferredEvent> {
        let Ok(mut memory) = self.inner.lock() else {
            return Vec::new();
        };
        let Some(hour) = hour else {
            return std::mem::take(&mut memory.deferred);
        };
        let window = i64::try_from(DEFER_WINDOW.as_micros()).unwrap_or(i64::MAX);
        let (due, kept) = std::mem::take(&mut memory.deferred).into_iter().partition(
            |deferred: &DeferredEvent| {
                receive_hour(deferred.event.received_at.saturating_add_micros(window)) < hour
            },
        );
        memory.deferred = kept;
        due
    }

    /// Takes the count of dropped updates.
    fn take_dropped(&self) -> usize {
        self.inner
            .lock()
            .map_or(0, |mut memory| std::mem::take(&mut memory.dropped))
    }

    /// Whether a record's writes may be left in flight.
    pub(super) fn pipelined(&self) -> bool {
        self.pipelined
    }

    /// Leaves `write` in flight: `events` events of a record of `bytes`
    /// archived bytes.
    pub(super) fn submit(
        &self,
        write: JoinHandle<Result<(), IngestError>>,
        workspace: WorkspaceId,
        identities: Vec<(RunId, CachedIdentity)>,
        events: usize,
        bytes: usize,
    ) {
        if let Ok(mut pipeline) = self.pipeline.lock() {
            pipeline
                .pending
                .extend(identities.iter().map(|(id, _)| *id));
            pipeline.writes.push(PendingWrite {
                write,
                workspace,
                identities,
            });
            pipeline.events += events;
            pipeline.bytes += bytes;
        }
    }

    /// Whether using any of these cached identities depends on pending writes.
    pub(super) fn has_pending(&self, runs: impl IntoIterator<Item = RunId>) -> bool {
        self.pipeline
            .lock()
            .is_ok_and(|pipeline| runs.into_iter().any(|run| pipeline.pending.contains(&run)))
    }

    /// Whether the window of writes in flight is full.
    fn window_full(&self) -> bool {
        self.pipeline.lock().is_ok_and(|pipeline| {
            pipeline.writes.len() >= PIPELINE_RECORDS
                || pipeline.events >= PIPELINE_EVENTS
                || pipeline.bytes >= PIPELINE_BYTES
        })
    }

    /// Waits for every write in flight; the failed ones are counted.
    pub(super) async fn flush(&self, identities: &IdentityCache) {
        let writes = match self.pipeline.lock() {
            Ok(mut pipeline) => {
                pipeline.events = 0;
                pipeline.bytes = 0;
                pipeline.pending.clear();
                std::mem::take(&mut pipeline.writes)
            }
            Err(_) => return,
        };
        let mut failed: BTreeMap<&'static str, usize> = BTreeMap::new();
        for pending in writes {
            let kind = match pending.write.await {
                Ok(Ok(())) => {
                    for (run, identity) in pending.identities {
                        identities.insert(pending.workspace, run, identity);
                    }
                    continue;
                }
                Ok(Err(err)) => {
                    tracing::warn!(error = %err, "a replayed request could not be written");
                    err.kind()
                }
                Err(_) => "internal",
            };
            *failed.entry(kind).or_default() += 1;
        }
        if failed.is_empty() {
            return;
        }
        if let Ok(mut pipeline) = self.pipeline.lock() {
            for (kind, count) in failed {
                *pipeline.failed.entry(kind).or_default() += count;
            }
        }
    }

    /// Takes the counts of failed writes, by error kind.
    fn take_failed(&self) -> BTreeMap<&'static str, usize> {
        self.pipeline
            .lock()
            .map(|mut pipeline| std::mem::take(&mut pipeline.failed))
            .unwrap_or_default()
    }

    /// Records that this replay wrote events of `runs`.
    pub(super) fn wrote(&self, runs: impl IntoIterator<Item = RunId>) {
        if let Some(written) = &self.written
            && let Ok(mut written) = written.lock()
        {
            written.extend(runs);
        }
    }

    /// Prepares a read of the stored identities of `runs`: drops the runs
    /// known not to be stored, and when any is left, waits for the writes
    /// in flight so the read sees them.
    pub(super) async fn before_lookup(&self, runs: &mut Vec<RunId>, identities: &IdentityCache) {
        if let Some(written) = &self.written
            && let Ok(written) = written.lock()
        {
            runs.retain(|run| written.contains(run));
        }
        if !runs.is_empty() {
            self.flush(identities).await;
        }
    }
}

/// The run id of a `PATCH /runs/{run_id}` path.
fn patched_run(path: &str) -> Option<RunId> {
    path.rsplit('/').next()?.parse().ok()
}

impl Ingest {
    /// Replays one archived request into the trace store, on its own: no
    /// later record can resolve an update it leaves waiting, so that update
    /// is released at once.
    pub async fn replay_record(&self, record: ArchiveRecord) -> Result<Replayed, IngestError> {
        let state = Arc::new(ReplayState::default());
        let replayed = self.replay_one(record, &state).await;
        self.inner.release_replayed(state.due(None), &state).await;
        replayed
    }

    /// [`Ingest::replay_one`], waiting out a full ingest budget.
    ///
    /// A live request refused for lack of budget is sent again by its
    /// client. Nobody sends an archived record again, so refusing it would
    /// leave it out of the rebuilt store. The budget refuses a record while
    /// it is decoded, before anything of it is placed or stored, and what
    /// fills the budget is mostly writes in flight: this replay's own are
    /// settled first, which hands their share back.
    async fn replay_admitted(
        &self,
        record: ArchiveRecord,
        state: &Arc<ReplayState>,
    ) -> Result<Replayed, IngestError> {
        let deadline = tokio::time::Instant::now() + OVERLOAD_PATIENCE;
        let (mut pause, longest) = OVERLOAD_PAUSES;
        loop {
            match self.replay_one(record.clone(), state).await {
                Err(IngestError::Overloaded) if tokio::time::Instant::now() < deadline => {
                    state.flush(&self.inner.identities).await;
                    tokio::time::sleep(pause).await;
                    pause = (pause * 2).min(longest);
                }
                result => return result,
            }
        }
    }

    /// Replays one archived request of the replay that keeps `state`.
    async fn replay_one(
        &self,
        record: ArchiveRecord,
        state: &Arc<ReplayState>,
    ) -> Result<Replayed, IngestError> {
        let envelope = record.envelope;
        let protocol = envelope.protocol;
        let expected_rules = match protocol {
            ArchiveProtocol::OtlpHttpProtobuf
            | ArchiveProtocol::OtlpHttpJson
            | ArchiveProtocol::OtlpGrpc => otlp::MAPPING_RULES,
            _ => MAPPING_RULES,
        };
        if !(1..=expected_rules).contains(&envelope.mapping_rules) {
            return Ok(Replayed::Skipped("recorded under other mapping rules"));
        }
        let inner = &self.inner;
        let mut reservation = inner.budget.reservation();
        reservation.ensure(record.body.len()).await?;
        let span = tracing::info_span!(
            "replay_request",
            ingest_request_id = %envelope.request_id,
            workspace = %envelope.workspace_id,
            protocol = ?protocol,
        );
        let request = InFlight {
            span,
            scope: WorkspaceScope::new(envelope.workspace_id),
            // An archived request was checked when it was received.
            job_trace: None,
            request_id: envelope.request_id,
            received_at: envelope.received_at,
            protocol,
            encoding: ContentEncoding::from_header(envelope.content_encoding.as_deref())?,
            path: envelope.path,
            content_type: envelope.content_type,
            content_encoding: envelope.content_encoding,
            raw: record.body,
            reservation,
            // Replay waits for each record's writes: no group to wait for.
            urgent: true,
            mapping_rules: envelope.mapping_rules,
            project_hint: envelope.project_hint,
            pinned_seq: Some(SeqBlock {
                base: envelope.seq_base,
                count: envelope.seq_count,
            }),
            replay: true,
            replay_state: Some(Arc::clone(state)),
            rejected_feedback: envelope.rejected_feedback,
            feedback_materialized: envelope.feedback_materialized,
            redaction: Some(state.keys_for(envelope.redacted_keys)),
            removed_keys: Vec::new(),
            scrubbed_ops: envelope.scrubbed_ops,
        };
        match protocol {
            ArchiveProtocol::LangsmithMultipart => {
                let boundary = boundary_of(request.content_type.as_deref())?;
                inner.process_multipart(request, &boundary).await?;
            }
            ArchiveProtocol::LangsmithBatch => {
                inner.process_batch(request).await?;
            }
            ArchiveProtocol::LangsmithRun => match inner.process_create(request).await {
                Err(IngestError::Conflict) => return Ok(Replayed::Duplicate),
                Err(IngestError::UnknownProject) => return Ok(PROJECT_DELETED),
                Err(IngestError::TraceDeleted) => return Ok(TRACE_DELETED),
                result => result?,
            },
            ArchiveProtocol::LangsmithPatch => {
                let run_id = patched_run(&request.path)
                    .ok_or(IngestError::Invalid("the archived path names no run"))?;
                match inner.process_update(request, run_id).await {
                    Err(IngestError::UnknownProject) => return Ok(PROJECT_DELETED),
                    Err(IngestError::TraceDeleted) => return Ok(TRACE_DELETED),
                    result => result?,
                }
            }
            ArchiveProtocol::OtlpHttpProtobuf | ArchiveProtocol::OtlpGrpc => {
                inner.ingest_otlp(request, OtlpFormat::Protobuf).await?;
            }
            ArchiveProtocol::OtlpHttpJson => {
                inner.ingest_otlp(request, OtlpFormat::Json).await?;
            }
            ArchiveProtocol::LangsmithFeedback
            | ArchiveProtocol::LangsmithFeedbackUpdate
            | ArchiveProtocol::LangsmithFeedbackDelete
            | ArchiveProtocol::OrreryFeedback => return self.replay_feedback(&request).await,
            ArchiveProtocol::OrreryDelete => {
                return Ok(Replayed::Skipped("protocol not replayed yet"));
            }
        }
        Ok(Replayed::Written)
    }

    /// Replays an archived feedback change ([`FeedbackWriter`]), once the
    /// writes before it are stored.
    async fn replay_feedback(&self, request: &InFlight) -> Result<Replayed, IngestError> {
        if let Some(state) = &request.replay_state {
            state.flush(&self.inner.identities).await;
        }
        let inner = &self.inner;
        let envelope = ArchiveEnvelope {
            request_id: request.request_id,
            received_at: request.received_at,
            workspace_id: request.scope.workspace_id(),
            protocol: request.protocol,
            path: request.path.clone(),
            content_type: request.content_type.clone(),
            content_encoding: request.content_encoding.clone(),
            project_hint: None,
            seq_base: request.pinned_seq.map_or(0, |seq| seq.base),
            seq_count: request.pinned_seq.map_or(0, |seq| seq.count),
            mapping_rules: request.mapping_rules,
            rejected_feedback: Vec::new(),
            feedback_materialized: request.feedback_materialized,
            redacted_keys: Vec::new(),
            scrubbed_ops: Vec::new(),
            scrubbed: false,
        };
        let writer = FeedbackWriter::new(
            Arc::clone(&inner.stores.storage),
            inner.stores.meta.clone(),
            Arc::clone(&inner.stores.archive),
            StartWindow {
                max_age: inner.config.max_start_age,
                max_ahead: inner.config.max_start_ahead,
            },
        )
        .with_replay_fence(request.replay_state.as_ref().map(|s| s.replay_fence()));
        let replayed = writer
            .replay(&envelope, &request.raw)
            .instrument(request.span.clone())
            .await
            .map_err(|err| match err {
                FeedbackError::Ingest(err) => err,
                _ => IngestError::Invalid("an archived feedback change is invalid"),
            })?;
        Ok(match replayed {
            FeedbackReplay::Written => Replayed::Written,
            FeedbackReplay::Skipped(reason) => Replayed::Skipped(reason),
        })
    }

    /// Replays every archive segment of `workspace`, in key order. Updates
    /// waiting for their run's project are released once the archive has
    /// passed the receive hour their window ends in, and the rest at the
    /// end. A failed record or a corrupt segment is counted and the replay
    /// goes on; another error reading a segment fails the replay.
    ///
    /// In [`ReplayMode::Fresh`] the workspace's redaction policy is read
    /// once, and a replay fails when it cannot be.
    pub async fn replay_workspace(
        &self,
        workspace: WorkspaceId,
        mode: ReplayMode,
    ) -> Result<ReplayReport, IngestError> {
        self.replay_workspace_into(workspace, mode, false).await
    }

    /// [`Ingest::replay_workspace`], told whether the trace store held no
    /// event of `workspace` when the replay started (`orrery replay` checks
    /// it). Then the replay knows every run stored, since it wrote them, and
    /// looks up none it did not write. Wrongly true, a create of a run
    /// stored before would not be found a duplicate.
    pub async fn replay_workspace_into(
        &self,
        workspace: WorkspaceId,
        mode: ReplayMode,
        target_empty: bool,
    ) -> Result<ReplayReport, IngestError> {
        let blob = &self.inner.stores.blob;
        let mut report = ReplayReport::default();
        let fresh = match mode {
            ReplayMode::InPlace => None,
            ReplayMode::Fresh => {
                let scope = WorkspaceScope::new(workspace);
                Some((
                    self.inner.redaction.effective(&scope).await?,
                    Uuid::now_v7(),
                ))
            }
        };
        let state = Arc::new(ReplayState {
            fresh,
            pipelined: true,
            written: target_empty.then(Mutex::default),
            ..ReplayState::default()
        });
        // Tombstones first: a record names a deleted trace whatever the
        // order, and the listing is one read.
        let (traces, runs) = blob.tombstoned_ids(workspace).await?;
        state.fence(traces, runs);
        let keys = blob.list_archive_segments(workspace).await?;
        // The next segment is read while this one is replayed.
        let mut next = keys.first().cloned().map(|key| {
            let blob = blob.clone();
            tokio::spawn(async move { blob.read_archive_segment(&key).await })
        });
        for (index, key) in keys.iter().enumerate() {
            let Some(reading) = next.take() else { break };
            next = keys.get(index + 1).cloned().map(|key| {
                let blob = blob.clone();
                tokio::spawn(async move { blob.read_archive_segment(&key).await })
            });
            let Ok(records) = reading.await else {
                if let Some(reading) = next.take() {
                    reading.abort();
                }
                return Err(IngestError::Internal("an archive read task failed"));
            };
            report.segments += 1;
            let records = match records {
                Ok(records) => records,
                Err(BlobError::Corrupt(check)) => {
                    // The key, never the bytes (K1); the other segments
                    // still replay, and the report counts this one.
                    tracing::error!(
                        segment = %key,
                        check,
                        "an archive segment failed its integrity check; replaying the others"
                    );
                    *report.failed.entry(CORRUPT_SEGMENT).or_default() += 1;
                    continue;
                }
                Err(err) => {
                    if let Some(reading) = next.take() {
                        reading.abort();
                    }
                    tracing::error!(error = %err, segment = %key, "an archive segment could not be read");
                    return Err(err.into());
                }
            };
            for record in records {
                report.records += 1;
                let hour = receive_hour(record.envelope.received_at);
                self.release_due(&state, Some(hour), &mut report).await;
                match self.replay_admitted(record, &state).await {
                    Ok(Replayed::Written) => report.written += 1,
                    Ok(Replayed::Duplicate) => report.duplicates += 1,
                    Ok(Replayed::Skipped(reason)) => {
                        *report.skipped.entry(reason).or_default() += 1;
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, segment = %key, "an archived request could not be replayed");
                        *report.failed.entry(err.kind()).or_default() += 1;
                    }
                }
                if state.window_full() {
                    state.flush(&self.inner.identities).await;
                }
            }
            orrery_core::failpoint::crash(orrery_core::failpoint::REPLAY_MID_WORKSPACE);
        }
        state.flush(&self.inner.identities).await;
        self.release_due(&state, None, &mut report).await;
        state.flush(&self.inner.identities).await;
        // A record whose write failed was counted written when it was
        // handed to the trace store.
        for (kind, count) in state.take_failed() {
            report.written = report.written.saturating_sub(count);
            *report.failed.entry(kind).or_default() += count;
        }
        let dropped = state.take_dropped();
        if dropped > 0 {
            *report.skipped.entry(PROJECT_DELETED_REASON).or_default() += dropped;
        }
        tracing::info!(
            %workspace,
            segments = report.segments,
            records = report.records,
            written = report.written,
            "archive replayed"
        );
        Ok(report)
    }

    /// Releases the deferred updates of `state` that are due.
    async fn release_due(&self, state: &ReplayState, hour: Option<i64>, report: &mut ReplayReport) {
        let due = state.due(hour);
        if due.is_empty() {
            return;
        }
        let unwritten = self.inner.release_replayed(due, state).await;
        if unwritten > 0 {
            *report.failed.entry(UNWRITTEN_REASON).or_default() += unwritten;
        }
    }
}

#[cfg(test)]
mod tests {
    use orrery_core::ids::{EventId, ProjectId, RequestId, TraceId};
    use orrery_core::run::{EventKind, EventSource, RunEvent, RunFields, RunIdentity};

    use super::*;

    fn deferred(received_at: Timestamp) -> DeferredEvent {
        let run = RunId::new_v7();
        let workspace = WorkspaceId::new_v7();
        let request_id = RequestId::new_v7();
        DeferredEvent {
            scope: WorkspaceScope::new(workspace),
            event: RunEvent {
                identity: RunIdentity {
                    workspace_id: workspace,
                    project_id: ProjectId::from_uuid(uuid::Uuid::nil()),
                    trace_id: TraceId::from_uuid(run.as_uuid()),
                    run_id: run,
                    start_time: received_at,
                },
                event_id: EventId::derive(request_id, 0),
                seq: 1,
                kind: EventKind::Update,
                event_time: received_at,
                received_at,
                source: EventSource::Langsmith,
                request_id,
                fields: RunFields::default(),
            },
            attachments: Vec::new(),
        }
    }

    #[test]
    fn deferred_updates_are_due_only_after_the_hour_their_window_ends_in() {
        let hour = 493_000 * HOUR_MICROS;
        let state = ReplayState::default();
        // Early in the hour its window ends in that hour; one minute before
        // the next hour its window ends in the next one.
        let early = Timestamp::from_micros(hour);
        let late = Timestamp::from_micros(hour + HOUR_MICROS - 30_000_000);
        state.defer(vec![deferred(early), deferred(late)]);

        let same_hour = receive_hour(early);
        assert!(state.due(Some(same_hour)).is_empty());
        let due = state.due(Some(same_hour + 1));
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].event.received_at, early);
        assert!(state.due(Some(same_hour + 1)).is_empty());
        let due = state.due(Some(same_hour + 2));
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].event.received_at, late);
        state.defer(vec![deferred(late)]);
        assert_eq!(state.due(None).len(), 1);
    }

    #[test]
    fn refused_runs_and_their_dropped_updates_are_remembered() {
        let state = ReplayState::default();
        let run = RunId::new_v7();
        assert!(!state.is_refused(run));
        state.refuse(run);
        assert!(state.is_refused(run));
        state.count_dropped(2);
        state.count_dropped(1);
        assert_eq!(state.take_dropped(), 3);
        assert_eq!(state.take_dropped(), 0);
    }

    #[test]
    fn patch_paths_name_their_run() {
        let run = RunId::new_v7();
        assert_eq!(patched_run(&format!("/langsmith/runs/{run}")), Some(run));
        assert_eq!(patched_run("/langsmith/runs/not-a-run"), None);
        assert_eq!(patched_run(""), None);
    }
}
