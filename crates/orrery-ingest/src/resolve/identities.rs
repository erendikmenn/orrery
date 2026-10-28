//! The in-process cache of run identities
//! (`docs/contracts/data-model.md` section 3.1).
//!
//! Ingest completes an update that names no project from the run's
//! identity, and drops a batched create of a run it already stored. The
//! identities of the runs this process wrote (and looked up) are kept
//! here, so neither needs a read of the trace store in the common case.
//! The cache is bounded: each shard keeps two generations of at most
//! `capacity / (2 * SHARDS)` entries and drops the older generation when
//! the current one is full, which approximates least-recently-used
//! eviction without per-entry bookkeeping. It is never the source of
//! truth: a miss falls back to the trace store, and stale entries can only
//! make duplicate detection miss (which merges harmlessly).

use std::collections::HashMap;
use std::sync::Mutex;

use orrery_core::ids::{ProjectId, RunId, TraceId, WorkspaceId};
use orrery_core::time::Timestamp;

/// Shards of the cache, so concurrent requests rarely wait on one lock.
const SHARDS: usize = 16;

/// What the cache knows about a run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CachedIdentity {
    /// The run's project.
    pub project_id: ProjectId,
    /// The run's trace.
    pub trace_id: TraceId,
    /// The run's identity start time.
    pub start_time: Timestamp,
    /// A create of the run was stored.
    pub has_start: bool,
}

type Key = (WorkspaceId, RunId);

#[derive(Default)]
struct Shard {
    current: HashMap<Key, CachedIdentity>,
    previous: HashMap<Key, CachedIdentity>,
}

/// A bounded cache of run identities, shared by every request.
pub struct IdentityCache {
    shards: Vec<Mutex<Shard>>,
    per_generation: usize,
}

impl std::fmt::Debug for IdentityCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IdentityCache")
            .field("capacity", &(self.per_generation * 2 * SHARDS))
            .finish_non_exhaustive()
    }
}

fn shard_of(run_id: RunId) -> usize {
    // The last byte is random in UUIDv4 and UUIDv7 run ids and comes from
    // the trace id in runs mapped from OpenTelemetry.
    usize::from(run_id.as_bytes()[15]) % SHARDS
}

impl IdentityCache {
    /// A cache of about `capacity` runs (at least one per shard and
    /// generation).
    pub fn new(capacity: usize) -> Self {
        Self {
            shards: (0..SHARDS).map(|_| Mutex::default()).collect(),
            per_generation: (capacity / (2 * SHARDS)).max(1),
        }
    }

    /// The cached identity of a run.
    pub fn get(&self, workspace_id: WorkspaceId, run_id: RunId) -> Option<CachedIdentity> {
        let key = (workspace_id, run_id);
        let mut shard = self.shards.get(shard_of(run_id))?.lock().ok()?;
        if let Some(found) = shard.current.get(&key) {
            return Some(*found);
        }
        let found = shard.previous.remove(&key)?;
        Self::put(&mut shard, self.per_generation, key, found);
        Some(found)
    }

    /// Records a run's identity. A stored create is remembered even when
    /// a later update of the same identity is recorded.
    pub fn insert(&self, workspace_id: WorkspaceId, run_id: RunId, mut identity: CachedIdentity) {
        let key = (workspace_id, run_id);
        let Some(Ok(mut shard)) = self.shards.get(shard_of(run_id)).map(Mutex::lock) else {
            return;
        };
        let known = shard.current.get(&key).or_else(|| shard.previous.get(&key));
        if let Some(known) = known
            && known.has_start
            && known.project_id == identity.project_id
            && known.start_time == identity.start_time
        {
            identity.has_start = true;
        }
        Self::put(&mut shard, self.per_generation, key, identity);
    }

    fn put(shard: &mut Shard, per_generation: usize, key: Key, identity: CachedIdentity) {
        if shard.current.len() >= per_generation && !shard.current.contains_key(&key) {
            shard.previous = std::mem::take(&mut shard.current);
        }
        shard.current.insert(key, identity);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity(has_start: bool) -> CachedIdentity {
        CachedIdentity {
            project_id: ProjectId::from_uuid(uuid::Uuid::from_u128(1)),
            trace_id: TraceId::new_v7(),
            start_time: Timestamp::from_micros(5),
            has_start,
        }
    }

    #[test]
    fn entries_are_found_per_workspace() {
        let cache = IdentityCache::new(1_000);
        let (a, b) = (WorkspaceId::new_v7(), WorkspaceId::new_v7());
        let run = RunId::new_v7();
        let entry = identity(true);
        cache.insert(a, run, entry);
        assert_eq!(cache.get(a, run), Some(entry));
        assert_eq!(cache.get(b, run), None);
    }

    #[test]
    fn a_stored_create_is_not_forgotten_by_an_update() {
        let cache = IdentityCache::new(1_000);
        let workspace = WorkspaceId::new_v7();
        let run = RunId::new_v7();
        cache.insert(workspace, run, identity(true));
        cache.insert(workspace, run, identity(false));
        assert!(cache.get(workspace, run).unwrap().has_start);
        // Another identity (a producer error) replaces it.
        let other = CachedIdentity {
            start_time: Timestamp::from_micros(6),
            has_start: false,
            ..identity(false)
        };
        cache.insert(workspace, run, other);
        assert_eq!(cache.get(workspace, run), Some(other));
    }

    #[test]
    fn the_cache_is_bounded() {
        let cache = IdentityCache::new(2 * SHARDS * 4);
        let workspace = WorkspaceId::new_v7();
        let runs: Vec<RunId> = (0..10_000).map(|_| RunId::new_v7()).collect();
        for run in &runs {
            cache.insert(workspace, *run, identity(false));
        }
        let kept = runs
            .iter()
            .filter(|run| cache.get(workspace, **run).is_some())
            .count();
        assert!(kept <= 2 * SHARDS * 4, "{kept}");
        // The most recent entries survive.
        assert!(cache.get(workspace, runs[runs.len() - 1]).is_some());
    }
}
