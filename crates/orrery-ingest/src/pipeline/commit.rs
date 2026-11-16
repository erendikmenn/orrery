//! Steps 4 and 5: offloading large payloads, then archiving and writing a
//! request (`docs/architecture.md` section 5.1).
//!
//! The archive record (the raw body as received) and the trace store
//! write (events, attachments, feedback) go through their group commits
//! concurrently. The request is acknowledged only when both succeeded, so
//! an acknowledged request is durable, visible and replayable; when
//! either fails the request fails with a retryable status, and the
//! client's retry is merged idempotently.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use crate::feedback::writer::FeedbackWriter;
use futures_util::StreamExt as _;
use orrery_blob::{ArchiveEnvelope, ArchiveProtocol, ArchiveRecord};
use orrery_core::failpoint;
use orrery_core::feedback::{FeedbackStamp, NewFeedback};
use orrery_core::ids::{ProjectId, RunId};
use orrery_core::metrics::{IngestOperationLabels, metrics};
use orrery_core::run::{EventKind, Payload, PayloadField, RunEvent, RunFields};
use orrery_core::seq::SeqBlock;
use orrery_core::time::Timestamp;
use orrery_storage::{FeedbackWrite, WriteBatch};

use super::decode::Dropped;
use super::drops::DropSummary;
use super::place::Placed;
use super::replay::ReplayState;
use super::{InFlight, IngestOutcome, Inner};
use crate::error::{IngestError, RejectReason};
use crate::feedback::{self, StartWindow};
use crate::resolve::identities::CachedIdentity;

/// Payload offloads running at once per request.
const OFFLOAD_CONCURRENCY: usize = 8;
/// Feedback entries per create.
const FEEDBACK_CHUNK: usize = 1_000;

/// The payloads of `fields` that must go to the blob store.
fn offload_fields(fields: &RunFields) -> Vec<PayloadField> {
    PayloadField::ALL
        .into_iter()
        .filter(|field| {
            fields
                .payload(*field)
                .is_some_and(|p| !p.is_offloaded() && Payload::must_offload(p.text.len()))
        })
        .collect()
}

/// The archive record of a request: its envelope (with the positions of
/// the feedback entries refused) and its raw body.
fn archive_record(request: &InFlight, seq: SeqBlock, rejected_feedback: Vec<u32>) -> ArchiveRecord {
    ArchiveRecord {
        envelope: ArchiveEnvelope {
            request_id: request.request_id,
            received_at: request.received_at,
            workspace_id: request.scope.workspace_id(),
            protocol: request.protocol,
            path: request.path.clone(),
            content_type: request.content_type.clone(),
            content_encoding: request.content_encoding.clone(),
            project_hint: request.project_hint.clone(),
            seq_base: seq.base,
            seq_count: seq.count,
            mapping_rules: request.mapping_rules,
            rejected_feedback,
            feedback_materialized: false,
            redacted_keys: request.removed_keys.clone(),
            scrubbed_ops: Vec::new(),
            scrubbed: false,
        },
        body: request.raw.clone(),
    }
}

/// Counts the operations of an acknowledged request by result.
fn record_operations(protocol: ArchiveProtocol, outcome: &IngestOutcome) {
    let m = metrics();
    for (result, n) in [
        ("accepted", outcome.accepted),
        ("rejected", outcome.rejected),
        ("duplicate", outcome.duplicates),
        ("deferred", outcome.deferred),
    ] {
        if n > 0 {
            m.ingest_operations
                .get_or_create(&IngestOperationLabels {
                    protocol: protocol.as_str(),
                    result,
                })
                .inc_by(u64::try_from(n).unwrap_or(u64::MAX));
        }
    }
    if outcome.feedback > 0 {
        m.ingest_feedback
            .inc_by(u64::try_from(outcome.feedback).unwrap_or(u64::MAX));
    }
}

/// Stamps feedback entries with the request's receive time and the last
/// values of its `seq` block (after its operations'), so a replay of the
/// request writes the same rows.
fn stamp_feedback(
    mut feedback: Vec<NewFeedback>,
    request: &InFlight,
    seq: SeqBlock,
) -> Vec<NewFeedback> {
    let first = seq
        .base
        .saturating_add(u64::from(seq.count))
        .saturating_sub(u64::try_from(feedback.len()).unwrap_or(u64::MAX));
    for (index, entry) in feedback.iter_mut().enumerate() {
        entry.written = Some(FeedbackStamp {
            at: request.received_at,
            version: first.saturating_add(u64::try_from(index).unwrap_or(u64::MAX)),
        });
    }
    feedback
}

/// The identity cache entry of a written event.
pub(super) fn cache_entry(event: &RunEvent) -> (RunId, CachedIdentity) {
    (
        event.identity.run_id,
        CachedIdentity {
            project_id: event.identity.project_id,
            trace_id: event.identity.trace_id,
            start_time: event.identity.start_time,
            has_start: event.kind == EventKind::Start,
        },
    )
}

impl Inner {
    /// Files a request's feedback entries and refuses the ones that cannot
    /// be stored (`docs/contracts/data-model.md` section 10): an entry on
    /// a run the request itself (or this process) stored is filed under
    /// the run's identity; filing hints that point nowhere are dropped
    /// ([`feedback::check_hints`]); an entry about a project or thread
    /// that does not exist, or that does not fit its key's feedback config
    /// ([`feedback::check_configs`]), is refused, counted and logged.
    /// A replayed request refuses the entries refused when it was received.
    /// Returns the positions of the refused entries.
    async fn check_feedback(
        &self,
        request: &InFlight,
        events: &[RunEvent],
        feedback: &mut Vec<NewFeedback>,
        drops: &mut DropSummary,
    ) -> Result<Vec<u32>, IngestError> {
        if feedback.is_empty() {
            return Ok(Vec::new());
        }
        let scope = request.scope;
        let stored: HashMap<RunId, (ProjectId, Timestamp)> = events
            .iter()
            .map(|e| {
                (
                    e.identity.run_id,
                    (e.identity.project_id, e.identity.start_time),
                )
            })
            .collect();
        for entry in feedback.iter_mut() {
            let Some(run) = entry.run_id else { continue };
            let known = stored.get(&run).copied().or_else(|| {
                self.identities
                    .get(scope.workspace_id(), run)
                    .map(|cached| (cached.project_id, cached.start_time))
            });
            if let Some((project, start)) = known {
                entry.project_id = Some(project);
                entry.run_start_time = Some(start);
            }
        }
        let window = StartWindow {
            max_age: self.config.max_start_age,
            max_ahead: self.config.max_start_ahead,
        };
        let projects = &self.projects;
        let unknown = feedback::check_hints(
            feedback,
            request.received_at,
            window,
            |project| async move {
                projects
                    .exists(&scope, project)
                    .await
                    .map_err(IngestError::from)
            },
        )
        .await?;
        let mut refused: BTreeSet<usize> = unknown.into_iter().collect();
        let fenced = self
            .fenced_feedback(request, events, feedback, &refused)
            .await?;
        if request.replay {
            refused.extend(
                request
                    .rejected_feedback
                    .iter()
                    .filter_map(|&p| usize::try_from(p).ok()),
            );
        } else {
            // Entries already refused neither set nor meet a config.
            let (positions, entries): (Vec<usize>, Vec<&NewFeedback>) = feedback
                .iter()
                .enumerate()
                .filter(|(index, _)| !refused.contains(index))
                .unzip();
            let verdicts = feedback::check_configs(&self.stores.meta, &scope, &entries).await?;
            for (index, verdict) in positions.into_iter().zip(verdicts) {
                if let Some(err) = verdict {
                    tracing::debug!(
                        field = %err.field,
                        problem = %err.message,
                        "refused a feedback entry that does not fit its key's feedback config"
                    );
                    refused.insert(index);
                }
            }
        }
        refused.extend(&fenced);
        if refused.is_empty() {
            return Ok(Vec::new());
        }
        let mut index = 0_usize;
        feedback.retain(|entry| {
            let keep = !refused.contains(&index);
            if !keep {
                let reason = if fenced.contains(&index) {
                    RejectReason::TraceDeleted
                } else {
                    RejectReason::InvalidFeedback
                };
                drops.add(&Dropped::new(reason, entry.run_id));
            }
            index += 1;
            keep
        });
        Ok(refused
            .into_iter()
            .filter_map(|p| u32::try_from(p).ok())
            .collect())
    }

    /// The positions of the feedback entries about a deleted trace: those
    /// naming a trace, or a run whose trace this request or the trace
    /// store knows.
    async fn fenced_feedback(
        &self,
        request: &InFlight,
        events: &[RunEvent],
        feedback: &[NewFeedback],
        refused: &BTreeSet<usize>,
    ) -> Result<BTreeSet<usize>, IngestError> {
        let scope = request.scope;
        let mut run_traces: HashMap<RunId, orrery_core::ids::TraceId> = events
            .iter()
            .map(|e| (e.identity.run_id, e.identity.trace_id))
            .collect();
        let mut unknown = Vec::new();
        for (index, entry) in feedback.iter().enumerate() {
            let (Some(run), None, false) = (entry.run_id, entry.trace_id, refused.contains(&index))
            else {
                continue;
            };
            if let Some(cached) = self.identities.get(scope.workspace_id(), run) {
                run_traces.insert(run, cached.trace_id);
            } else if !run_traces.contains_key(&run) {
                unknown.push(run);
            }
        }
        for (run, stored) in self
            .stored_identities(&scope, unknown, request.replay())
            .await?
        {
            run_traces.insert(run, stored.identity.trace_id);
        }
        let of = |entry: &NewFeedback| {
            entry
                .trace_id
                .or_else(|| entry.run_id.and_then(|run| run_traces.get(&run).copied()))
        };
        // A run the store no longer knows may be a root (its id is its
        // trace's) or a run of a deleted trace.
        let root_of = |entry: &NewFeedback| {
            entry
                .run_id
                .filter(|_| of(entry).is_none())
                .map(|run| orrery_core::ids::TraceId::from_uuid(run.as_uuid()))
        };
        let traces: Vec<_> = feedback
            .iter()
            .filter_map(|entry| of(entry).or_else(|| root_of(entry)))
            .collect();
        let deleted = self.fence_for(request, &traces).await?;
        let unresolved: Vec<RunId> = feedback
            .iter()
            .filter(|entry| of(entry).is_none())
            .filter_map(|entry| entry.run_id)
            .collect();
        let deleted_runs = self.fenced_runs(request, &unresolved).await?;
        Ok(feedback
            .iter()
            .enumerate()
            .filter(|(_, entry)| {
                of(entry)
                    .or_else(|| root_of(entry))
                    .is_some_and(|t| deleted.contains(&t))
                    || entry.run_id.is_some_and(|run| deleted_runs.contains(&run))
            })
            .map(|(index, _)| index)
            .collect())
    }

    /// Computes the costs of the events whose producer reported none
    /// (`docs/contracts/data-model.md` section 9), from the cached prices
    /// as of each event's receive time.
    fn price(&self, events: &mut [&mut RunEvent], mapping_rules: u32) {
        let book = self.prices.book();
        if book.is_empty() {
            return;
        }
        let mut priced = 0_u64;
        for event in events.iter_mut() {
            if book.price_fields_with_count_policy(
                &mut event.fields,
                event.identity.workspace_id,
                event.identity.start_time,
                event.received_at,
                crate::json::counts_for_mapping(mapping_rules),
            ) {
                priced += 1;
            }
        }
        if priced > 0 {
            metrics().ingest_priced_events.inc_by(priced);
        }
    }

    /// Writes payloads over the offload threshold to the blob store.
    async fn offload(
        &self,
        events: &mut [&mut RunEvent],
        replay: Option<uuid::Uuid>,
    ) -> Result<(), IngestError> {
        let mut jobs = Vec::new();
        for (position, event) in events.iter_mut().enumerate() {
            for field in offload_fields(&event.fields) {
                if let Some(payload) = event.fields.payload_mut(field).as_mut() {
                    let text = std::mem::take(&mut payload.text);
                    jobs.push((position, event.identity, event.event_id, field, text));
                }
            }
        }
        if jobs.is_empty() {
            return Ok(());
        }
        let blob = &self.stores.blob;
        let mut stored = futures_util::stream::iter(jobs.into_iter().map(
            |(position, identity, event_id, field, text)| async move {
                let stored = match replay {
                    Some(replay) => {
                        blob.store_replayed_run_payload(replay, &identity, event_id, field, text)
                            .await
                    }
                    None => {
                        blob.store_run_payload(&identity, event_id, field, text)
                            .await
                    }
                };
                stored.map(|payload| (position, field, payload))
            },
        ))
        .buffer_unordered(OFFLOAD_CONCURRENCY);
        while let Some(result) = stored.next().await {
            let (position, field, payload) = result?;
            if let Some(event) = events.get_mut(position) {
                *event.fields.payload_mut(field) = Some(payload);
            }
        }
        Ok(())
    }

    /// Archives the request (unless it is replayed from the archive) and
    /// writes what it stores, concurrently. An urgent batch (a single
    /// operation) closes both group commits at once.
    async fn write(
        &self,
        record: Option<ArchiveRecord>,
        batch: WriteBatch,
        feedback: Vec<NewFeedback>,
    ) -> Result<(), IngestError> {
        let scope = batch.scope;
        let materialize = record.is_some();
        let urgent = batch.urgent;
        let storage = &self.stores.storage;
        let archived = async {
            let Some(record) = record else {
                return Ok(());
            };
            failpoint::hold(failpoint::INSERT_DONE_ARCHIVE_PENDING).await;
            let archive = &self.stores.archive;
            let appended = if urgent {
                archive.append_urgent(record).await
            } else {
                archive.append(record).await
            };
            failpoint::crash(failpoint::ARCHIVE_DONE_INSERT_PENDING);
            appended.map(|_| ()).map_err(IngestError::from)
        };
        let written = async {
            if batch.is_empty() {
                Ok(())
            } else {
                failpoint::hold(failpoint::ARCHIVE_DONE_INSERT_PENDING).await;
                let stored = storage.write(batch).await.map_err(IngestError::from);
                failpoint::crash(failpoint::INSERT_DONE_ARCHIVE_PENDING);
                stored
            }
        };
        let feedback_written = async {
            for chunk in feedback.chunks(FEEDBACK_CHUNK) {
                let ids: Vec<_> = chunk.iter().map(|entry| entry.id).collect();
                let _held = self.stores.meta.lock_feedback(&scope, &ids).await?;
                let rows = storage.prepare_feedback(&scope, chunk.to_vec()).await?;
                let writes: Vec<_> = rows
                    .into_iter()
                    .map(|feedback| FeedbackWrite {
                        feedback,
                        deleted: false,
                    })
                    .collect();
                let archived = async {
                    if materialize {
                        FeedbackWriter::archive_companions(&self.stores.archive, &scope, &writes)
                            .await
                            .map_err(|err| match err {
                                crate::feedback::writer::FeedbackError::Ingest(err) => err,
                                _ => IngestError::Internal(
                                    "feedback materialization encoding failed",
                                ),
                            })?;
                    }
                    Ok::<(), IngestError>(())
                };
                let written = async {
                    let mut batch = WriteBatch::new(scope);
                    batch.feedback = writes.clone();
                    // The next chunk waits for this one: nothing to group.
                    batch.urgent = true;
                    storage.write(batch).await.map_err(IngestError::from)
                };
                let (archived, written) = tokio::join!(archived, written);
                archived?;
                written?;
            }
            Ok::<(), IngestError>(())
        };
        let (archived, written, feedback_written) =
            tokio::join!(archived, written, feedback_written);
        archived.and(written).and(feedback_written)
    }

    /// Archives a create that is answered 409 and returns the error to
    /// answer: the conflict once the request is archived, else the
    /// archive's failure (retryable). The stored create may be an earlier
    /// attempt of this very request whose archive write failed after the
    /// trace store took it; archiving the retry keeps the archive complete
    /// (replay drops a second create of a run, as ingest does).
    pub(super) async fn archive_conflict(&self, request: &InFlight, seq: SeqBlock) -> IngestError {
        if !request.replay
            && let Err(err) = self
                .stores
                .archive
                .append_urgent(archive_record(request, seq, Vec::new()))
                .await
        {
            return IngestError::from(err);
        }
        self.counters.duplicates(1);
        record_operations(
            request.protocol,
            &IngestOutcome {
                duplicates: 1,
                ..IngestOutcome::default()
            },
        );
        IngestError::Conflict
    }

    /// Archives and writes `request`. A replayed record without feedback
    /// joins the group commit and is not waited for ([`ReplayState`]'s
    /// pipeline); any other replayed record waits for those first.
    async fn store(
        &self,
        request: InFlight,
        replay: Option<&ReplayState>,
        record: Option<ArchiveRecord>,
        mut batch: WriteBatch,
        feedback: Vec<NewFeedback>,
        cached: Vec<(RunId, CachedIdentity)>,
    ) -> Result<(), IngestError> {
        if let Some(state) =
            replay.filter(|state| state.pipelined() && feedback.is_empty() && record.is_none())
        {
            batch.urgent = false;
            let events = batch.events.len();
            let workspace = request.scope.workspace_id();
            let bytes = request.raw.len();
            let reservation = request.reservation;
            let storage = Arc::clone(&self.stores.storage);
            let write = tokio::spawn(async move {
                let result = if batch.is_empty() {
                    Ok(())
                } else {
                    storage.write(batch).await.map_err(IngestError::from)
                };
                // The writer can wait for its own budget before admission.
                // Keep the decoded batch charged throughout that wait.
                drop(reservation);
                result
            });
            state.submit(write, workspace, cached, events, bytes);
            return Ok(());
        }
        if let Some(state) = replay {
            state.flush(&self.identities).await;
        }
        // Dropping the wait leaves the group commits running, as a client
        // that disconnects does; the answer says nothing was acknowledged.
        // No client waits for a replay.
        let deadline = (!request.replay).then_some(self.config.commit_deadline);
        let write = Box::pin(self.write(record, batch, feedback));
        match deadline {
            Some(deadline) => tokio::time::timeout(deadline, write)
                .await
                .map_err(|_| IngestError::Unavailable("a store"))?,
            None => write.await,
        }?;
        for (run, identity) in cached {
            self.identities
                .insert(request.scope.workspace_id(), run, identity);
        }
        Ok(())
    }

    /// Offloads, archives and writes a request, then records what it
    /// stored and queues its deferred updates.
    pub(super) async fn commit(
        &self,
        request: InFlight,
        seq: SeqBlock,
        placed: Vec<Placed>,
        feedback: Vec<NewFeedback>,
        mut drops: DropSummary,
    ) -> Result<IngestOutcome, IngestError> {
        let protocol = request.protocol;
        let replay_state = request.replay_state.clone();
        let mut outcome = IngestOutcome::default();
        // Stamped by position first, so refusing entries changes no
        // other entry's version.
        let mut feedback = stamp_feedback(feedback, &request, seq);
        if request.replay && request.feedback_materialized {
            feedback.clear();
        } else if request.replay && request.mapping_rules < 4 {
            for entry in &mut feedback {
                entry.legacy_filing = true;
            }
        }
        let mut batch = WriteBatch::new(request.scope);
        batch.urgent = request.urgent;
        let mut deferred = Vec::new();
        for placed in placed {
            match placed {
                Placed::Event(event, attachments) => {
                    batch.events.push(event);
                    batch.attachments.extend(attachments);
                }
                Placed::Deferred(event) => deferred.push(event),
                Placed::Duplicate(run_id) => {
                    tracing::debug!(%run_id, "dropped a duplicate create");
                    outcome.duplicates += 1;
                }
                Placed::Dropped(dropped) => drops.add(&dropped),
            }
        }
        let rejected_feedback = self
            .check_feedback(&request, &batch.events, &mut feedback, &mut drops)
            .await?;
        // The stores are written at once, and a retry cannot complete an
        // archive that refuses a record for its size: nothing else may take
        // what it never will.
        let mut record =
            (!request.replay).then(|| archive_record(&request, seq, rejected_feedback));
        if let Some(record) = &mut record {
            record.envelope.feedback_materialized = !feedback.is_empty();
            self.stores.archive.check(record)?;
        }
        outcome.rejected = drops.total();
        drops.log();
        let mut events: Vec<&mut RunEvent> = batch
            .events
            .iter_mut()
            .chain(deferred.iter_mut().map(|d| &mut d.event))
            .collect();
        self.price(&mut events, request.mapping_rules);
        let replay_id = replay_state.as_ref().and_then(|state| state.replay_id());
        self.offload(&mut events, replay_id).await?;
        let cached: Vec<(RunId, CachedIdentity)> = batch.events.iter().map(cache_entry).collect();
        outcome.accepted = batch.events.len();
        outcome.deferred = deferred.len();
        outcome.feedback = feedback.len();

        if let Some(state) = &replay_state {
            state.wrote(cached.iter().map(|(run_id, _)| *run_id));
        }
        Box::pin(self.store(
            request,
            replay_state.as_deref(),
            record,
            batch,
            feedback,
            cached,
        ))
        .await?;
        failpoint::crash(failpoint::BOTH_DONE_BEFORE_RESPONSE);

        record_operations(protocol, &outcome);
        self.counters.request();
        drops.count_into(&self.counters);
        self.counters.accepted(outcome.accepted);
        self.counters.duplicates(outcome.duplicates);
        self.counters.feedback(outcome.feedback);
        if let Some(state) = replay_state {
            // Live deferrals expire by the wall clock, which says nothing
            // about archived records: replay resolves these by receive time.
            state.defer(deferred);
        } else if !deferred.is_empty() {
            self.counters.deferred(deferred.len());
            let overflow = self.deferred.push(deferred);
            if !overflow.is_empty() {
                tracing::warn!(
                    count = overflow.len(),
                    "the deferred-update queue is full; writing updates without project to default"
                );
                self.write_to_default(overflow).await;
            }
        }
        Ok(outcome)
    }
}
