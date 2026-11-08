//! The live trace fence (`docs/contracts/data-model.md` section 4.4, ADR
//! 0034): which trace ids of a workspace were deleted, so that an event,
//! feedback write or job write for one is dropped.
//!
//! A workspace's fence is read at most once per [`FENCE_TTL`] per process
//! and kept in memory, keeping Postgres off the hot path. A workspace with
//! more fenced traces than [`FENCE_CAPACITY`] is answered by a batched
//! lookup. When Postgres cannot be read, the last set read is used; with
//! none read yet the caller fails as unavailable, so a fenced trace is
//! never written because the fence could not be read.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use orrery_core::ids::{TraceId, WorkspaceId, WorkspaceScope};
use orrery_meta::{MetaError, MetaStore};

use crate::error::IngestError;

/// How long a fence read is reused.
pub const FENCE_TTL: Duration = Duration::from_secs(10);
/// Traces kept in memory per workspace before lookups are batched.
pub const FENCE_CAPACITY: usize = 65_536;
/// Workspaces kept before the cache is emptied.
const CAPACITY: usize = 16_384;

#[derive(Debug)]
struct Entry {
    fenced: Arc<HashSet<TraceId>>,
    /// False when the workspace has more than [`FENCE_CAPACITY`] fenced
    /// traces: `fenced` then holds only some, and misses are looked up.
    complete: bool,
    read_at: Instant,
}

/// The per-process cache of fenced traces.
#[derive(Debug)]
pub struct TraceFence {
    meta: MetaStore,
    ttl: Duration,
    entries: Mutex<HashMap<WorkspaceId, Entry>>,
}

impl TraceFence {
    /// A cache over `meta`.
    pub fn new(meta: MetaStore) -> Self {
        Self::with_ttl(meta, FENCE_TTL)
    }

    /// A cache over `meta` whose reads live for `ttl`.
    pub fn with_ttl(meta: MetaStore, ttl: Duration) -> Self {
        Self {
            meta,
            ttl,
            entries: Mutex::new(HashMap::new()),
        }
    }

    async fn refresh(&self, scope: &WorkspaceScope) -> Result<(), MetaError> {
        let limit = i64::try_from(FENCE_CAPACITY).unwrap_or(i64::MAX) + 1;
        let traces = self
            .meta
            .trace_deletions()
            .fenced_list(scope, limit)
            .await?;
        let complete = traces.len() <= FENCE_CAPACITY;
        if let Ok(mut entries) = self.entries.lock() {
            if entries.len() >= CAPACITY {
                entries.clear();
            }
            entries.insert(
                scope.workspace_id(),
                Entry {
                    fenced: Arc::new(traces.into_iter().collect()),
                    complete,
                    read_at: Instant::now(),
                },
            );
        }
        Ok(())
    }

    /// Which of `traces` are fenced.
    pub async fn fenced(
        &self,
        scope: &WorkspaceScope,
        traces: &[TraceId],
    ) -> Result<HashSet<TraceId>, IngestError> {
        if traces.is_empty() {
            return Ok(HashSet::new());
        }
        let workspace = scope.workspace_id();
        let snapshot = || -> Option<(Arc<HashSet<TraceId>>, bool, bool)> {
            let entries = self.entries.lock().ok()?;
            let entry = entries.get(&workspace)?;
            Some((
                Arc::clone(&entry.fenced),
                entry.complete,
                entry.read_at.elapsed() < self.ttl,
            ))
        };
        let current = snapshot();
        let (set, complete) = match current {
            Some((set, complete, true)) => (set, complete),
            current => match self.refresh(scope).await {
                Ok(()) => snapshot()
                    .map(|(s, c, _)| (s, c))
                    .ok_or(IngestError::Unavailable("metadata store"))?,
                Err(err) => {
                    tracing::warn!(error = %err, %workspace, "reading the trace fence failed");
                    let (set, complete, _) =
                        current.ok_or(IngestError::Unavailable("metadata store"))?;
                    if !complete {
                        return Err(IngestError::Unavailable("metadata store"));
                    }
                    (set, complete)
                }
            },
        };
        let mut found: HashSet<TraceId> =
            traces.iter().copied().filter(|t| set.contains(t)).collect();
        if !complete && found.len() < traces.len() {
            let misses: Vec<TraceId> = traces
                .iter()
                .copied()
                .filter(|t| !set.contains(t))
                .collect();
            found.extend(
                self.meta
                    .trace_deletions()
                    .fenced_among(scope, &misses)
                    .await
                    .map_err(IngestError::from)?,
            );
        }
        Ok(found)
    }

    /// Adds `traces` to the fence of `workspace`, for this process.
    pub fn add(&self, workspace: WorkspaceId, traces: &[TraceId]) {
        if let Ok(mut entries) = self.entries.lock()
            && let Some(entry) = entries.get_mut(&workspace)
        {
            let mut set = (*entry.fenced).clone();
            set.extend(traces.iter().copied());
            entry.fenced = Arc::new(set);
        }
    }
}
