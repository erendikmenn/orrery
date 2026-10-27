//! Resolving deferred updates ([`crate::deferred`]) in the background.
//!
//! Every tick takes the queue, completes the updates whose run is now
//! known (from the identity cache, else one stored-identity lookup per
//! workspace), writes them, writes the ones whose window ended to their
//! workspace's `default` project, and queues the rest again. The final
//! pass at shutdown writes everything that is left.

use std::collections::HashMap;
use std::sync::Arc;

use orrery_core::ids::{ProjectId, RunId, WorkspaceScope};
use orrery_core::time::Timestamp;
use orrery_storage::WriteBatch;

use super::Inner;
use super::commit::cache_entry;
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
        let unknown: Vec<RunId> = events
            .iter()
            .map(|e| e.event.identity.run_id)
            .filter(|run| self.identities.get(workspace, *run).is_none())
            .collect();
        let stored = match self.stored_identities(&scope, unknown).await {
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
            let same = |trace_id, start_time| {
                trace_id == identity.trace_id && start_time == identity.start_time
            };
            let project = self
                .identities
                .get(workspace, identity.run_id)
                .filter(|c| same(c.trace_id, c.start_time))
                .map(|c| c.project_id)
                .or_else(|| {
                    stored
                        .get(&identity.run_id)
                        .filter(|s| same(s.identity.trace_id, s.identity.start_time))
                        .map(|s| s.identity.project_id)
                });
            if let Some(project) = project {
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
