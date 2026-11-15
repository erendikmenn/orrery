//! Resolving deferred updates ([`crate::deferred`]) in the background.
//!
//! Every tick takes the queue, completes the updates whose run is now
//! known (from the identity cache, else one stored-identity lookup per
//! workspace), writes them, writes the ones whose window ended to their
//! workspace's `default` project, and queues the rest again. The final
//! pass at shutdown writes everything that is left. A replay keeps its own
//! deferred updates and releases them by receive time
//! ([`Inner::release_replayed`]).

use std::collections::HashMap;
use std::sync::Arc;

use orrery_core::ids::{ProjectId, RunId, WorkspaceId, WorkspaceScope};
use orrery_core::run::RunIdentity;
use orrery_core::time::Timestamp;
use orrery_meta::DEFAULT_PROJECT_NAME;
use orrery_storage::{StoredIdentity, WriteBatch};

use super::Inner;
use super::commit::cache_entry;
use super::place::unknown_project;
use super::replay::ReplayState;
use crate::deferred::{DEFER_WINDOW, DeferredEvent};

/// Runs until [`Inner::stop`] is notified, then makes the final pass.
pub(super) async fn resolve_loop(inner: Arc<Inner>) {
    let mut ticks = tokio::time::interval(inner.config.deferred_interval);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = ticks.tick() => inner.resolve_deferred(false).await,
            () = inner.stop.notified() => break,
        }
    }
    inner.resolve_deferred(true).await;
}

fn set_project(deferred: &mut DeferredEvent, project: ProjectId) {
    deferred.event.identity.project_id = project;
    for attachment in &mut deferred.attachments {
        attachment.identity.project_id = project;
    }
}

fn by_workspace(events: Vec<DeferredEvent>) -> HashMap<WorkspaceScope, Vec<DeferredEvent>> {
    let mut grouped: HashMap<WorkspaceScope, Vec<DeferredEvent>> = HashMap::new();
    for event in events {
        grouped.entry(event.scope).or_default().push(event);
    }
    grouped
}

/// What happened to a workspace's deferred updates in one pass.
#[derive(Default)]
struct Pass {
    keep: Vec<DeferredEvent>,
    expired: Vec<DeferredEvent>,
}

impl Inner {
    /// Resolves the deferred updates again; at the end of their window
    /// (or on the final pass) they go to `default`.
    pub(super) async fn resolve_deferred(&self, final_pass: bool) {
        let queued = self.deferred.take();
        if queued.is_empty() {
            return;
        }
        if !final_pass {
            orrery_core::failpoint::crash(orrery_core::failpoint::DEFERRED_QUEUE_NONEMPTY);
        }
        let queued = self.without_fenced(queued, final_pass).await;
        let now = Timestamp::now();
        let mut pass = Pass::default();
        for (scope, events) in by_workspace(queued) {
            self.resolve_workspace(scope, events, now, final_pass, &mut pass)
                .await;
        }
        if !pass.expired.is_empty() {
            tracing::warn!(
                count = pass.expired.len(),
                "updates whose run never appeared are written to the default project"
            );
            self.write_to_default(pass.expired).await;
        }
        if pass.keep.is_empty() {
            return;
        }
        if final_pass {
            tracing::error!(
                count = pass.keep.len(),
                "deferred updates could not be written at shutdown (they are in the archive)"
            );
        } else {
            let overflow = self.deferred.push(pass.keep);
            if !overflow.is_empty() {
                self.write_to_default(overflow).await;
            }
        }
    }

    /// Drops the updates of deleted traces (ADR 0034), counted, so a late
    /// update can neither create a deleted trace nor reach `default`. When
    /// the fence cannot be read they wait; at the final pass they are left
    /// to the archive.
    async fn without_fenced(
        &self,
        queued: Vec<DeferredEvent>,
        final_pass: bool,
    ) -> Vec<DeferredEvent> {
        let mut kept = Vec::with_capacity(queued.len());
        let mut dropped = 0_usize;
        for (scope, events) in by_workspace(queued) {
            let traces: Vec<_> = events.iter().map(|e| e.event.identity.trace_id).collect();
            match self.fence.fenced(&scope, &traces).await {
                Ok(fenced) => {
                    for event in events {
                        if fenced.contains(&event.event.identity.trace_id) {
                            dropped += 1;
                        } else {
                            kept.push(event);
                        }
                    }
                }
                Err(err) => {
                    tracing::warn!(error = %err, "reading the trace fence for deferred updates failed");
                    if final_pass {
                        tracing::error!(
                            count = events.len(),
                            "deferred updates could not be fenced at shutdown (they are in the archive)"
                        );
                    } else {
                        let overflow = self.deferred.push(events);
                        if !overflow.is_empty() {
                            tracing::error!(
                                count = overflow.len(),
                                "deferred updates waiting for the fence did not fit"
                            );
                        }
                    }
                }
            }
        }
        if dropped > 0 {
            tracing::info!(
                count = dropped,
                "dropped deferred updates of deleted traces"
            );
            orrery_core::metrics::metrics()
                .ingest_rejected_operations
                .get_or_create(&orrery_core::metrics::ReasonLabels {
                    reason: crate::error::RejectReason::TraceDeleted.as_str(),
                })
                .inc_by(u64::try_from(dropped).unwrap_or(u64::MAX));
        }
        kept
    }

    /// The runs of `events` the identity cache does not know, from storage.
    async fn stored_of(
        &self,
        scope: &WorkspaceScope,
        events: &[DeferredEvent],
        replay: Option<&ReplayState>,
    ) -> Result<HashMap<RunId, StoredIdentity>, crate::error::IngestError> {
        if let Some(state) = replay
            && state.has_pending(events.iter().map(|event| event.event.identity.run_id))
        {
            state.flush(&self.identities).await;
        }
        let workspace = scope.workspace_id();
        let unknown: Vec<RunId> = events
            .iter()
            .map(|e| e.event.identity.run_id)
            .filter(|run| self.identities.get(workspace, *run).is_none())
            .collect();
        self.stored_identities(scope, unknown, replay).await
    }

    /// The project of the run of `identity`, from the identity cache or
    /// `stored`: only one with the same trace and start time.
    fn project_of(
        &self,
        workspace: WorkspaceId,
        identity: &RunIdentity,
        stored: &HashMap<RunId, StoredIdentity>,
    ) -> Option<ProjectId> {
        let same = |trace_id, start_time| {
            trace_id == identity.trace_id && start_time == identity.start_time
        };
        self.identities
            .get(workspace, identity.run_id)
            .filter(|c| same(c.trace_id, c.start_time))
            .map(|c| c.project_id)
            .or_else(|| {
                stored
                    .get(&identity.run_id)
                    .filter(|s| same(s.identity.trace_id, s.identity.start_time))
                    .map(|s| s.identity.project_id)
            })
    }

    /// Resolves a replay's deferred updates that are due, in the order
    /// data model 3.1 gives: an update of a run whose create the replay
    /// refused is dropped, one that named its project goes there, one whose
    /// run is stored joins it, and the rest go to the `default` project as
    /// of their receive time. Returns the updates that could not be written.
    pub(super) async fn release_replayed(
        &self,
        events: Vec<DeferredEvent>,
        state: &ReplayState,
    ) -> usize {
        let mut unwritten = 0;
        for (scope, events) in by_workspace(events) {
            let workspace = scope.workspace_id();
            let (refused, events): (Vec<_>, Vec<_>) = events.into_iter().partition(|e| {
                state.is_refused(e.event.identity.run_id)
                    || state.is_fenced(e.event.identity.trace_id)
            });
            state.count_dropped(refused.len());
            let stored = match self.stored_of(&scope, &events, Some(state)).await {
                Ok(stored) => stored,
                Err(err) => {
                    tracing::warn!(error = %err, "looking up the runs of replayed updates failed");
                    unwritten += events.len();
                    continue;
                }
            };
            let mut resolved = Vec::with_capacity(events.len());
            for mut deferred in events {
                let identity = deferred.event.identity;
                let named = Some(identity.project_id).filter(|id| *id != unknown_project());
                let project = match named.or_else(|| self.project_of(workspace, &identity, &stored))
                {
                    Some(project) => Some(project),
                    None => self.replayed_default(&scope, &deferred).await,
                };
                if let Some(project) = project {
                    set_project(&mut deferred, project);
                    resolved.push(deferred);
                } else {
                    state.count_dropped(1);
                }
            }
            if !resolved.is_empty() {
                state.wrote(resolved.iter().map(|d| d.event.identity.run_id));
                if let Err(failed) = self.write_deferred(scope, resolved).await {
                    unwritten += failed.len();
                }
            }
        }
        unwritten
    }

    /// The `default` project as of `deferred`'s receive time: replay only
    /// reads the metadata store, so it creates none.
    async fn replayed_default(
        &self,
        scope: &WorkspaceScope,
        deferred: &DeferredEvent,
    ) -> Option<ProjectId> {
        let found = self
            .stores
            .meta
            .projects()
            .named_at(scope, DEFAULT_PROJECT_NAME, deferred.event.received_at)
            .await;
        match found {
            Ok(Some((project, true))) => Some(project),
            Ok(_) => None,
            Err(err) => {
                tracing::warn!(error = %err, "looking up the default project failed");
                None
            }
        }
    }

    /// One workspace's share of a pass.
    async fn resolve_workspace(
        &self,
        scope: WorkspaceScope,
        events: Vec<DeferredEvent>,
        now: Timestamp,
        final_pass: bool,
        pass: &mut Pass,
    ) {
        let workspace = scope.workspace_id();
        let stored = match self.stored_of(&scope, &events, None).await {
            Ok(stored) => stored,
            Err(err) => {
                tracing::warn!(error = %err, "looking up the runs of deferred updates failed");
                HashMap::new()
            }
        };
        let window = i64::try_from(DEFER_WINDOW.as_micros()).unwrap_or(i64::MAX);
        let mut resolved = Vec::new();
        for mut deferred in events {
            let identity = deferred.event.identity;
            if let Some(project) = self.project_of(workspace, &identity, &stored) {
                set_project(&mut deferred, project);
                resolved.push(deferred);
            } else if final_pass || now.micros_since(deferred.event.received_at) >= window {
                pass.expired.push(deferred);
            } else {
                pass.keep.push(deferred);
            }
        }
        if !resolved.is_empty() {
            let count = resolved.len();
            match self.write_deferred(scope, resolved).await {
                Ok(()) => self.counters.accepted(count),
                Err(unwritten) => pass.keep.extend(unwritten),
            }
        }
    }

    /// Writes updates whose run is unknown to their workspace's `default`
    /// project.
    pub(super) async fn write_to_default(&self, events: Vec<DeferredEvent>) {
        for (scope, mut events) in by_workspace(events) {
            let project = match self.projects.default_project(&scope).await {
                Ok(project) => project,
                Err(err) => {
                    tracing::error!(
                        error = %err,
                        count = events.len(),
                        "the default project is unavailable; deferred updates are kept in the archive only"
                    );
                    continue;
                }
            };
            for event in &mut events {
                set_project(event, project);
            }
            let count = events.len();
            if self.write_deferred(scope, events).await.is_ok() {
                self.counters.unresolved_project(count);
                self.counters.accepted(count);
            } else {
                tracing::error!(
                    count,
                    "writing updates to the default project failed; they are kept in the archive only"
                );
            }
        }
    }

    /// Writes resolved deferred updates; returns them when the write
    /// failed.
    async fn write_deferred(
        &self,
        scope: WorkspaceScope,
        events: Vec<DeferredEvent>,
    ) -> Result<(), Vec<DeferredEvent>> {
        let mut batch = WriteBatch::new(scope);
        for deferred in &events {
            batch.events.push(deferred.event.clone());
            batch
                .attachments
                .extend(deferred.attachments.iter().cloned());
        }
        match self.stores.storage.write(batch).await {
            Ok(()) => {
                for deferred in &events {
                    let (run_id, entry) = cache_entry(&deferred.event);
                    self.identities.insert(scope.workspace_id(), run_id, entry);
                }
                Ok(())
            }
            Err(err) => {
                tracing::warn!(error = %err, "writing deferred updates failed");
                Err(events)
            }
        }
    }
}
