//! The job queue (`docs/architecture.md` section 9, ADR 0004).
//!
//! A Postgres-backed queue shared by every orrery process: jobs are
//! enqueued idempotently per workspace, leased with `FOR UPDATE SKIP
//! LOCKED` round-robin across fairness groups (workspaces) and by
//! priority class and age within one, within the rate limits of their
//! provider credentials (token buckets per credential and per credential
//! and model, debited at lease time and corrected with each call's actual
//! usage), extended with heartbeats, completed, failed with exponential
//! backoff honoring `Retry-After`, cancelled and retried, and requeued by
//! the reaper when a lease expires. Waiting leases long-poll, woken by
//! `LISTEN`/`NOTIFY` ([`orrery_meta::Notifications`]) with a polling
//! fallback.
//!
//! **Only this crate issues the queue's SQL**; the schema is part of
//! `orrery-meta`'s migrations (0004, 0010). Statements are checked at run
//! time against the real schema by the integration tests, as in
//! `orrery-meta`.
//!
//! **Leases are fenced** by their holder ([`Holder`]: the worker token
//! and the worker's id) and attempt number: a heartbeat, completion or
//! failure from an expired attempt changes nothing
//! ([`QueueError::LeaseLost`]). Each lease carries a fresh job key whose
//! hash is stored on the job and cleared when the lease ends
//! (`docs/adr/0014-worker-tokens-and-lease-bound-job-keys.md`).

/// The columns of `JobRow`, as a literal for `concat!`.
macro_rules! job_columns {
    () => {
        "id, workspace_id, kind, payload, status, priority, attempts, max_attempts, run_after, \
         locked_until, idempotency_key, last_error, result, prompt_tokens, completion_tokens, \
         llm_calls, rule_id, experiment_id, runner_owned, created_at, updated_at, finished_at, first_leased_at, \
         requeues"
    };
}

mod buckets;
mod calls;
mod enqueue;
mod error;
mod experiments;
mod jobs;
mod keys;
mod lease;
mod lifecycle;
mod model;
mod retention;
mod rules;
#[cfg(feature = "testing")]
pub mod testing;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use orrery_meta::Notice;
use sqlx::PgPool;
use tokio::sync::{Notify, broadcast};

pub use crate::enqueue::{MAX_ENQUEUE, enqueue_with};
pub use crate::error::QueueError;
pub use crate::experiments::experiment_stats_with;
pub use crate::lifecycle::{MAX_RESULT_BYTES, record_outcome, record_outcomes};
pub use crate::model::{
    CallReservation, CallUsage, Enqueued, Failure, Fence, Holder, Job, JobAccess, JobFilter,
    JobPage, LEASE_RANGE, LeaseRequest, LeasedJob, MAX_ERROR_LEN, MAX_IDEMPOTENCY_KEY_LEN,
    MAX_LEASE_JOBS, MAX_LEASE_WAIT, NewJob, Requeue,
};
pub use crate::retention::{CompactionOutcome, CompactionReport};
pub use crate::rules::{RuleJobStats, cancel_rule_jobs_with};

/// The default [`QueueConfig::max_job_age`]: a day.
pub const DEFAULT_MAX_JOB_AGE: Duration = Duration::from_secs(24 * 3600);

/// Tuning of the queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueueConfig {
    /// The longest a waiting lease sleeps without a notification before
    /// it looks for work again (the fallback for missed notifications).
    pub poll_interval: Duration,
    /// The most fairness groups one lease looks at.
    pub max_groups_per_lease: u32,
    /// The most expired leases one reaper pass requeues.
    pub reap_batch: u32,
    /// Attempts a manual retry adds to what the job has made.
    pub manual_retry_attempts: u32,
    /// The age past which a job is no longer requeued when orrery could
    /// not answer its worker: it fails instead (ADR 0039).
    pub max_job_age: Duration,
}

impl Default for QueueConfig {
    fn default() -> Self {
        Self {
            poll_interval: Duration::from_secs(5),
            max_groups_per_lease: 16,
            reap_batch: 500,
            manual_retry_attempts: 3,
            max_job_age: DEFAULT_MAX_JOB_AGE,
        }
    }
}

/// The job queue over the metadata store's pool. Cheap to clone; clones
/// share the wake-ups of waiting leases.
#[derive(Clone)]
pub struct JobQueue {
    inner: Arc<Inner>,
}

struct Inner {
    pool: PgPool,
    config: QueueConfig,
    /// Wakes the leases waiting in this process.
    wake: Notify,
    /// Set by [`JobQueue::close`]: waiting leases return at once.
    closed: AtomicBool,
}

impl std::fmt::Debug for JobQueue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JobQueue")
            .field("config", &self.inner.config)
            .finish_non_exhaustive()
    }
}

impl JobQueue {
    /// A queue over `pool` (the metadata store's).
    pub fn new(pool: PgPool, config: QueueConfig) -> Self {
        Self {
            inner: Arc::new(Inner {
                pool,
                config,
                wake: Notify::new(),
                closed: AtomicBool::new(false),
            }),
        }
    }

    /// The configuration.
    pub fn config(&self) -> &QueueConfig {
        &self.inner.config
    }

    pub(crate) fn pool(&self) -> &PgPool {
        &self.inner.pool
    }

    /// Wakes the leases waiting in this process, so they look for work
    /// now.
    pub fn wake(&self) {
        self.inner.wake.notify_waiters();
    }

    /// Makes waiting leases return (empty) at once, and every later lease
    /// return without waiting: call it when the process shuts down, so a
    /// long poll does not hold the HTTP server's drain.
    pub fn close(&self) {
        self.inner.closed.store(true, Ordering::SeqCst);
        self.wake();
    }

    fn is_closed(&self) -> bool {
        self.inner.closed.load(Ordering::SeqCst)
    }

    /// Wakes waiting leases on every job notification of another process
    /// (and on every possibly missed one), until `notices` closes. Spawn
    /// it with the process's [`orrery_meta::Notifications`].
    pub async fn follow(self, mut notices: broadcast::Receiver<Notice>) {
        loop {
            match notices.recv().await {
                Ok(Notice::Job { .. } | Notice::Lost)
                | Err(broadcast::error::RecvError::Lagged(_)) => self.wake(),
                Ok(_) => {}
                Err(broadcast::error::RecvError::Closed) => return,
            }
        }
    }
}
