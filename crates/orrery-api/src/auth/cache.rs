//! The in-process cache of stored credentials (API keys, worker tokens).
//!
//! Every authenticated request needs its key's record; reading it from
//! Postgres each time would put one query on every ingest request. Records
//! are cached by prefix for a short time-to-live, which bounds how long a
//! key revoked through another process keeps working if its notification
//! is missed (the process that revokes a key forgets it at once, and the
//! others when the notification of migration 0013 arrives). Only records are cached, never
//! presented keys, so a wrong secret is still rejected from the cache.
//! The cache is bounded: when it is full, expired entries are dropped,
//! and if that is not enough it starts over.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The most records kept.
pub const MAX_CACHED_KEYS: usize = 10_000;

struct Entry<R> {
    record: R,
    fetched_at: Instant,
    touched_at: Option<Instant>,
}

/// Stored credential records by prefix.
pub(crate) struct KeyCache<R> {
    ttl: Duration,
    touch_interval: Duration,
    entries: Mutex<HashMap<String, Entry<R>>>,
}

impl<R: Clone> KeyCache<R> {
    pub(crate) fn new(ttl: Duration, touch_interval: Duration) -> Self {
        Self {
            ttl,
            touch_interval,
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// The cached record of `prefix`, if it is fresh.
    pub(crate) fn get(&self, prefix: &str, now: Instant) -> Option<R> {
        let entries = self.entries.lock().ok()?;
        let entry = entries.get(prefix)?;
        (now.duration_since(entry.fetched_at) < self.ttl).then(|| entry.record.clone())
    }

    /// Caches `record` under `prefix`.
    pub(crate) fn insert(&self, prefix: &str, record: R, now: Instant) {
        if self.ttl.is_zero() {
            return;
        }
        let Ok(mut entries) = self.entries.lock() else {
            return;
        };
        if entries.len() >= MAX_CACHED_KEYS && !entries.contains_key(prefix) {
            let ttl = self.ttl;
            entries.retain(|_, entry| now.duration_since(entry.fetched_at) < ttl);
            if entries.len() >= MAX_CACHED_KEYS {
                entries.clear();
            }
        }
        let touched_at = entries.get(prefix).and_then(|entry| entry.touched_at);
        entries.insert(
            prefix.to_owned(),
            Entry {
                record,
                fetched_at: now,
                touched_at,
            },
        );
    }

    /// Whether the key's last use should be written now: at most once per
    /// touch interval per key and process. Records the decision.
    pub(crate) fn should_touch(&self, prefix: &str, now: Instant) -> bool {
        let Ok(mut entries) = self.entries.lock() else {
            return false;
        };
        let Some(entry) = entries.get_mut(prefix) else {
            // Not cached (a zero TTL): write every use.
            return true;
        };
        let due = entry
            .touched_at
            .is_none_or(|at| now.duration_since(at) >= self.touch_interval);
        if due {
            entry.touched_at = Some(now);
        }
        due
    }

    /// Forgets `prefix` (after a revocation).
    pub(crate) fn forget(&self, prefix: &str) {
        if let Ok(mut entries) = self.entries.lock() {
            entries.remove(prefix);
        }
    }

    /// Forgets every record (notifications may have been missed).
    pub(crate) fn clear(&self) {
        if let Ok(mut entries) = self.entries.lock() {
            entries.clear();
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.lock().map(|e| e.len()).unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use orrery_core::ids::{ApiKeyId, WorkspaceId};
    use orrery_meta::StoredApiKey;

    use super::*;

    fn record() -> StoredApiKey {
        StoredApiKey {
            id: ApiKeyId::new_v7(),
            workspace_id: WorkspaceId::new_v7(),
            secret_sha256: [0; 32],
            expires_at: None,
            revoked_at: None,
            role: orrery_meta::ApiKeyRole::Member,
        }
    }

    #[test]
    fn records_expire_after_the_ttl() {
        let cache = KeyCache::new(Duration::from_secs(10), Duration::from_secs(60));
        let start = Instant::now();
        let stored = record();
        cache.insert("orr_a", stored.clone(), start);
        assert_eq!(cache.get("orr_a", start), Some(stored.clone()));
        assert_eq!(
            cache.get("orr_a", start + Duration::from_secs(9)),
            Some(stored)
        );
        assert_eq!(cache.get("orr_a", start + Duration::from_secs(10)), None);
        assert_eq!(cache.get("orr_b", start), None);
        cache.forget("orr_a");
        assert_eq!(cache.get("orr_a", start), None);
    }

    #[test]
    fn a_zero_ttl_caches_nothing() {
        let cache = KeyCache::new(Duration::ZERO, Duration::from_secs(60));
        let now = Instant::now();
        cache.insert("orr_a", record(), now);
        assert_eq!(cache.get("orr_a", now), None);
        assert!(cache.should_touch("orr_a", now));
    }

    #[test]
    fn uses_are_written_once_per_interval() {
        let cache = KeyCache::new(Duration::from_secs(600), Duration::from_secs(60));
        let start = Instant::now();
        cache.insert("orr_a", record(), start);
        assert!(cache.should_touch("orr_a", start));
        assert!(!cache.should_touch("orr_a", start + Duration::from_secs(59)));
        // A refresh of the record keeps the last touch.
        cache.insert("orr_a", record(), start + Duration::from_secs(30));
        assert!(!cache.should_touch("orr_a", start + Duration::from_secs(59)));
        assert!(cache.should_touch("orr_a", start + Duration::from_secs(60)));
    }

    #[test]
    fn the_cache_stays_bounded() {
        let cache = KeyCache::new(Duration::from_secs(10), Duration::from_secs(60));
        let start = Instant::now();
        for i in 0..MAX_CACHED_KEYS {
            cache.insert(&format!("orr_{i}"), record(), start);
        }
        assert_eq!(cache.len(), MAX_CACHED_KEYS);
        // Full of fresh entries: start over.
        cache.insert("orr_new", record(), start);
        assert_eq!(cache.len(), 1);
        for i in 0..MAX_CACHED_KEYS - 1 {
            cache.insert(&format!("orr_{i}"), record(), start);
        }
        // Full again, but everything else has expired by now.
        let later = start + Duration::from_secs(20);
        cache.insert("orr_late", record(), later);
        assert_eq!(cache.len(), 1);
        assert!(cache.get("orr_late", later).is_some());
    }

    #[test]
    fn a_full_cache_drops_only_what_has_expired() {
        let ttl = Duration::from_secs(10);
        let cache = KeyCache::new(ttl, Duration::from_secs(60));
        let start = Instant::now();
        let now = start + ttl * 2;
        let fresh = MAX_CACHED_KEYS / 4;
        for i in 0..MAX_CACHED_KEYS - fresh - 1 {
            cache.insert(&format!("orr_old_{i}"), record(), start);
        }
        // Exactly one time-to-live old is expired, as in `get`.
        cache.insert("orr_edge", record(), start + ttl);
        for i in 0..fresh {
            cache.insert(&format!("orr_fresh_{i}"), record(), start + ttl + ttl / 2);
        }
        assert_eq!(cache.len(), MAX_CACHED_KEYS);

        cache.insert("orr_new", record(), now);
        assert_eq!(cache.len(), fresh + 1);
        assert!(cache.get("orr_fresh_0", now).is_some());
        assert!(cache.get("orr_new", now).is_some());
    }

    #[test]
    fn refreshing_a_record_of_a_full_cache_keeps_the_others() {
        let cache = KeyCache::new(Duration::from_secs(10), Duration::from_secs(60));
        let start = Instant::now();
        for i in 0..MAX_CACHED_KEYS {
            cache.insert(&format!("orr_{i}"), record(), start);
        }
        cache.insert("orr_0", record(), start);
        assert_eq!(cache.len(), MAX_CACHED_KEYS);
        assert!(cache.get("orr_1", start).is_some());
    }
}
