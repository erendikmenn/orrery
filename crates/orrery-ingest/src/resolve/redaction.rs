//! The redaction policy of a workspace, cached
//! (`docs/contracts/data-model.md` section 4.4).
//!
//! A policy is read at most once per [`POLICY_TTL`] per process, keeping
//! Postgres off the ingest hot path; a change made through this process
//! or notified from another ([`orrery_meta::Notice::RedactionPolicy`])
//! makes the next request read it again. When the metadata store cannot
//! be read, the last policy read applies without its `keep_keys`, so
//! ingest never removes less; with none read yet the request fails as
//! unavailable, before it is archived.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use orrery_core::ids::{WorkspaceId, WorkspaceScope};
use orrery_core::redaction::{KeySet, RedactionPolicy};
use orrery_meta::MetaStore;

use crate::error::IngestError;

/// How long a policy read is reused.
pub const POLICY_TTL: Duration = Duration::from_secs(10);
/// Workspaces cached before the cache is emptied.
const CAPACITY: usize = 16_384;

#[derive(Debug)]
struct Entry {
    keys: KeySet,
    /// The policy without its `keep_keys`.
    fallback: KeySet,
    read_at: Option<Instant>,
}

/// Effective redaction sets per workspace.
#[derive(Debug)]
pub struct RedactionCache {
    meta: MetaStore,
    ttl: Duration,
    entries: Mutex<HashMap<WorkspaceId, Entry>>,
}

impl RedactionCache {
    /// A cache over `meta`.
    pub fn new(meta: MetaStore) -> Self {
        Self::with_ttl(meta, POLICY_TTL)
    }

    /// A cache over `meta` whose entries live for `ttl`.
    pub fn with_ttl(meta: MetaStore, ttl: Duration) -> Self {
        Self {
            meta,
            ttl,
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// The keys to remove from a request of `scope`.
    pub async fn effective(&self, scope: &WorkspaceScope) -> Result<KeySet, IngestError> {
        let workspace = scope.workspace_id();
        let now = Instant::now();
        if let Ok(entries) = self.entries.lock()
            && let Some(entry) = entries.get(&workspace)
            && entry
                .read_at
                .is_some_and(|at| now.duration_since(at) < self.ttl)
        {
            return Ok(entry.keys.clone());
        }
        match self.meta.redaction_policies().current(scope).await {
            Ok(stored) => {
                let policy = stored.map_or_else(RedactionPolicy::default, |s| s.policy);
                let keys = policy.effective();
                let fallback = policy.effective_without_keeps();
                if let Ok(mut entries) = self.entries.lock() {
                    if entries.len() >= CAPACITY {
                        entries.clear();
                    }
                    entries.insert(
                        workspace,
                        Entry {
                            keys: keys.clone(),
                            fallback,
                            read_at: Some(now),
                        },
                    );
                }
                Ok(keys)
            }
            Err(err) => {
                tracing::warn!(error = %err, %workspace, "reading the redaction policy failed");
                self.entries
                    .lock()
                    .ok()
                    .and_then(|entries| entries.get(&workspace).map(|e| e.fallback.clone()))
                    .ok_or(IngestError::Unavailable("metadata store"))
            }
        }
    }

    /// The next request of `workspace` reads its policy again.
    pub fn forget(&self, workspace: WorkspaceId) {
        if let Ok(mut entries) = self.entries.lock()
            && let Some(entry) = entries.get_mut(&workspace)
        {
            entry.read_at = None;
        }
    }

    /// Every workspace's next request reads its policy again; the last
    /// policies read stay as the fallback.
    pub fn forget_all(&self) {
        if let Ok(mut entries) = self.entries.lock() {
            for entry in entries.values_mut() {
                entry.read_at = None;
            }
        }
    }
}
