//! Jobs of the job queue (`docs/architecture.md` section 9,
//! `docs/adr/0014-worker-tokens-and-lease-bound-job-keys.md`).
//!
//! The queue itself lives in `orrery-queue`; this module holds what other
//! crates share with it: a job's kind, status and priority class, its
//! usage, the grants its job key carries, the job key format, the retry
//! backoff, and the token buckets of its rate limits.

use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::api_key::RandomUnavailable;
use crate::error::{ErrorCode, HasErrorCode, ValidationError};
use crate::ids::{
    CredentialId, DatasetId, EvaluatorId, ExampleId, JobId, ProjectId, RunId, TraceId,
};
use crate::prefixed::{self, SECRET_HASH_LEN, SECRET_LEN};
use crate::secret::{SecretBytes, SecretString};
use crate::time::Timestamp;

/// The longest job kind.
pub const MAX_KIND_LEN: usize = 64;

/// What a job does (`evaluate_run`, `run_experiment_target`, ...): a
/// lowercase identifier of at most [`MAX_KIND_LEN`] characters. Kinds are
/// added over time; a worker leases only the kinds it names.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct JobKind(String);

impl JobKind {
    /// Evaluates one run with one evaluator (online rules, experiments).
    pub const EVALUATE_RUN: &'static str = "evaluate_run";
    /// Runs an experiment's target on one example.
    pub const RUN_EXPERIMENT_TARGET: &'static str = "run_experiment_target";
    /// Checks a provider credential end to end through a worker.
    pub const CREDENTIAL_CHECK: &'static str = "credential_check";
    /// The kinds this version of orrery creates.
    pub const KNOWN: [&'static str; 3] = [
        Self::EVALUATE_RUN,
        Self::RUN_EXPERIMENT_TARGET,
        Self::CREDENTIAL_CHECK,
    ];

    /// A kind: `^[a-z][a-z0-9_]*$`, at most [`MAX_KIND_LEN`] characters.
    pub fn new(text: &str) -> Result<Self, ValidationError> {
        let valid = !text.is_empty()
            && text.len() <= MAX_KIND_LEN
            && text.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
            && text
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
        if valid {
            Ok(Self(text.to_owned()))
        } else {
            Err(ValidationError::new(
                "kind",
                format!(
                    "must be 1 to {MAX_KIND_LEN} lowercase letters, digits and underscores, starting with a letter"
                ),
            ))
        }
    }

    /// The kind's name.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The kind as a metric label: a known kind, else `other`, so a label
    /// never takes an unbounded value.
    pub fn metric_label(&self) -> &'static str {
        Self::KNOWN
            .iter()
            .find(|known| **known == self.0)
            .copied()
            .unwrap_or("other")
    }
}

impl fmt::Debug for JobKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "JobKind({})", self.0)
    }
}

impl fmt::Display for JobKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for JobKind {
    type Error = ValidationError;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        Self::new(&text)
    }
}

impl From<JobKind> for String {
    fn from(kind: JobKind) -> Self {
        kind.0
    }
}

/// Where a job is in its life.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    /// Waiting for a lease (possibly not before its `run_after`).
    Queued,
    /// Leased to a worker until `locked_until`.
    Leased,
    /// Finished with a result.
    Succeeded,
    /// Finished without one: a non-retryable failure or no attempts left.
    Failed,
    /// Cancelled by a user.
    Cancelled,
}

impl JobStatus {
    /// Every status.
    pub const ALL: [Self; 5] = [
        Self::Queued,
        Self::Leased,
        Self::Succeeded,
        Self::Failed,
        Self::Cancelled,
    ];

    /// The stored and API name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Leased => "leased",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    /// The status named `text`.
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|status| status.as_str() == text)
    }

    /// Whether the job is finished (succeeded, failed or cancelled).
    pub const fn is_finished(self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed | Self::Cancelled)
    }
}

/// A job's priority class. Within a workspace (a fairness group) every
/// eligible job of a class is leased before any of the next
/// (`docs/architecture.md` section 9).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    /// Interactive work and online rules (stored as 0).
    Interactive,
    /// Experiments (stored as 1).
    Experiment,
    /// Backfills (stored as 2).
    Backfill,
}

impl Priority {
    /// Every class, first served first.
    pub const ALL: [Self; 3] = [Self::Interactive, Self::Experiment, Self::Backfill];

    /// The stored value (`jobs.priority`).
    pub const fn as_i16(self) -> i16 {
        match self {
            Self::Interactive => 0,
            Self::Experiment => 1,
            Self::Backfill => 2,
        }
    }

    /// The class stored as `value`.
    pub fn from_i16(value: i16) -> Option<Self> {
        Self::ALL.into_iter().find(|class| class.as_i16() == value)
    }

    /// The API name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Interactive => "interactive",
            Self::Experiment => "experiment",
            Self::Backfill => "backfill",
        }
    }
}

/// What a job's calls through the LLM proxy used, over all its attempts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobUsage {
    /// Prompt (input) tokens.
    pub prompt_tokens: u64,
    /// Completion (output) tokens.
    pub completion_tokens: u64,
    /// Calls made.
    pub llm_calls: u64,
}

/// An example a job may read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExampleGrant {
    /// Its dataset.
    pub dataset_id: DatasetId,
    /// The example.
    pub example_id: ExampleId,
}

/// The project a job writes its trace into.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ProjectGrant {
    /// The project of this name (created on first use, like any project a
    /// run names): `evaluators` for evaluator runs.
    Name(String),
    /// This project (an experiment).
    Id(ProjectId),
}

/// The trace a job may write, and where.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TraceGrant {
    /// The trace: every run the job writes belongs to it (its root run id
    /// is `RunId::for_job` of the job's idempotency key).
    pub trace_id: TraceId,
    /// The project every run of it names.
    pub project: ProjectGrant,
    /// The only reference example its runs may name (an experiment's
    /// target job, `docs/adr/0017-orrery-s-experiment-runner.md`); none
    /// may name one when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference_example_id: Option<ExampleId>,
}

/// The LLM a job may call through the proxy.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LlmGrant {
    /// The provider credential.
    pub credential_id: CredentialId,
    /// The model (the only one the proxy accepts for this job).
    pub model: String,
}

/// The evaluator revision a job evaluates with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvaluatorGrant {
    /// The evaluator.
    pub evaluator_id: EvaluatorId,
    /// Its revision.
    pub revision: u32,
}

/// What a job's key allows, stored with the job when orrery enqueues it
/// (`docs/adr/0014-worker-tokens-and-lease-bound-job-keys.md`). Anything
/// it does not name is refused.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobGrants {
    /// Runs it may read (their detail and payloads).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runs: Vec<RunId>,
    /// Traces it may read whole.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub traces: Vec<TraceId>,
    /// Examples it may read, at any version.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub examples: Vec<ExampleGrant>,
    /// The trace it may write.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace: Option<TraceGrant>,
    /// Runs it may score; its feedback ids derive from its idempotency key
    /// and the feedback key (`FeedbackId::for_job`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub feedback_runs: Vec<RunId>,
    /// The LLM it may call through the proxy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm: Option<LlmGrant>,
    /// The evaluator revision it may read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evaluator: Option<EvaluatorGrant>,
}

impl JobGrants {
    /// Whether the job may read run `run_id`.
    pub fn allows_run(&self, run_id: RunId) -> bool {
        self.runs.contains(&run_id)
    }

    /// Whether the job may read trace `trace_id` whole.
    pub fn allows_trace(&self, trace_id: TraceId) -> bool {
        self.traces.contains(&trace_id)
    }

    /// Whether the job may read example `example_id` of `dataset_id`.
    pub fn allows_example(&self, dataset_id: DatasetId, example_id: ExampleId) -> bool {
        self.examples
            .iter()
            .any(|grant| grant.dataset_id == dataset_id && grant.example_id == example_id)
    }

    /// Whether the job may write feedback on run `run_id`.
    pub fn allows_feedback_on(&self, run_id: RunId) -> bool {
        self.feedback_runs.contains(&run_id)
    }

    /// Whether the job may read revision `revision` of evaluator
    /// `evaluator_id`.
    pub fn allows_evaluator(&self, evaluator_id: EvaluatorId, revision: u32) -> bool {
        self.evaluator
            .is_some_and(|grant| grant.evaluator_id == evaluator_id && grant.revision == revision)
    }

    /// The root run of the trace the job may write (its id is the trace
    /// id): what the job's feedback names as its source run.
    pub fn trace_root(&self) -> Option<RunId> {
        self.trace
            .as_ref()
            .map(|grant| RunId::from_uuid(grant.trace_id.as_uuid()))
    }
}

/// Retries back off exponentially from this delay...
pub const BACKOFF_BASE: Duration = Duration::from_secs(1);
/// ...up to this one.
pub const BACKOFF_CAP: Duration = Duration::from_secs(15 * 60);
/// The longest provider `Retry-After` honored.
pub const MAX_RETRY_AFTER: Duration = Duration::from_secs(3600);

/// The delay before the next attempt of a job that failed its
/// `attempt`-th attempt (1-based): exponential from [`BACKOFF_BASE`],
/// doubling per attempt up to [`BACKOFF_CAP`], with equal jitter (half the
/// delay fixed, half scaled by `jitter` in `[0, 1)`), so workers that
/// failed together do not retry together; at least the provider's
/// `retry_after` (at most [`MAX_RETRY_AFTER`]).
pub fn retry_delay(attempt: u32, retry_after: Option<Duration>, jitter: f64) -> Duration {
    let doublings = attempt.saturating_sub(1).min(20);
    let exponential = BACKOFF_BASE
        .saturating_mul(1_u32 << doublings)
        .min(BACKOFF_CAP);
    let half = exponential / 2;
    let jitter = if jitter.is_finite() {
        jitter.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let delay = half + half.mul_f64(jitter);
    retry_after.map_or(delay, |after| delay.max(after.min(MAX_RETRY_AFTER)))
}

/// Requeues after orrery could not answer back off exponentially from
/// [`BACKOFF_BASE`] up to this delay (ADR 0039).
pub const REQUEUE_CAP: Duration = Duration::from_secs(60);

/// The delay before a job is leased again after its `requeue`-th requeue
/// (1-based), a lease that ended because orrery could not answer:
/// exponential from [`BACKOFF_BASE`], doubling up to [`REQUEUE_CAP`], with
/// equal jitter like [`retry_delay`], and at least `retry_after` (an
/// overloaded orrery's `Retry-After`, at most [`REQUEUE_CAP`]).
pub fn requeue_delay(requeue: u32, retry_after: Option<Duration>, jitter: f64) -> Duration {
    let doublings = requeue.saturating_sub(1).min(20);
    let exponential = BACKOFF_BASE
        .saturating_mul(1_u32 << doublings)
        .min(REQUEUE_CAP);
    let half = exponential / 2;
    let jitter = if jitter.is_finite() {
        jitter.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let delay = half + half.mul_f64(jitter);
    retry_after.map_or(delay, |after| delay.max(after.min(REQUEUE_CAP)))
}

/// A random jitter in `[0, 1)` for [`retry_delay`].
pub fn random_jitter() -> f64 {
    let mut bytes = [0_u8; 4];
    if getrandom::fill(&mut bytes).is_err() {
        return 0.5;
    }
    f64::from(u32::from_le_bytes(bytes)) / (f64::from(u32::MAX) + 1.0)
}

/// The tag of job keys.
const JOB_KEY_TAG: &str = "orrj_";

/// A leased job's key (`orrj_<job id, 32 hex digits>_<attempt>_<secret>`):
/// a bearer secret bound to one lease of one job
/// (`docs/adr/0014-worker-tokens-and-lease-bound-job-keys.md`).
#[derive(Clone)]
pub struct JobKey {
    job_id: JobId,
    attempt: u32,
    secret: SecretBytes,
}

/// A string that is not a job key. Never carries the key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("not an orrery job key")]
pub struct InvalidJobKey;

impl HasErrorCode for InvalidJobKey {
    fn error_code(&self) -> ErrorCode {
        ErrorCode::Unauthorized
    }
}

impl JobKey {
    /// A fresh key for lease `attempt` of `job_id`.
    pub fn generate(job_id: JobId, attempt: u32) -> Result<Self, RandomUnavailable> {
        let secret = prefixed::random_secret(SECRET_LEN).map_err(|_| RandomUnavailable)?;
        Ok(Self {
            job_id,
            attempt,
            secret,
        })
    }

    /// Whether `text` is tagged as a job key, so a caller can tell it from
    /// an API key without parsing it.
    pub fn is_tagged(text: &str) -> bool {
        text.starts_with(JOB_KEY_TAG)
    }

    /// Parses a key from a borrowed string (a request header). The caller
    /// must not log `text`.
    pub fn parse_str(text: &str) -> Result<Self, InvalidJobKey> {
        use base64::Engine as _;
        let rest = text.strip_prefix(JOB_KEY_TAG).ok_or(InvalidJobKey)?;
        let (job, rest) = rest.split_once('_').ok_or(InvalidJobKey)?;
        let (attempt, secret) = rest.split_once('_').ok_or(InvalidJobKey)?;
        if job.len() != 32
            || !job
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(InvalidJobKey);
        }
        let job_id: JobId = job.parse().map_err(|_| InvalidJobKey)?;
        if attempt.is_empty()
            || attempt.len() > 10
            || attempt.starts_with('0')
            || !attempt.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(InvalidJobKey);
        }
        let attempt: u32 = attempt.parse().map_err(|_| InvalidJobKey)?;
        let secret = SecretBytes::new(
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(secret)
                .map_err(|_| InvalidJobKey)?,
        );
        if secret.expose().len() != SECRET_LEN {
            return Err(InvalidJobKey);
        }
        Ok(Self {
            job_id,
            attempt,
            secret,
        })
    }

    /// The job.
    pub const fn job_id(&self) -> JobId {
        self.job_id
    }

    /// The lease's attempt number.
    pub const fn attempt(&self) -> u32 {
        self.attempt
    }

    /// The full key, to hand to the worker once. Never log it.
    pub fn to_key_string(&self) -> SecretString {
        use base64::Engine as _;
        let mut text = format!(
            "{JOB_KEY_TAG}{}_{}_",
            self.job_id.as_uuid().simple(),
            self.attempt
        );
        base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode_string(self.secret.expose(), &mut text);
        SecretString::new(text)
    }

    /// The SHA-256 hash of the secret: the only form of it that is stored.
    pub fn secret_sha256(&self) -> [u8; SECRET_HASH_LEN] {
        prefixed::sha256(self.secret.expose())
    }

    /// Whether `stored_hash` is the SHA-256 hash of this key's secret,
    /// compared in constant time.
    pub fn verify(&self, stored_hash: &[u8]) -> bool {
        prefixed::verify(self.secret.expose(), stored_hash)
    }
}

impl fmt::Debug for JobKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JobKey")
            .field("job_id", &self.job_id)
            .field("attempt", &self.attempt)
            .field("secret", &self.secret)
            .finish()
    }
}

/// What a rate limit counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RateUnit {
    /// Calls: each call takes one.
    Requests,
    /// Tokens: a call takes its estimate, corrected with its usage.
    Tokens,
}

impl RateUnit {
    /// The stored name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Requests => "requests",
            Self::Tokens => "tokens",
        }
    }

    /// The unit stored as `text`.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "requests" => Some(Self::Requests),
            "tokens" => Some(Self::Tokens),
            _ => None,
        }
    }
}

/// A rate limit a job draws from: a token bucket holding a minute's worth
/// of units, refilled continuously.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RateLimit {
    /// The bucket's key.
    pub key: String,
    /// What it counts.
    pub unit: RateUnit,
    /// Units per minute (the bucket's capacity).
    pub per_minute: u32,
}

impl RateLimit {
    /// Calls with `credential`: `cred:<id>:requests`.
    pub fn requests(credential: CredentialId, per_minute: u32) -> Self {
        Self {
            key: format!("cred:{credential}:requests"),
            unit: RateUnit::Requests,
            per_minute,
        }
    }

    /// Tokens of `model` with `credential`:
    /// `cred:<id>:model:<model>:tokens`.
    pub fn tokens(credential: CredentialId, model: &str, per_minute: u32) -> Self {
        Self {
            key: format!("cred:{credential}:model:{model}:tokens"),
            unit: RateUnit::Tokens,
            per_minute,
        }
    }

    /// The bucket's capacity.
    pub fn capacity(&self) -> f64 {
        f64::from(self.per_minute)
    }

    /// The bucket's refill rate per second.
    pub fn refill_per_second(&self) -> f64 {
        f64::from(self.per_minute) / 60.0
    }
}

/// A token bucket, refilled lazily: at use, its level is
/// `min(capacity, tokens + refill_per_second * elapsed)`. Tokens may go
/// negative when actual usage exceeds an estimate (refills pay the debt).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TokenBucket {
    /// The most tokens it holds.
    pub capacity: f64,
    /// Tokens added per second.
    pub refill_per_second: f64,
    /// Tokens at `updated_at`.
    pub tokens: f64,
    /// When `tokens` was last set.
    pub updated_at: Timestamp,
}

/// Microseconds as seconds.
#[allow(clippy::cast_precision_loss)]
fn seconds_between(from: Timestamp, to: Timestamp) -> f64 {
    (to.as_micros().saturating_sub(from.as_micros())).max(0) as f64 / 1e6
}

impl TokenBucket {
    /// The level at `now`.
    pub fn level(&self, now: Timestamp) -> f64 {
        let refilled = self.tokens + self.refill_per_second * seconds_between(self.updated_at, now);
        refilled.min(self.capacity)
    }

    /// Takes `amount` at `now` when the bucket holds it (or, for an amount
    /// larger than the capacity, when it is full, going into debt), else
    /// returns how long until it will.
    pub fn take(&mut self, amount: f64, now: Timestamp) -> Result<(), Duration> {
        let level = self.level(now);
        let needed = amount.min(self.capacity);
        if level + 1e-9 >= needed {
            self.tokens = level - amount;
            self.updated_at = self.updated_at.max(now);
            return Ok(());
        }
        let missing = needed - level;
        let seconds = if self.refill_per_second > 0.0 {
            missing / self.refill_per_second
        } else {
            MAX_RETRY_AFTER.as_secs_f64()
        };
        Err(Duration::from_secs_f64(
            seconds.clamp(0.001, MAX_RETRY_AFTER.as_secs_f64()),
        ))
    }

    /// Adds `amount` at `now` (a refund; negative for a further debit
    /// after the fact), never past the capacity.
    pub fn adjust(&mut self, amount: f64, now: Timestamp) {
        self.tokens = (self.level(now) + amount).min(self.capacity);
        self.updated_at = self.updated_at.max(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn older_clock_readings_never_refill_the_same_interval_twice() {
        let recent = Timestamp::from_micros(2_000_000);
        let stale = Timestamp::from_micros(0);
        for refund in [false, true] {
            let mut bucket = TokenBucket {
                capacity: 100.0,
                refill_per_second: 10.0,
                tokens: 50.0,
                updated_at: recent,
            };
            if refund {
                bucket.adjust(-10.0, stale);
            } else {
                bucket.take(10.0, stale).unwrap();
            }
            assert_eq!(bucket.updated_at, recent);
            assert!((bucket.level(recent) - 40.0).abs() < 1e-9);
        }
    }

    #[test]
    fn kinds_are_lowercase_identifiers() {
        for good in ["evaluate_run", "a", "x2_y"] {
            assert_eq!(JobKind::new(good).unwrap().as_str(), good);
        }
        for bad in ["", "Eval", "2x", "a-b", "a b", &"x".repeat(65)] {
            assert!(JobKind::new(bad).is_err(), "{bad}");
        }
        assert_eq!(
            JobKind::new("evaluate_run").unwrap().metric_label(),
            "evaluate_run"
        );
        assert_eq!(JobKind::new("custom").unwrap().metric_label(), "other");
        let kind: JobKind = serde_json::from_str("\"credential_check\"").unwrap();
        assert_eq!(kind.as_str(), JobKind::CREDENTIAL_CHECK);
        assert!(serde_json::from_str::<JobKind>("\"Bad\"").is_err());
    }

    #[test]
    fn statuses_and_priorities_round_trip() {
        for status in JobStatus::ALL {
            assert_eq!(JobStatus::parse(status.as_str()), Some(status));
        }
        assert!(JobStatus::Failed.is_finished());
        assert!(!JobStatus::Leased.is_finished());
        for class in Priority::ALL {
            assert_eq!(Priority::from_i16(class.as_i16()), Some(class));
        }
        assert_eq!(Priority::from_i16(3), None);
        assert!(Priority::Interactive < Priority::Backfill);
    }

    #[test]
    fn backoff_doubles_with_jitter_and_honors_retry_after() {
        assert_eq!(retry_delay(1, None, 0.0), Duration::from_millis(500));
        assert_eq!(retry_delay(1, None, 1.0), Duration::from_secs(1));
        assert_eq!(retry_delay(3, None, 0.0), Duration::from_secs(2));
        assert_eq!(retry_delay(3, None, 0.5), Duration::from_secs(3));
        assert_eq!(retry_delay(100, None, 1.0), BACKOFF_CAP);
        assert_eq!(retry_delay(0, None, f64::NAN), Duration::from_millis(500));
        assert_eq!(
            retry_delay(1, Some(Duration::from_secs(30)), 0.0),
            Duration::from_secs(30)
        );
        assert_eq!(
            retry_delay(1, Some(Duration::from_secs(86_400)), 0.0),
            MAX_RETRY_AFTER
        );
        let jitter = random_jitter();
        assert!((0.0..1.0).contains(&jitter));
    }

    #[test]
    fn job_keys_round_trip_and_hide_their_secret() {
        let job = JobId::new_v7();
        let key = JobKey::generate(job, 3).unwrap();
        let text = key.to_key_string();
        assert!(JobKey::is_tagged(text.expose()));
        let parsed = JobKey::parse_str(text.expose()).unwrap();
        assert_eq!(parsed.job_id(), job);
        assert_eq!(parsed.attempt(), 3);
        assert!(parsed.verify(&key.secret_sha256()));
        let secret = text.expose().rsplit_once("_3_").unwrap().1.to_owned();
        assert!(!format!("{key:?}").contains(&secret));
        let other = JobKey::generate(job, 3).unwrap();
        assert!(!parsed.verify(&other.secret_sha256()));
    }

    #[test]
    fn malformed_job_keys_are_refused() {
        let job = JobId::new_v7().as_uuid().simple().to_string();
        let secret = "A".repeat(43);
        for text in [
            String::new(),
            "orrj_".to_owned(),
            format!("orrj_{job}_1"),
            format!("orrj_{job}_0_{secret}"),
            format!("orrj_{job}_01_{secret}"),
            format!("orrj_{job}_x_{secret}"),
            format!("orrj_{job}_99999999999_{secret}"),
            format!("orrj_{}_1_{secret}", job.to_uppercase()),
            format!("orrj_{job}_1_{}", "A".repeat(42)),
            format!("orr_{job}_1_{secret}"),
        ] {
            assert!(JobKey::parse_str(&text).is_err(), "{text}");
        }
        assert!(JobKey::parse_str(&format!("orrj_{job}_1_{secret}")).is_ok());
    }

    #[test]
    fn grants_name_what_a_job_may_touch() {
        let run = RunId::new_v7();
        let dataset = DatasetId::new_v7();
        let example = ExampleId::new_v7();
        let grants = JobGrants {
            runs: vec![run],
            examples: vec![ExampleGrant {
                dataset_id: dataset,
                example_id: example,
            }],
            feedback_runs: vec![run],
            trace: Some(TraceGrant {
                trace_id: TraceId::new_v7(),
                project: ProjectGrant::Name("evaluators".to_owned()),
                reference_example_id: None,
            }),
            ..JobGrants::default()
        };
        assert!(grants.allows_run(run));
        assert!(!grants.allows_run(RunId::new_v7()));
        assert!(grants.allows_example(dataset, example));
        assert!(!grants.allows_example(DatasetId::new_v7(), example));
        assert!(grants.allows_feedback_on(run));
        assert!(!grants.allows_trace(TraceId::new_v7()));
        let evaluator = EvaluatorId::new_v7();
        assert!(!grants.allows_evaluator(evaluator, 1));
        let with_evaluator = JobGrants {
            evaluator: Some(EvaluatorGrant {
                evaluator_id: evaluator,
                revision: 2,
            }),
            ..grants.clone()
        };
        assert!(with_evaluator.allows_evaluator(evaluator, 2));
        assert!(!with_evaluator.allows_evaluator(evaluator, 1));
        assert_eq!(
            grants.trace_root().map(|r| r.as_uuid()),
            grants.trace.as_ref().map(|t| t.trace_id.as_uuid())
        );
        let json = serde_json::to_value(&grants).unwrap();
        assert_eq!(
            json["trace"]["project"],
            serde_json::json!({"name": "evaluators"})
        );
        assert!(json.get("llm").is_none());
        // A grant without a reference example reads as it did before.
        assert!(json["trace"].get("reference_example_id").is_none());
        let back: JobGrants = serde_json::from_value(json).unwrap();
        assert_eq!(back, grants);
        assert!(serde_json::from_str::<JobGrants>(r#"{"anything": 1}"#).is_err());
        assert_eq!(
            serde_json::from_str::<JobGrants>("{}").unwrap(),
            JobGrants::default()
        );
    }

    #[test]
    fn buckets_refill_lazily_and_go_into_debt() {
        let start = Timestamp::from_micros(0);
        let later = |seconds: i64| Timestamp::from_micros(seconds * 1_000_000);
        // 60 per minute: one per second.
        let mut bucket = TokenBucket {
            capacity: 60.0,
            refill_per_second: 1.0,
            tokens: 60.0,
            updated_at: start,
        };
        assert!(bucket.take(50.0, start).is_ok());
        assert!((bucket.level(start) - 10.0).abs() < 1e-9);
        // 20 more need 10 more tokens: ten seconds.
        assert_eq!(bucket.take(20.0, start), Err(Duration::from_secs(10)));
        assert!(bucket.take(20.0, later(10)).is_ok());
        // A refund never passes the capacity.
        bucket.adjust(1_000.0, later(10));
        assert!((bucket.level(later(10)) - 60.0).abs() < 1e-9);
        // An amount over the capacity waits for a full bucket, then owes.
        assert!(bucket.take(100.0, later(10)).is_ok());
        assert!((bucket.level(later(10)) + 40.0).abs() < 1e-9);
        assert_eq!(bucket.take(1.0, later(10)), Err(Duration::from_secs(41)));
        assert!((bucket.level(later(1_000)) - 60.0).abs() < 1e-9);
    }

    #[test]
    fn rate_limit_keys_name_the_credential_and_model() {
        let credential: CredentialId = "01a17e76-9c64-738e-9cc4-e33934b7a2de".parse().unwrap();
        let requests = RateLimit::requests(credential, 120);
        assert_eq!(
            requests.key,
            "cred:01a17e76-9c64-738e-9cc4-e33934b7a2de:requests"
        );
        assert!((requests.refill_per_second() - 2.0).abs() < 1e-9);
        let tokens = RateLimit::tokens(credential, "openai/gpt-x", 6_000);
        assert_eq!(
            tokens.key,
            "cred:01a17e76-9c64-738e-9cc4-e33934b7a2de:model:openai/gpt-x:tokens"
        );
        assert_eq!(tokens.unit, RateUnit::Tokens);
        assert_eq!(RateUnit::parse("tokens"), Some(RateUnit::Tokens));
        assert_eq!(RateUnit::parse("x"), None);
    }

    #[test]
    fn kinds_classes_and_units_name_themselves() {
        let kind = JobKind::new("judge").unwrap();
        assert_eq!(format!("{kind:?}"), "JobKind(judge)");
        assert_eq!(kind.to_string(), "judge");
        assert_eq!(String::from(kind), "judge");
        assert_eq!(Priority::Interactive.as_str(), "interactive");
        assert_eq!(Priority::Experiment.as_str(), "experiment");
        assert_eq!(Priority::Backfill.as_str(), "backfill");
        assert_eq!(RateUnit::Requests.as_str(), "requests");
        assert_eq!(RateUnit::Tokens.as_str(), "tokens");
        assert_eq!(RateUnit::parse("requests"), Some(RateUnit::Requests));
        assert_eq!(RateUnit::parse("tokens"), Some(RateUnit::Tokens));
        assert_eq!(RateUnit::parse("other"), None);
    }

    #[test]
    fn grants_cover_only_the_runs_and_traces_they_name() {
        let run = RunId::new_v7();
        let trace = TraceId::new_v7();
        let grants = JobGrants {
            traces: vec![trace],
            feedback_runs: vec![run],
            ..JobGrants::default()
        };
        assert!(grants.allows_trace(trace));
        assert!(!grants.allows_trace(TraceId::new_v7()));
        assert!(grants.allows_feedback_on(run));
        assert!(!grants.allows_feedback_on(RunId::new_v7()));
    }

    #[test]
    fn backoff_stops_at_fifteen_minutes() {
        // A high attempt reaches the cap; jitter 0 is half of it.
        assert_eq!(retry_delay(40, None, 0.0), Duration::from_secs(450));
    }

    #[test]
    fn jitter_varies() {
        assert!((0..64).any(|_| random_jitter() > 0.0));
    }

    #[test]
    fn keys_tell_their_tag_and_take_the_largest_attempt() {
        assert!(!JobKey::is_tagged("orr_key"));
        let job = JobId::new_v7();
        let text = format!(
            "orrj_{}_{}_{}",
            job.as_uuid().simple(),
            u32::MAX,
            "A".repeat(43)
        );
        assert_eq!(JobKey::parse_str(&text).unwrap().attempt(), u32::MAX);
        let key = JobKey::generate(job, 1).unwrap();
        assert!(format!("{key:?}").starts_with("JobKey {"));
    }

    #[test]
    fn rate_limits_and_buckets_compute_their_numbers() {
        let limit = RateLimit {
            key: "k".to_owned(),
            unit: RateUnit::Requests,
            per_minute: 120,
        };
        assert!((limit.capacity() - 120.0).abs() < 1e-9);
        let start = Timestamp::from_micros(1_000_000_000_000);
        let mut bucket = TokenBucket {
            capacity: 1_000.0,
            refill_per_second: 2.0,
            tokens: 0.0,
            updated_at: start,
        };
        let later = Timestamp::from_micros(start.as_micros() + 3_000_000);
        assert!((bucket.level(later) - 6.0).abs() < 1e-6);
        // 20 needed, 6 held at `later`: 14 missing at 2 per second.
        assert_eq!(
            bucket.take(20.0, later).unwrap_err(),
            Duration::from_secs(7)
        );
    }
}
