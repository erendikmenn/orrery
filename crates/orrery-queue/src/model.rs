//! The queue's types and the mapping of `jobs` rows to them.

use std::time::Duration;

use chrono::{DateTime, Utc};
use orrery_core::error::ValidationError;
use orrery_core::ids::{JobId, ProjectId, RuleId, WorkspaceId};
use orrery_core::job::{JobGrants, JobKey, JobKind, JobStatus, JobUsage, Priority, RateLimit};
use orrery_core::time::Timestamp;
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::error::QueueError;

/// The longest idempotency key.
pub const MAX_IDEMPOTENCY_KEY_LEN: usize = 512;
/// The most jobs one lease hands out.
pub const MAX_LEASE_JOBS: u32 = 32;
/// The longest a lease long-polls.
pub const MAX_LEASE_WAIT: Duration = Duration::from_secs(20);
/// The shortest and longest lease.
pub const LEASE_RANGE: (Duration, Duration) = (Duration::from_secs(10), Duration::from_secs(600));
/// The longest error a job keeps.
pub const MAX_ERROR_LEN: usize = 2_048;

/// A job as stored.
#[derive(Clone, Debug, PartialEq)]
pub struct Job {
    /// Its id.
    pub id: JobId,
    /// The workspace it works for.
    pub workspace_id: WorkspaceId,
    /// What it does.
    pub kind: JobKind,
    /// Its input.
    pub payload: Map<String, Value>,
    /// Where it is.
    pub status: JobStatus,
    /// Its priority class.
    pub priority: Priority,
    /// Leases so far, the lease epoch: the current lease's number while
    /// leased, which fences it (never decreases).
    pub attempts: u32,
    /// Leases that ended because orrery could not answer (ADR 0039); they
    /// consume no attempt.
    pub requeues: u32,
    /// Attempts it may consume ([`Job::charged_attempts`]).
    pub max_attempts: u32,
    /// Not leased before.
    pub run_after: Timestamp,
    /// The current lease's expiry.
    pub locked_until: Option<Timestamp>,
    /// Unique per workspace; results derive their ids from it.
    pub idempotency_key: String,
    /// The last failure.
    pub last_error: Option<String>,
    /// The result of a succeeded job.
    pub result: Option<Value>,
    /// What its LLM calls used.
    pub usage: JobUsage,
    /// The evaluator rule that enqueued it.
    pub rule_id: Option<RuleId>,
    /// The experiment it belongs to.
    pub experiment_id: Option<ProjectId>,
    /// Whether the experiment runner owns this job. Independent of the
    /// nullable rule foreign key, which is cleared when a rule is deleted.
    pub runner_owned: bool,
    /// When it was enqueued.
    pub created_at: Timestamp,
    /// When it last changed.
    pub updated_at: Timestamp,
    /// When it finished.
    pub finished_at: Option<Timestamp>,
    /// When it was first leased (kept across attempts).
    pub first_leased_at: Option<Timestamp>,
}

/// A `jobs` row.
#[derive(sqlx::FromRow)]
pub(crate) struct JobRow {
    id: Uuid,
    workspace_id: Uuid,
    kind: String,
    payload: Value,
    status: String,
    priority: i16,
    attempts: i32,
    max_attempts: i32,
    run_after: DateTime<Utc>,
    locked_until: Option<DateTime<Utc>>,
    idempotency_key: String,
    last_error: Option<String>,
    result: Option<Value>,
    prompt_tokens: i64,
    completion_tokens: i64,
    llm_calls: i32,
    rule_id: Option<Uuid>,
    experiment_id: Option<Uuid>,
    runner_owned: bool,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    finished_at: Option<DateTime<Utc>>,
    first_leased_at: Option<DateTime<Utc>>,
    requeues: i32,
}

fn timestamp(value: DateTime<Utc>) -> Timestamp {
    Timestamp::from_micros(value.timestamp_micros())
}

fn count(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

impl TryFrom<JobRow> for Job {
    type Error = QueueError;

    fn try_from(row: JobRow) -> Result<Self, Self::Error> {
        let Value::Object(payload) = row.payload else {
            return Err(QueueError::Corrupt("a payload is not an object"));
        };
        Ok(Self {
            id: JobId::from_uuid(row.id),
            workspace_id: WorkspaceId::from_uuid(row.workspace_id),
            kind: JobKind::new(&row.kind).map_err(|_| QueueError::Corrupt("an invalid kind"))?,
            payload,
            status: JobStatus::parse(&row.status)
                .ok_or(QueueError::Corrupt("an unknown status"))?,
            priority: Priority::from_i16(row.priority)
                .ok_or(QueueError::Corrupt("an unknown priority"))?,
            attempts: u32::try_from(row.attempts).unwrap_or(0),
            requeues: u32::try_from(row.requeues).unwrap_or(0),
            max_attempts: u32::try_from(row.max_attempts).unwrap_or(1),
            run_after: timestamp(row.run_after),
            locked_until: row.locked_until.map(timestamp),
            idempotency_key: row.idempotency_key,
            last_error: row.last_error,
            result: row.result,
            usage: JobUsage {
                prompt_tokens: count(row.prompt_tokens),
                completion_tokens: count(row.completion_tokens),
                llm_calls: count(i64::from(row.llm_calls)),
            },
            rule_id: row.rule_id.map(RuleId::from_uuid),
            experiment_id: row.experiment_id.map(ProjectId::from_uuid),
            runner_owned: row.runner_owned,
            created_at: timestamp(row.created_at),
            updated_at: timestamp(row.updated_at),
            finished_at: row.finished_at.map(timestamp),
            first_leased_at: row.first_leased_at.map(timestamp),
        })
    }
}

impl Job {
    /// The attempts it consumed, the current lease's included: its leases
    /// less those that ended because orrery could not answer (ADR 0039).
    /// A job is retried after its own failure while this is below
    /// `max_attempts`.
    pub const fn charged_attempts(&self) -> u32 {
        self.attempts.saturating_sub(self.requeues)
    }
}

/// A job to enqueue.
#[derive(Clone, Debug, PartialEq)]
pub struct NewJob {
    /// What it does.
    pub kind: JobKind,
    /// Its input (what the worker reads).
    pub payload: Map<String, Value>,
    /// What its key allows.
    pub grants: JobGrants,
    /// Its priority class.
    pub priority: Priority,
    /// Its fairness group; the workspace when `None`.
    pub fairness_key: Option<String>,
    /// The rate limits its LLM call draws from.
    pub rate_limits: Vec<RateLimit>,
    /// Its estimated tokens (taken from token buckets at lease, corrected
    /// with the actual usage).
    pub estimated_units: u32,
    /// Leases it may have (at least 1).
    pub max_attempts: u32,
    /// Not leased before this time (now when `None`).
    pub run_after: Option<Timestamp>,
    /// Unique per workspace: enqueueing a key again does nothing.
    pub idempotency_key: String,
    /// The evaluator rule that enqueues it.
    pub rule_id: Option<RuleId>,
    /// The experiment it belongs to.
    pub experiment_id: Option<ProjectId>,
    /// Whether the experiment runner owns this job. Independent of the
    /// nullable rule foreign key, which is cleared when a rule is deleted.
    pub runner_owned: bool,
}

impl NewJob {
    /// A job of `kind` with `idempotency_key` and the defaults: no grants,
    /// no rate limits, interactive, five attempts, eligible now.
    pub fn new(kind: JobKind, idempotency_key: impl Into<String>) -> Self {
        Self {
            kind,
            payload: Map::new(),
            grants: JobGrants::default(),
            priority: Priority::Interactive,
            fairness_key: None,
            rate_limits: Vec::new(),
            estimated_units: 1,
            max_attempts: 5,
            run_after: None,
            idempotency_key: idempotency_key.into(),
            rule_id: None,
            experiment_id: None,
            runner_owned: false,
        }
    }

    /// Checks what Postgres would refuse less clearly.
    pub(crate) fn validate(&self) -> Result<(), ValidationError> {
        if self.runner_owned && (self.experiment_id.is_none() || self.rule_id.is_some()) {
            return Err(ValidationError::new(
                "runner_owned",
                "requires an experiment and no rule",
            ));
        }
        let key = &self.idempotency_key;
        if key.is_empty() || key.len() > MAX_IDEMPOTENCY_KEY_LEN || key.contains('\0') {
            return Err(ValidationError::new(
                "idempotency_key",
                format!("must be 1 to {MAX_IDEMPOTENCY_KEY_LEN} bytes without NUL"),
            ));
        }
        if self
            .fairness_key
            .as_ref()
            .is_some_and(|k| k.is_empty() || k.contains('\0'))
        {
            return Err(ValidationError::new("fairness_key", "must not be empty"));
        }
        if self.max_attempts == 0 || i32::try_from(self.max_attempts).is_err() {
            return Err(ValidationError::new("max_attempts", "must be at least 1"));
        }
        if i32::try_from(self.estimated_units).is_err() {
            return Err(ValidationError::new("estimated_units", "is too large"));
        }
        if self
            .rate_limits
            .iter()
            .any(|limit| limit.key.is_empty() || limit.per_minute == 0)
        {
            return Err(ValidationError::new(
                "rate_limits",
                "need a key and at least one unit per minute",
            ));
        }
        Ok(())
    }
}

/// The outcome of enqueueing one job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Enqueued {
    /// The job (an existing one when the key was taken).
    pub id: JobId,
    /// Whether this call created it.
    pub created: bool,
}

/// Who holds a lease: the worker token's id and the worker's own id,
/// so another fleet's worker of the same name never matches it
/// (`docs/adr/0014-worker-tokens-and-lease-bound-job-keys.md`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Holder(String);

impl Holder {
    /// The longest worker id.
    pub const MAX_WORKER_ID_LEN: usize = 128;

    /// The holder `<token>/<worker_id>`: `token` names the worker token
    /// (its id, or `local:<prefix>` for the ephemeral local token), `worker_id` is
    /// the worker process's own id (1 to 128 characters of letters,
    /// digits and `._:@/-`).
    pub fn new(token: &str, worker_id: &str) -> Result<Self, ValidationError> {
        let valid = !worker_id.is_empty()
            && worker_id.len() <= Self::MAX_WORKER_ID_LEN
            && worker_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._:@/-".contains(&b));
        if !valid {
            return Err(ValidationError::new(
                "worker_id",
                "must be 1 to 128 letters, digits and ._:@/- characters",
            ));
        }
        Ok(Self(format!("{token}/{worker_id}")))
    }

    /// The stored `locked_by`.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A lease request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeaseRequest {
    /// Who leases.
    pub holder: Holder,
    /// The kinds it runs.
    pub kinds: Vec<JobKind>,
    /// The most jobs it takes (1 to [`MAX_LEASE_JOBS`]).
    pub max_jobs: u32,
    /// The lease's length.
    pub lease_for: Duration,
    /// How long to wait for work (at most [`MAX_LEASE_WAIT`]).
    pub wait: Duration,
}

impl LeaseRequest {
    pub(crate) fn validate(&self) -> Result<(), ValidationError> {
        if self.kinds.is_empty() || self.kinds.len() > 32 {
            return Err(ValidationError::new("kinds", "must name 1 to 32 kinds"));
        }
        if !(1..=MAX_LEASE_JOBS).contains(&self.max_jobs) {
            return Err(ValidationError::new(
                "max_jobs",
                format!("must be 1 to {MAX_LEASE_JOBS}"),
            ));
        }
        if !(LEASE_RANGE.0..=LEASE_RANGE.1).contains(&self.lease_for) {
            return Err(ValidationError::new(
                "lease_seconds",
                "must be 10 to 600 seconds",
            ));
        }
        if self.wait > MAX_LEASE_WAIT {
            return Err(ValidationError::new(
                "wait_seconds",
                "must be at most 20 seconds",
            ));
        }
        Ok(())
    }
}

/// A leased job and its key, which the worker gets once.
#[derive(Clone, Debug)]
pub struct LeasedJob {
    /// The job, leased (its `attempts` is the lease's attempt number).
    pub job: Job,
    /// Its key for this lease.
    pub key: JobKey,
}

/// A worker's reference to its lease of a job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fence {
    /// The job.
    pub job_id: JobId,
    /// The lease's holder.
    pub holder: Holder,
    /// The lease's attempt number.
    pub attempt: u32,
}

/// A failed attempt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    /// What failed (no secret or payload), kept as `last_error`.
    pub error: String,
    /// Whether another attempt may succeed.
    pub retryable: bool,
    /// A provider's `Retry-After`.
    pub retry_after: Option<Duration>,
}

/// A lease that ended because orrery could not answer its worker: orrery
/// (Postgres, ClickHouse, the API) was unavailable, overloaded or
/// unreachable, so the attempt is not the job's own failure (ADR 0039).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Requeue {
    /// What the worker saw (no secret or payload), kept as `last_error`.
    pub error: String,
    /// The `Retry-After` orrery answered with.
    pub retry_after: Option<Duration>,
}

/// A filter of job lists.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JobFilter {
    /// Only these kinds (all when empty).
    pub kinds: Vec<JobKind>,
    /// Only these states (all when empty).
    pub statuses: Vec<JobStatus>,
    /// Only jobs of this rule.
    pub rule_id: Option<RuleId>,
    /// Only jobs of this experiment.
    pub experiment_id: Option<ProjectId>,
}

/// A page of jobs, newest first.
#[derive(Clone, Debug, PartialEq)]
pub struct JobPage {
    /// The jobs.
    pub items: Vec<Job>,
    /// The cursor of the next page.
    pub next_cursor: Option<String>,
}

/// What a valid job key may do: the job's workspace and grants.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobAccess {
    /// The job.
    pub job_id: JobId,
    /// The lease's attempt.
    pub attempt: u32,
    /// The job's workspace.
    pub workspace_id: WorkspaceId,
    /// Its kind.
    pub kind: JobKind,
    /// Its idempotency key (feedback and run ids derive from it).
    pub idempotency_key: String,
    /// What it may do.
    pub grants: JobGrants,
}

/// The rate-limit reservation of one LLM call through the proxy, settled
/// with [`crate::JobQueue::finish_call`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallReservation {
    /// The job.
    pub job_id: JobId,
    /// Tokens reserved in the job's token buckets.
    pub tokens: u32,
    /// The job's rate-limit keys.
    pub keys: Vec<String>,
    /// The lease whose reservation this call uses, when it is the lease's
    /// own (its first call): that reservation stays the lease's until the
    /// call settles, so a lease that ends first returns it.
    pub lease: Option<u32>,
}

/// What an LLM call used, as the provider reported it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallUsage {
    /// The provider reported its usage.
    Reported {
        /// Prompt tokens.
        prompt_tokens: u64,
        /// Completion tokens.
        completion_tokens: u64,
    },
    /// The provider answered without usage: the reservation stands.
    Unknown,
    /// No call reached the provider (or it refused it before using
    /// anything): the tokens are given back.
    None,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn holders_combine_the_token_and_the_worker() {
        let holder = Holder::new("local", "host-1.pid:42").unwrap();
        assert_eq!(holder.as_str(), "local/host-1.pid:42");
        for bad in ["", "a b", "x\n", &"x".repeat(129)] {
            assert!(Holder::new("t", bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn new_jobs_and_leases_are_checked() {
        let kind = JobKind::new("credential_check").unwrap();
        let job = NewJob::new(kind.clone(), "key");
        assert!(job.validate().is_ok());
        let mut bad = job.clone();
        bad.idempotency_key = String::new();
        assert!(bad.validate().is_err());
        bad = job.clone();
        bad.max_attempts = 0;
        assert!(bad.validate().is_err());
        let lease = LeaseRequest {
            holder: Holder::new("t", "w").unwrap(),
            kinds: vec![kind],
            max_jobs: 1,
            lease_for: Duration::from_secs(60),
            wait: Duration::ZERO,
        };
        assert!(lease.validate().is_ok());
        let mut wrong = lease.clone();
        wrong.max_jobs = 33;
        assert!(wrong.validate().is_err());
        wrong = lease.clone();
        wrong.lease_for = Duration::from_secs(5);
        assert!(wrong.validate().is_err());
        wrong = lease;
        wrong.wait = Duration::from_secs(21);
        assert!(wrong.validate().is_err());
    }

    #[test]
    fn a_new_job_checks_each_field_on_its_own() {
        use orrery_core::job::{RateLimit, RateUnit};
        let kind = JobKind::new("credential_check").unwrap();
        let base = NewJob::new(kind.clone(), "key");

        let mut owned = base.clone();
        owned.runner_owned = true;
        assert!(owned.validate().is_err(), "no experiment");
        owned.experiment_id = Some(ProjectId::new_v7());
        assert!(owned.validate().is_ok());
        owned.rule_id = Some(RuleId::new_v7());
        assert!(owned.validate().is_err(), "experiment and rule");

        let mut key = base.clone();
        key.idempotency_key = "k".repeat(MAX_IDEMPOTENCY_KEY_LEN);
        assert!(key.validate().is_ok());
        key.idempotency_key = "k".repeat(MAX_IDEMPOTENCY_KEY_LEN + 1);
        assert!(key.validate().is_err());
        key.idempotency_key = "a\0".to_owned();
        assert!(key.validate().is_err());

        let mut fair = base.clone();
        fair.fairness_key = Some("a\0".to_owned());
        assert!(fair.validate().is_err());
        fair.fairness_key = Some(String::new());
        assert!(fair.validate().is_err());

        let limit = |key: &str, per_minute: u32| RateLimit {
            key: key.to_owned(),
            unit: RateUnit::Requests,
            per_minute,
        };
        let mut limited = base;
        limited.rate_limits = vec![limit("k", 0)];
        assert!(limited.validate().is_err());
        limited.rate_limits = vec![limit("", 60)];
        assert!(limited.validate().is_err());
        limited.rate_limits = vec![limit("k", 60)];
        assert!(limited.validate().is_ok());

        let lease = |kinds: usize| LeaseRequest {
            holder: Holder::new("t", "w").unwrap(),
            kinds: vec![kind.clone(); kinds],
            max_jobs: 1,
            lease_for: Duration::from_secs(60),
            wait: Duration::ZERO,
        };
        assert!(lease(32).validate().is_ok());
        assert!(lease(33).validate().is_err());
    }
}
