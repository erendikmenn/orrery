//! Ingest counters, for logs, tests and the metrics endpoint
//! (`docs/architecture.md` section 15): operations accepted and dropped
//! (`orrery_ingest_rejected_operations_total{reason}`), duplicate creates,
//! updates deferred until their run is known, and those written to the
//! `default` project because it never was
//! (`orrery_ingest_unresolved_project_total`).

use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::RejectReason;

/// Counters of one ingest service.
#[derive(Debug, Default)]
pub struct IngestCounters {
    requests: AtomicU64,
    accepted: AtomicU64,
    rejected: [AtomicU64; RejectReason::ALL.len()],
    duplicates: AtomicU64,
    deferred: AtomicU64,
    unresolved_project: AtomicU64,
    feedback: AtomicU64,
}

/// A copy of the counters.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CountersSnapshot {
    /// Requests acknowledged.
    pub requests: u64,
    /// Operations stored (deferred ones once written).
    pub accepted: u64,
    /// Operations and parts dropped, per reason ([`RejectReason::ALL`]
    /// order).
    pub rejected: [u64; RejectReason::ALL.len()],
    /// Duplicate creates dropped.
    pub duplicates: u64,
    /// Updates deferred because their run was not known yet.
    pub deferred: u64,
    /// Deferred updates written to `default` because their run never
    /// appeared.
    pub unresolved_project: u64,
    /// Feedback entries stored.
    pub feedback: u64,
}

impl CountersSnapshot {
    /// The drops for `reason`.
    pub fn rejected(&self, reason: RejectReason) -> u64 {
        self.rejected.get(reason.index()).copied().unwrap_or(0)
    }

    /// Every drop.
    pub fn rejected_total(&self) -> u64 {
        self.rejected.iter().sum()
    }
}

impl IngestCounters {
    pub(crate) fn request(&self) {
        self.requests.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn accepted(&self, n: usize) {
        self.accepted.fetch_add(n as u64, Ordering::Relaxed);
    }

    pub(crate) fn rejected_n(&self, reason: RejectReason, n: usize) {
        if n > 0
            && let Some(counter) = self.rejected.get(reason.index())
        {
            counter.fetch_add(n as u64, Ordering::Relaxed);
        }
    }

    pub(crate) fn duplicates(&self, n: usize) {
        self.duplicates.fetch_add(n as u64, Ordering::Relaxed);
    }

    pub(crate) fn deferred(&self, n: usize) {
        self.deferred.fetch_add(n as u64, Ordering::Relaxed);
    }

    pub(crate) fn unresolved_project(&self, n: usize) {
        self.unresolved_project
            .fetch_add(n as u64, Ordering::Relaxed);
        orrery_core::metrics::metrics()
            .ingest_unresolved_project
            .inc_by(n as u64);
    }

    pub(crate) fn feedback(&self, n: usize) {
        self.feedback.fetch_add(n as u64, Ordering::Relaxed);
    }

    /// The current values.
    pub fn snapshot(&self) -> CountersSnapshot {
        let load = |counter: &AtomicU64| counter.load(Ordering::Relaxed);
        CountersSnapshot {
            requests: load(&self.requests),
            accepted: load(&self.accepted),
            rejected: std::array::from_fn(|i| self.rejected.get(i).map_or(0, load)),
            duplicates: load(&self.duplicates),
            deferred: load(&self.deferred),
            unresolved_project: load(&self.unresolved_project),
            feedback: load(&self.feedback),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counters_add_up() {
        let counters = IngestCounters::default();
        counters.request();
        counters.accepted(3);
        counters.rejected_n(RejectReason::OutOfWindow, 2);
        counters.rejected_n(RejectReason::InvalidJson, 1);
        counters.rejected_n(RejectReason::InvalidId, 0);
        counters.duplicates(1);
        counters.deferred(2);
        counters.unresolved_project(1);
        counters.feedback(4);
        let snapshot = counters.snapshot();
        assert_eq!(snapshot.requests, 1);
        assert_eq!(snapshot.accepted, 3);
        assert_eq!(snapshot.rejected(RejectReason::OutOfWindow), 2);
        assert_eq!(snapshot.rejected_total(), 3);
        assert_eq!(
            (
                snapshot.duplicates,
                snapshot.deferred,
                snapshot.unresolved_project,
                snapshot.feedback
            ),
            (1, 2, 1, 4)
        );
    }
}
