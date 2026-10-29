//! Project resolution (`docs/contracts/langsmith-compat.md` section 4.7).
//!
//! An operation names its project by `session_id` (which must exist) or
//! `session_name` (created on first use, as LangSmith does). Both lookups
//! are cached per process for [`ProjectResolver::ttl`], keeping Postgres
//! off the ingest hot path. A project deleted or renamed through this
//! process is forgotten at once ([`ProjectResolver::forget`]), and one
//! changed through another process when that change's notification
//! arrives (migration 0013); a missed notification makes the process
//! forget everything ([`ProjectResolver::forget_all`]), and the TTL stays
//! the bound. The caches are bounded: when one is full it is emptied.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use orrery_core::ids::{ProjectId, WorkspaceId, WorkspaceScope};
use orrery_meta::{DEFAULT_PROJECT_NAME, MetaError, MetaStore};

/// Entries each cache holds before it is emptied.
const CAPACITY: usize = 16_384;

struct Cache<K> {
    entries: Mutex<HashMap<K, (ProjectId, Instant)>>,
}

impl<K: std::hash::Hash + Eq> Cache<K> {
    fn new() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
        }
    }

    fn get(&self, key: &K, ttl: Duration, now: Instant) -> Option<ProjectId> {
        let entries = self.entries.lock().ok()?;
        entries
            .get(key)
            .filter(|(_, at)| now.duration_since(*at) < ttl)
            .map(|(id, _)| *id)
    }

    fn remove_where(&self, mut doomed: impl FnMut(&K, ProjectId) -> bool) {
        if let Ok(mut entries) = self.entries.lock() {
            entries.retain(|key, (id, _)| !doomed(key, *id));
        }
    }

    fn clear(&self) {
        if let Ok(mut entries) = self.entries.lock() {
            entries.clear();
        }
    }

    fn insert(&self, key: K, id: ProjectId, now: Instant) {
        if let Ok(mut entries) = self.entries.lock() {
            if entries.len() >= CAPACITY {
                entries.clear();
            }
            entries.insert(key, (id, now));
        }
    }
}

/// Resolves project names and ids, with a cache.
pub struct ProjectResolver {
    meta: MetaStore,
    ttl: Duration,
    names: Cache<(WorkspaceId, String)>,
    ids: Cache<(WorkspaceId, ProjectId)>,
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
        }
    }

    /// How long a lookup is reused.
    pub const fn ttl(&self) -> Duration {
        self.ttl
    }

    /// The live project named `name`, created as a tracing project if
    /// there is none.
    pub async fn by_name(
        &self,
        scope: &WorkspaceScope,
        name: &str,
    ) -> Result<ProjectId, MetaError> {
        let key = (scope.workspace_id(), name.to_owned());
        let now = Instant::now();
        if let Some(id) = self.names.get(&key, self.ttl, now) {
            return Ok(id);
        }
        let project = self.meta.projects().get_or_create(scope, name).await?;
        self.names.insert(key, project.id, now);
        self.ids
            .insert((scope.workspace_id(), project.id), project.id, now);
        Ok(project.id)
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
    /// so the next run naming it (or its old name) resolves afresh.
    pub fn forget(&self, workspace: WorkspaceId, id: ProjectId) {
        self.ids.remove_where(|key, _| *key == (workspace, id));
        self.names
            .remove_where(|(ws, _), cached| *ws == workspace && cached == id);
    }

    /// Forgets every cached lookup (after notifications may have been
    /// missed).
    pub fn forget_all(&self) {
        self.ids.clear();
        self.names.clear();
    }

    /// The workspace's `default` project, where runs without a project go.
    pub async fn default_project(&self, scope: &WorkspaceScope) -> Result<ProjectId, MetaError> {
        self.by_name(scope, DEFAULT_PROJECT_NAME).await
    }
}
