//! The process's own metrics (`docs/architecture.md` section 15).
//!
//! One registry per process, shared by every crate: the HTTP layer, ingest,
//! the trace store's reads and group commit, the raw archive, the blob
//! store, the memory budgets and the Postgres pool record into the typed
//! families of [`metrics()`], and `GET /metrics` renders them with
//! [`encode`] in the OpenMetrics text format, which Prometheus scrapes.
//!
//! **No high-cardinality labels.** Every label takes values from a set
//! fixed by the code: a route template (never a concrete path), an HTTP
//! method and status, a protocol, an operation or table name, an outcome,
//! a reject reason. Workspace, project, run and trace ids never become
//! labels: one tenant would otherwise create series without bound.

use std::sync::LazyLock;
use std::time::Duration;

use prometheus_client::encoding::EncodeLabelSet;
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use prometheus_client::metrics::histogram::{Histogram, exponential_buckets};
use prometheus_client::metrics::info::Info;
use prometheus_client::registry::{Registry, Unit};

/// The content type of [`encode`]'s output.
pub const CONTENT_TYPE: &str = "application/openmetrics-text; version=1.0.0; charset=utf-8";

/// The labels of an HTTP request count.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct HttpLabels {
    /// The method (`GET`, `POST`, ..., `OTHER`).
    pub method: &'static str,
    /// The route template (`/api/v1/runs/{run_id}`), or `unmatched`.
    pub route: String,
    /// The response status code.
    pub status: u16,
}

/// The labels of an HTTP request duration.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct RouteLabels {
    /// The method.
    pub method: &'static str,
    /// The route template, or `unmatched`.
    pub route: String,
}

/// The labels of an ingest request.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct IngestLabels {
    /// The archive protocol name (`langsmith-multipart`, `otlp-grpc`, ...).
    pub protocol: &'static str,
    /// `ok`, or the kind of error that failed the request.
    pub result: &'static str,
}

/// The labels of ingested operations.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct IngestOperationLabels {
    /// The archive protocol name.
    pub protocol: &'static str,
    /// `accepted`, `rejected`, `duplicate` or `deferred`.
    pub result: &'static str,
}

/// A protocol label alone.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct ProtocolLabels {
    /// The archive protocol name.
    pub protocol: &'static str,
}

/// A reject reason label alone.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct ReasonLabels {
    /// The reject reason (`docs/contracts/langsmith-compat.md` section 2.5).
    pub reason: &'static str,
}

/// A memory budget label alone.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct BudgetLabels {
    /// `ingest` (requests in flight) or `read` (run payload reads).
    pub budget: &'static str,
}

/// The labels of a store operation.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct OpOutcomeLabels {
    /// The operation (a `Storage` method, a blob operation).
    pub operation: &'static str,
    /// `ok`, or the kind of error.
    pub outcome: &'static str,
}

/// An operation label alone.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct OpLabels {
    /// The operation.
    pub operation: &'static str,
}

/// An outcome label alone.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct OutcomeLabels {
    /// `ok`, or the kind of error.
    pub outcome: &'static str,
}

/// A connection state label alone.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct StateLabels {
    /// `idle` or `busy`.
    pub state: &'static str,
}

/// A job kind label alone.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct KindLabels {
    /// A known job kind, or `other` (`JobKind::metric_label`).
    pub kind: &'static str,
}

/// The labels of a job outcome.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct JobOutcomeLabels {
    /// A known job kind, or `other`.
    pub kind: &'static str,
    /// `succeeded`, `failed`, `retried` (a retryable failure queued again),
    /// `expired` (a lease the reaper requeued), `requeued` (a lease that
    /// ended because orrery could not answer, which consumes no attempt;
    /// ADR 0039) or `cancelled`.
    pub outcome: &'static str,
}

/// The labels of the queue's depth.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct JobStateLabels {
    /// A known job kind, or `other`.
    pub kind: &'static str,
    /// `queued` or `leased`.
    pub status: &'static str,
}

/// The labels of an outbound LLM call.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct LlmCallLabels {
    /// `proxy` (a leased job's call), `credential_test` or `chat` (a
    /// completion a person asked for).
    pub caller: &'static str,
    /// `ok`, `provider_rate_limited`, `provider_error` (5xx),
    /// `provider_rejected` (other 4xx), `redirected`, `rate_limited` (a
    /// bucket had no room), `credential_unusable`, or the client's error
    /// (`egress_denied`, `connect_failed`, `timeout`, `too_large`,
    /// `protocol_error`, `bad_header`).
    pub outcome: &'static str,
}

/// A caller label alone.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct CallerLabels {
    /// `proxy` or `chat`.
    pub caller: &'static str,
}

/// A rule scan's pass: `fresh`, `settle` or `backfill`.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct PassLabels {
    /// The pass.
    pub pass: &'static str,
}

/// The labels of the build info.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct BuildLabels {
    version: &'static str,
    role: String,
}

type HistogramFamily<L> = Family<L, Histogram, fn() -> Histogram>;

/// Durations from 0.5 ms to about 65 s.
fn seconds() -> Histogram {
    Histogram::new(exponential_buckets(0.000_5, 2.0, 18))
}

/// Sizes from 1 KiB to 1 GiB.
fn bytes() -> Histogram {
    Histogram::new(exponential_buckets(1_024.0, 4.0, 11))
}

/// Counts from 1 to about 1 million.
fn counts() -> Histogram {
    Histogram::new(exponential_buckets(1.0, 4.0, 11))
}

/// Every metric of the process.
pub struct Metrics {
    registry: Registry,
    /// HTTP requests answered, by method, route and status.
    pub http_requests: Family<HttpLabels, Counter>,
    /// HTTP request durations (until the response head), by method and
    /// route.
    pub http_duration: HistogramFamily<RouteLabels>,
    /// HTTP requests in flight.
    pub http_in_flight: Gauge,
    /// Ingest requests, by protocol and result.
    pub ingest_requests: Family<IngestLabels, Counter>,
    /// Raw body bytes of ingest requests, by protocol.
    pub ingest_body_bytes: Family<ProtocolLabels, Counter>,
    /// Ingested operations (runs, spans), by protocol and result.
    pub ingest_operations: Family<IngestOperationLabels, Counter>,
    /// Dropped operations and parts, by reason.
    pub ingest_rejected_operations: Family<ReasonLabels, Counter>,
    /// Feedback entries ingested with runs.
    pub ingest_feedback: Counter,
    /// Deferred updates committed to the default project without a known run.
    pub ingest_unresolved_project: Counter,
    /// Updates waiting for their run's project.
    pub ingest_deferred_updates: Gauge,
    /// Run events whose cost ingest computed from model prices.
    pub ingest_priced_events: Counter,
    /// LangSmith patches whose empty `extra` provided nothing.
    pub ingest_ignored_empty_extras: Counter,
    /// Live OTLP spans that report a token count and reach the last run-type
    /// rule (`chain`): a prompt to look for a missing producer profile, not a
    /// count of lost tokens. No labels: a scope or a producer would be
    /// unbounded.
    pub ingest_unmapped_usage_spans: Counter,
    /// The size of each memory budget.
    pub budget_bytes: Family<BudgetLabels, Gauge>,
    /// Bytes reserved from each memory budget.
    pub budget_reserved_bytes: Family<BudgetLabels, Gauge>,
    /// Requests refused (429) because a budget had no room.
    pub budget_rejections: Family<BudgetLabels, Counter>,
    /// Trace store reads and feedback changes, by operation and outcome.
    pub store_queries: Family<OpOutcomeLabels, Counter>,
    /// Trace store read durations, by operation.
    pub store_query_duration: HistogramFamily<OpLabels>,
    /// Group commits of the trace store writer, by outcome.
    pub writer_groups: Family<OutcomeLabels, Counter>,
    /// Rows per group commit.
    pub writer_group_rows: Histogram,
    /// Estimated bytes per group commit.
    pub writer_group_bytes: Histogram,
    /// Writes (requests) per group commit.
    pub writer_group_writes: Histogram,
    /// Duration of each group commit's inserts, retries included.
    pub writer_group_duration: Histogram,
    /// Retried inserts.
    pub writer_insert_retries: Counter,
    /// Bytes queued and in flight in the trace store writer.
    pub writer_buffered_bytes: Gauge,
    /// Archive segments written, by outcome.
    pub archive_segments: Family<OutcomeLabels, Counter>,
    /// Records per archive group.
    pub archive_group_records: Histogram,
    /// Compressed bytes per archive segment.
    pub archive_segment_bytes: Histogram,
    /// Duration of each archive segment write.
    pub archive_segment_duration: Histogram,
    /// Bytes queued and in flight in the archive writer.
    pub archive_buffered_bytes: Gauge,
    /// Archived records the scrub could not verify and left as they were.
    pub archive_scrub_failed: Counter,
    /// Records rewritten or removed by the scrub.
    pub archive_scrubbed: Counter,
    /// Blob store operations, by operation and outcome.
    pub blob_operations: Family<OpOutcomeLabels, Counter>,
    /// Blob store operation durations, by operation.
    pub blob_duration: HistogramFamily<OpLabels>,
    /// Postgres pool connections, by state.
    pub postgres_connections: Family<StateLabels, Gauge>,
    /// The Postgres pool's size limit.
    pub postgres_max_connections: Gauge,
    /// Duration of each lease transaction (not the long poll's waits).
    pub queue_lease_duration: Histogram,
    /// Jobs leased, by kind.
    pub queue_leased_jobs: Family<KindLabels, Counter>,
    /// Lease requests that returned no job after waiting.
    pub queue_empty_leases: Counter,
    /// Jobs deferred, or LLM calls refused, because a rate-limit bucket
    /// had no room.
    pub queue_rate_limited: Counter,
    /// Orphaned blobs the sweep deleted, by kind (`run_attachment`,
    /// `example`).
    pub blob_orphans_deleted: Family<KindLabels, Counter>,
    /// Ends of leases and user actions, by kind and outcome.
    pub queue_job_outcomes: Family<JobOutcomeLabels, Counter>,
    /// Queued and leased jobs of every workspace, by kind and status
    /// (sampled by the worker role).
    pub queue_jobs: Family<JobStateLabels, Gauge>,
    /// Terminal jobs past the retention horizon still awaiting compaction
    /// after this process's last compactor run (failed and held runs too),
    /// counted up to one million; 0 in a process that does not run it.
    pub queue_compaction_backlog: Gauge,
    /// Jobs the compactor removed (their receipts stay).
    pub queue_jobs_compacted: Counter,
    /// Compactor runs, by outcome (`ok`, `partial`, `error`, `held`).
    pub queue_compaction_runs: Family<OutcomeLabels, Counter>,
    /// When the last `ok` compactor run of this process ended, in Unix
    /// seconds.
    pub queue_compaction_last_success: Gauge,
    /// Outbound LLM calls, by caller and outcome.
    pub llm_calls: Family<LlmCallLabels, Counter>,
    /// Durations of outbound LLM calls that reached the provider, by
    /// caller.
    pub llm_call_duration: HistogramFamily<CallerLabels>,
    /// Whether this process leads the rule scheduler (0 or 1).
    pub rule_scheduler_leader: Gauge,
    /// Experiment runner ticks, by outcome (`ok`, `error`).
    pub experiment_runner_ticks: Family<OutcomeLabels, Counter>,
    /// Durations of experiment runner ticks in seconds.
    pub experiment_runner_tick_duration: Histogram,
    /// Rule scheduler ticks, by outcome (`ok`, `error`).
    pub rule_ticks: Family<OutcomeLabels, Counter>,
    /// Rule scheduler tick durations.
    pub rule_tick_duration: Histogram,
    /// Runs the rule scans read, by pass.
    pub rule_runs_scanned: Family<PassLabels, Counter>,
    /// Jobs the rule scans enqueued, by pass.
    pub rule_jobs_enqueued: Family<PassLabels, Counter>,
    /// How far the most lagging enabled rule's fresh cursor was behind the
    /// present at the last tick, in seconds.
    pub rule_watermark_lag: Gauge,
}

impl std::fmt::Debug for Metrics {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Metrics").finish_non_exhaustive()
    }
}

impl Metrics {
    #[allow(clippy::too_many_lines)]
    fn new() -> Self {
        let mut registry = Registry::with_prefix("orrery");
        let metrics = Self {
            http_requests: Family::default(),
            http_duration: Family::new_with_constructor(seconds),
            http_in_flight: Gauge::default(),
            ingest_requests: Family::default(),
            ingest_body_bytes: Family::default(),
            ingest_operations: Family::default(),
            ingest_rejected_operations: Family::default(),
            ingest_feedback: Counter::default(),
            ingest_unresolved_project: Counter::default(),
            ingest_deferred_updates: Gauge::default(),
            ingest_priced_events: Counter::default(),
            ingest_ignored_empty_extras: Counter::default(),
            ingest_unmapped_usage_spans: Counter::default(),
            budget_bytes: Family::default(),
            budget_reserved_bytes: Family::default(),
            budget_rejections: Family::default(),
            store_queries: Family::default(),
            store_query_duration: Family::new_with_constructor(seconds),
            writer_groups: Family::default(),
            writer_group_rows: counts(),
            writer_group_bytes: bytes(),
            writer_group_writes: counts(),
            writer_group_duration: seconds(),
            writer_insert_retries: Counter::default(),
            writer_buffered_bytes: Gauge::default(),
            archive_segments: Family::default(),
            archive_group_records: counts(),
            archive_segment_bytes: bytes(),
            archive_segment_duration: seconds(),
            archive_buffered_bytes: Gauge::default(),
            archive_scrub_failed: Counter::default(),
            archive_scrubbed: Counter::default(),
            blob_operations: Family::default(),
            blob_duration: Family::new_with_constructor(seconds),
            postgres_connections: Family::default(),
            postgres_max_connections: Gauge::default(),
            queue_lease_duration: seconds(),
            queue_leased_jobs: Family::default(),
            queue_empty_leases: Counter::default(),
            queue_rate_limited: Counter::default(),
            blob_orphans_deleted: Family::default(),
            queue_job_outcomes: Family::default(),
            queue_jobs: Family::default(),
            queue_compaction_backlog: Gauge::default(),
            queue_jobs_compacted: Counter::default(),
            queue_compaction_runs: Family::default(),
            queue_compaction_last_success: Gauge::default(),
            llm_calls: Family::default(),
            llm_call_duration: Family::new_with_constructor(seconds),
            rule_scheduler_leader: Gauge::default(),
            experiment_runner_ticks: Family::default(),
            experiment_runner_tick_duration: seconds(),
            rule_ticks: Family::default(),
            rule_tick_duration: seconds(),
            rule_runs_scanned: Family::default(),
            rule_jobs_enqueued: Family::default(),
            rule_watermark_lag: Gauge::default(),
            registry: Registry::default(),
        };
        registry.register(
            "http_requests",
            "HTTP requests answered",
            metrics.http_requests.clone(),
        );
        registry.register_with_unit(
            "http_request_duration",
            "HTTP request durations until the response head",
            Unit::Seconds,
            metrics.http_duration.clone(),
        );
        registry.register(
            "http_requests_in_flight",
            "HTTP requests in flight",
            metrics.http_in_flight.clone(),
        );
        registry.register(
            "ingest_requests",
            "Ingest requests by protocol and result",
            metrics.ingest_requests.clone(),
        );
        registry.register_with_unit(
            "ingest_body",
            "Raw body bytes of ingest requests",
            Unit::Bytes,
            metrics.ingest_body_bytes.clone(),
        );
        registry.register(
            "ingest_operations",
            "Ingested operations (runs, spans) by protocol and result",
            metrics.ingest_operations.clone(),
        );
        registry.register(
            "archive_scrub_failed",
            "Archived records the scrub could not verify and left as they were",
            metrics.archive_scrub_failed.clone(),
        );
        registry.register(
            "archive_scrubbed",
            "Archived records rewritten or removed by the scrub",
            metrics.archive_scrubbed.clone(),
        );
        registry.register(
            "ingest_rejected_operations",
            "Dropped operations and parts by reason",
            metrics.ingest_rejected_operations.clone(),
        );
        registry.register(
            "ingest_feedback",
            "Feedback entries ingested with runs",
            metrics.ingest_feedback.clone(),
        );
        registry.register(
            "ingest_unresolved_project",
            "Deferred updates committed to the default project without a known run",
            metrics.ingest_unresolved_project.clone(),
        );
        registry.register(
            "ingest_deferred_updates",
            "Updates waiting for their run's project",
            metrics.ingest_deferred_updates.clone(),
        );
        registry.register(
            "ingest_priced_events",
            "Run events whose cost ingest computed from model prices",
            metrics.ingest_priced_events.clone(),
        );
        registry.register(
            "ingest_ignored_empty_extras",
            "LangSmith patches whose empty extra provided nothing",
            metrics.ingest_ignored_empty_extras.clone(),
        );
        registry.register(
            "ingest_unmapped_usage_spans",
            "Live OTLP spans that report a token count and reach the chain default",
            metrics.ingest_unmapped_usage_spans.clone(),
        );
        registry.register_with_unit(
            "memory_budget",
            "Size of each memory budget",
            Unit::Bytes,
            metrics.budget_bytes.clone(),
        );
        registry.register_with_unit(
            "memory_budget_reserved",
            "Bytes reserved from each memory budget",
            Unit::Bytes,
            metrics.budget_reserved_bytes.clone(),
        );
        registry.register(
            "memory_budget_rejections",
            "Requests refused because a memory budget had no room",
            metrics.budget_rejections.clone(),
        );
        registry.register(
            "store_queries",
            "Trace store reads and feedback changes by operation and outcome",
            metrics.store_queries.clone(),
        );
        registry.register_with_unit(
            "store_query_duration",
            "Trace store read durations by operation",
            Unit::Seconds,
            metrics.store_query_duration.clone(),
        );
        registry.register(
            "writer_groups",
            "Group commits of the trace store writer by outcome",
            metrics.writer_groups.clone(),
        );
        registry.register(
            "writer_group_rows",
            "Rows per group commit",
            metrics.writer_group_rows.clone(),
        );
        registry.register_with_unit(
            "writer_group",
            "Estimated bytes per group commit",
            Unit::Bytes,
            metrics.writer_group_bytes.clone(),
        );
        registry.register(
            "writer_group_writes",
            "Writes per group commit",
            metrics.writer_group_writes.clone(),
        );
        registry.register_with_unit(
            "writer_group_duration",
            "Duration of each group commit's inserts, retries included",
            Unit::Seconds,
            metrics.writer_group_duration.clone(),
        );
        registry.register(
            "writer_insert_retries",
            "Retried trace store inserts",
            metrics.writer_insert_retries.clone(),
        );
        registry.register_with_unit(
            "writer_buffered",
            "Bytes queued and in flight in the trace store writer",
            Unit::Bytes,
            metrics.writer_buffered_bytes.clone(),
        );
        registry.register(
            "archive_segments",
            "Archive segments written by outcome",
            metrics.archive_segments.clone(),
        );
        registry.register(
            "archive_group_records",
            "Records per archive group",
            metrics.archive_group_records.clone(),
        );
        registry.register_with_unit(
            "archive_segment",
            "Compressed bytes per archive segment",
            Unit::Bytes,
            metrics.archive_segment_bytes.clone(),
        );
        registry.register_with_unit(
            "archive_segment_duration",
            "Duration of each archive segment write",
            Unit::Seconds,
            metrics.archive_segment_duration.clone(),
        );
        registry.register_with_unit(
            "archive_buffered",
            "Bytes queued and in flight in the archive writer",
            Unit::Bytes,
            metrics.archive_buffered_bytes.clone(),
        );
        registry.register(
            "blob_operations",
            "Blob store operations by operation and outcome",
            metrics.blob_operations.clone(),
        );
        registry.register_with_unit(
            "blob_operation_duration",
            "Blob store operation durations by operation",
            Unit::Seconds,
            metrics.blob_duration.clone(),
        );
        registry.register(
            "postgres_pool_connections",
            "Postgres pool connections by state",
            metrics.postgres_connections.clone(),
        );
        registry.register(
            "postgres_pool_max_connections",
            "The Postgres pool's size limit",
            metrics.postgres_max_connections.clone(),
        );
        registry.register_with_unit(
            "queue_lease_duration",
            "Duration of each lease transaction",
            Unit::Seconds,
            metrics.queue_lease_duration.clone(),
        );
        registry.register(
            "queue_leased_jobs",
            "Jobs leased by kind",
            metrics.queue_leased_jobs.clone(),
        );
        registry.register(
            "queue_empty_leases",
            "Lease requests that returned no job after waiting",
            metrics.queue_empty_leases.clone(),
        );
        registry.register(
            "queue_rate_limited",
            "Jobs deferred or LLM calls refused by a rate-limit bucket",
            metrics.queue_rate_limited.clone(),
        );
        registry.register(
            "blob_orphans_deleted",
            "Orphaned blobs (from crashed writes) the sweep deleted, by kind",
            metrics.blob_orphans_deleted.clone(),
        );
        registry.register(
            "queue_job_outcomes",
            "Ends of leases and user actions by kind and outcome",
            metrics.queue_job_outcomes.clone(),
        );
        registry.register(
            "queue_compaction_backlog",
            "Terminal jobs past the retention horizon awaiting compaction, up to one million",
            metrics.queue_compaction_backlog.clone(),
        );
        registry.register(
            "queue_jobs_compacted",
            "Terminal jobs the compactor removed",
            metrics.queue_jobs_compacted.clone(),
        );
        registry.register(
            "queue_compaction_runs",
            "Compactor runs by outcome",
            metrics.queue_compaction_runs.clone(),
        );
        registry.register_with_unit(
            "queue_compaction_last_success_timestamp",
            "When the last ok compactor run of this process ended, in Unix time",
            Unit::Seconds,
            metrics.queue_compaction_last_success.clone(),
        );
        registry.register(
            "queue_jobs",
            "Queued and leased jobs by kind and status",
            metrics.queue_jobs.clone(),
        );
        registry.register(
            "llm_calls",
            "Outbound LLM calls by caller and outcome",
            metrics.llm_calls.clone(),
        );
        registry.register_with_unit(
            "llm_call_duration",
            "Durations of outbound LLM calls that reached the provider",
            Unit::Seconds,
            metrics.llm_call_duration.clone(),
        );
        registry.register(
            "experiment_runner_ticks",
            "Experiment runner ticks by outcome",
            metrics.experiment_runner_ticks.clone(),
        );
        registry.register(
            "experiment_runner_tick_duration_seconds",
            "Experiment runner tick durations",
            metrics.experiment_runner_tick_duration.clone(),
        );
        registry.register(
            "rule_scheduler_leader",
            "Whether this process leads the rule scheduler",
            metrics.rule_scheduler_leader.clone(),
        );
        registry.register(
            "rule_ticks",
            "Rule scheduler ticks by outcome",
            metrics.rule_ticks.clone(),
        );
        registry.register_with_unit(
            "rule_tick_duration",
            "Durations of rule scheduler ticks",
            Unit::Seconds,
            metrics.rule_tick_duration.clone(),
        );
        registry.register(
            "rule_runs_scanned",
            "Runs the rule scans read, by pass",
            metrics.rule_runs_scanned.clone(),
        );
        registry.register(
            "rule_jobs_enqueued",
            "Jobs the rule scans enqueued, by pass",
            metrics.rule_jobs_enqueued.clone(),
        );
        registry.register_with_unit(
            "rule_watermark_lag",
            "How far the most lagging rule's fresh cursor was behind at the last tick",
            Unit::Seconds,
            metrics.rule_watermark_lag.clone(),
        );
        Self {
            registry,
            ..metrics
        }
    }

    /// Records one operation of a store: its outcome and duration.
    pub fn store_query(&self, operation: &'static str, outcome: &'static str, elapsed: Duration) {
        self.store_queries
            .get_or_create(&OpOutcomeLabels { operation, outcome })
            .inc();
        self.store_query_duration
            .get_or_create(&OpLabels { operation })
            .observe(elapsed.as_secs_f64());
    }

    /// Records one blob store operation: its outcome and duration.
    pub fn blob_operation(
        &self,
        operation: &'static str,
        outcome: &'static str,
        elapsed: Duration,
    ) {
        self.blob_operations
            .get_or_create(&OpOutcomeLabels { operation, outcome })
            .inc();
        self.blob_duration
            .get_or_create(&OpLabels { operation })
            .observe(elapsed.as_secs_f64());
    }
}

static METRICS: LazyLock<Metrics> = LazyLock::new(Metrics::new);

/// The metrics of the process.
pub fn metrics() -> &'static Metrics {
    &METRICS
}

/// Registers the build info (`orrery_build_info{version, role} 1`); call it
/// once at startup.
pub fn register_build_info(version: &'static str, role: &str) {
    // The registry is built once; the info is a separate registry rendered
    // after it.
    let _ = BUILD_INFO.set(BuildLabels {
        version,
        role: role.to_owned(),
    });
}

static BUILD_INFO: std::sync::OnceLock<BuildLabels> = std::sync::OnceLock::new();

/// Converts a byte or item count to a gauge value.
pub fn gauge_value(n: usize) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// The metrics of the process in the OpenMetrics text format.
pub fn encode() -> String {
    let mut out = String::new();
    let mut registry = Registry::with_prefix("orrery");
    if let Some(labels) = BUILD_INFO.get() {
        registry.register(
            "build",
            "The version and role of the process",
            Info::new(labels.clone()),
        );
    }
    // Writing to a String cannot fail; the registries hold no foreign
    // values whose encoding could.
    let _ = prometheus_client::encoding::text::encode_registry(&mut out, &METRICS.registry);
    let _ = prometheus_client::encoding::text::encode_registry(&mut out, &registry);
    let _ = prometheus_client::encoding::text::encode_eof(&mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The names this file registers: the first string literal after each
    /// `register(` or `register_with_unit(` call.
    fn registered_names() -> Vec<String> {
        let source = include_str!("metrics.rs");
        let mut names = Vec::new();
        for call in ["registry.register(", "registry.register_with_unit("] {
            for (at, _) in source.match_indices(call) {
                let rest = source
                    .get(at + call.len()..)
                    .unwrap_or_default()
                    .trim_start();
                let Some(literal) = rest.strip_prefix('"') else {
                    continue;
                };
                let name = literal.split('"').next().unwrap_or_default();
                if !name.is_empty() && name.chars().all(|c| c.is_ascii_lowercase() || c == '_') {
                    names.push(name.to_owned());
                }
            }
        }
        names
    }

    #[test]
    fn architecture_section_15_lists_every_family() {
        let doc = include_str!("../../../docs/architecture.md");
        let names = registered_names();
        assert!(names.len() >= 40, "{names:?}");
        for name in names {
            assert!(
                doc.contains(&format!("`{name}")),
                "docs/architecture.md section 15 does not list {name}"
            );
        }
    }

    #[test]
    fn metrics_render_in_the_openmetrics_text_format() {
        register_build_info("0.0.0-test", "all");
        let m = metrics();
        m.http_requests
            .get_or_create(&HttpLabels {
                method: "GET",
                route: "/api/v1/runs/{run_id}".to_owned(),
                status: 200,
            })
            .inc();
        m.store_query("query_runs", "ok", Duration::from_millis(3));
        m.blob_operation("put", "ok", Duration::from_millis(1));
        m.budget_bytes
            .get_or_create(&BudgetLabels { budget: "ingest" })
            .set(gauge_value(1 << 30));
        let text = encode();
        assert!(
            text.contains(
                r#"orrery_http_requests_total{method="GET",route="/api/v1/runs/{run_id}",status="200"} 1"#
            ),
            "{text}"
        );
        assert!(text.contains("# TYPE orrery_store_query_duration_seconds histogram"));
        assert!(
            text.contains(r#"orrery_store_queries_total{operation="query_runs",outcome="ok"}"#)
        );
        assert!(text.contains(r#"orrery_memory_budget_bytes{budget="ingest"} 1073741824"#));
        assert!(text.contains(r#"orrery_build_info{version="0.0.0-test",role="all"} 1"#));
        assert!(text.ends_with("# EOF\n"), "{text}");
        assert_eq!(text.matches("# EOF").count(), 1);
    }

    #[test]
    fn gauge_values_saturate() {
        assert_eq!(gauge_value(3), 3);
        assert_eq!(gauge_value(usize::MAX), i64::MAX);
    }

    #[test]
    fn blob_operations_are_counted_and_the_registry_prints_its_type() {
        let m = metrics();
        assert!(format!("{m:?}").starts_with("Metrics"));
        m.blob_operation("workspace_mutation_op", "ok", Duration::from_millis(1));
        let text = encode();
        assert!(
            text.contains(r#"operation="workspace_mutation_op",outcome="ok"} 1"#),
            "{text}"
        );
    }
}
