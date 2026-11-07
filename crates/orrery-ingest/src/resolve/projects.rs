//! Project resolution (`docs/contracts/langsmith-compat.md` section 4.7).
//!
//! An operation names its project by `session_id` (which must exist) or
//! `session_name` (created on first use, as LangSmith does). Both lookups
//! are cached per process for [`ProjectResolver::ttl`], keeping Postgres
//! off the ingest hot path. A name's entry also holds when a project of
//! that name was last deleted: a late `patch` of a run older than that
//! keeps the run's identity ([`ProjectResolver::tombstone_of`]) instead of
//! creating the name anew. A project deleted or renamed through this
//! process is forgotten at once ([`ProjectResolver::forget`]), and one
//! changed through another process when that change's notification
//! arrives (migration 0013); a missed notification makes the process
//! forget everything ([`ProjectResolver::forget_all`]), and the TTL stays
//! the bound. The caches are bounded: when one is full it is emptied.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use orrery_core::ids::{ProjectId, WorkspaceId, WorkspaceScope};
use orrery_meta::{DEFAULT_PROJECT_NAME, MetaError, MetaStore, NameState};

/// Entries each cache holds before it is emptied.
const CAPACITY: usize = 16_384;

struct Cache<K, V> {
    entries: Mutex<HashMap<K, (V, Instant)>>,
}

impl<K: std::hash::Hash + Eq, V: Copy> Cache<K, V> {
    fn new() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
        }
    }

    fn get(&self, key: &K, ttl: Duration, now: Instant) -> Option<V> {
        let entries = self.entries.lock().ok()?;
        entries
            .get(key)
            .filter(|(_, at)| now.duration_since(*at) < ttl)
            .map(|(value, _)| *value)
    }

    fn remove_where(&self, mut doomed: impl FnMut(&K, V) -> bool) {
        if let Ok(mut entries) = self.entries.lock() {
            entries.retain(|key, (value, _)| !doomed(key, *value));
        }
    }

    fn clear(&self) {
        if let Ok(mut entries) = self.entries.lock() {
            entries.clear();
        }
    }

    fn insert(&self, key: K, value: V, now: Instant) {
        if let Ok(mut entries) = self.entries.lock() {
            if entries.len() >= CAPACITY {
                entries.clear();
            }
            entries.insert(key, (value, now));
        }
    }
}

/// Resolves project names and ids, with a cache.
pub struct ProjectResolver {
    meta: MetaStore,
    ttl: Duration,
    names: Cache<(WorkspaceId, String), NameState>,
    ids: Cache<(WorkspaceId, ProjectId), ProjectId>,
    tombstones: Cache<(WorkspaceId, ProjectId, String), bool>,
}

impl std::fmt::Debug for ProjectResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProjectResolver")
            .field("ttl", &self.ttl)
            .finish_non_exhaustive()
    }
}

impl ProjectResolver {
    /// A resolver over `meta` caching lookups for `ttl`.
    pub fn new(meta: MetaStore, ttl: Duration) -> Self {
        Self {
            meta,
            ttl,
            names: Cache::new(),
            ids: Cache::new(),
            tombstones: Cache::new(),
        }
    }

    /// How long a lookup is reused.
    pub const fn ttl(&self) -> Duration {
        self.ttl
    }

    /// What `name` means now: its live project, if any, and when a project
    /// of that name was last deleted. Reads only.
    pub async fn name_state(
        &self,
        scope: &WorkspaceScope,
        name: &str,
    ) -> Result<NameState, MetaError> {
        let key = (scope.workspace_id(), name.to_owned());
        let now = Instant::now();
        if let Some(state) = self.names.get(&key, self.ttl, now) {
            return Ok(state);
        }
        let state = self.meta.projects().name_state(scope, name).await?;
        self.names.insert(key, state, now);
        if let Some(id) = state.live {
            self.ids.insert((scope.workspace_id(), id), id, now);
        }
        Ok(state)
    }

    /// The live project named `name`, created as a tracing project if
    /// there is none.
    pub async fn by_name(
        &self,
        scope: &WorkspaceScope,
        name: &str,
    ) -> Result<ProjectId, MetaError> {
        let now = Instant::now();
        let state = self.name_state(scope, name).await?;
        if let Some(id) = state.live {
            return Ok(id);
        }
        let project = self.meta.projects().get_or_create(scope, name).await?;
        let live = NameState {
            live: Some(project.id),
            ..state
        };
        self.names
            .insert((scope.workspace_id(), name.to_owned()), live, now);
        self.ids
            .insert((scope.workspace_id(), project.id), project.id, now);
        Ok(project.id)
    }

    /// Whether `id` is a deleted project that was named `name`.
    pub async fn tombstone_of(
        &self,
        scope: &WorkspaceScope,
        id: ProjectId,
        name: &str,
    ) -> Result<bool, MetaError> {
        let key = (scope.workspace_id(), id, name.to_owned());
        let now = Instant::now();
        if let Some(found) = self.tombstones.get(&key, self.ttl, now) {
            return Ok(found);
        }
        let found = self
            .meta
            .projects()
            .is_tombstone_of(scope, id, name)
            .await?;
        self.tombstones.insert(key, found, now);
        Ok(found)
    }

    /// Whether the live project `id` exists.
    pub async fn exists(&self, scope: &WorkspaceScope, id: ProjectId) -> Result<bool, MetaError> {
        let key = (scope.workspace_id(), id);
        let now = Instant::now();
        if self.ids.get(&key, self.ttl, now).is_some() {
            return Ok(true);
        }
        let found = self.meta.projects().get(scope, id).await?.is_some();
        if found {
            self.ids.insert(key, id, now);
        }
        Ok(found)
    }

    /// Forgets project `id` of `workspace`, by id and by every name it
    /// was looked up by: call it when the project is deleted or renamed,
    /// so the next run naming it (or its old name) resolves afresh. Names
    /// without a live project go too: `id` may have been created and
    /// deleted under one of them since that entry was read.
    pub fn forget(&self, workspace: WorkspaceId, id: ProjectId) {
        self.ids.remove_where(|key, _| *key == (workspace, id));
        self.names.remove_where(|(ws, _), state| {
            *ws == workspace && state.live.is_none_or(|live| live == id)
        });
        self.tombstones
            .remove_where(|(ws, project, _), _| *ws == workspace && *project == id);
    }

    /// Forgets every cached lookup (after notifications may have been
    /// missed).
    pub fn forget_all(&self) {
        self.ids.clear();
        self.names.clear();
        self.tombstones.clear();
    }

    /// The workspace's `default` project, where runs without a project go.
    pub async fn default_project(&self, scope: &WorkspaceScope) -> Result<ProjectId, MetaError> {
        self.by_name(scope, DEFAULT_PROJECT_NAME).await
    }
}
