//! The ClickHouse implementation of the storage layer.
//!
//! Every ClickHouse statement of orrery lives under this module (and in
//! `crate::migrations`). Reads use server-side query parameters
//! (`{name:Type}`), never values spliced into SQL, and are always scoped by
//! `workspace_id` through the parameterized views or the sort-key prefix.

mod cursor;
mod experiments;
#[cfg(test)]
mod fake_store;
mod feedback;
#[cfg(feature = "fuzzing")]
pub mod fuzzing;
mod quantiles;
mod query;
mod read_rows;
mod rollup;
mod rows;
mod runs;
mod sql;
mod stats;
mod threads;
mod trace;
mod trace_delete;
mod traces;
mod writer;

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use clickhouse::Client;
use std::collections::HashMap;

use orrery_core::experiment::{
    ComparisonPage, ComparisonQuery, ExperimentAggregates, ExperimentsQuery,
};
use orrery_core::feedback::{
    Feedback, FeedbackChange, FeedbackQuery, FeedbackStamp, FeedbackStats, FeedbackUpdate,
    NewFeedback, ProjectFeedbackStats,
};
use orrery_core::ids::{FeedbackId, ProjectId, RunId, TraceId, WorkspaceScope};
use orrery_core::metrics::metrics;
use orrery_core::page::Page;
use orrery_core::query::{ChangedRunsQuery, RunPage, RunQuery, TimeRange};
use orrery_core::run::{RunDetail, RunSummary};
use orrery_core::secret::SecretString;
use orrery_core::seq::SeqClock;
use orrery_core::stats::{ProjectStats, RootlessCounts, StatsBucket, StatsQuery};
use orrery_core::thread::{ThreadDetail, ThreadPage, ThreadQuery, ThreadTurnsQuery};
use orrery_core::time::Timestamp;
use orrery_core::trace::{TraceFacts, TracePage, TraceQuery, TraceTree};

use self::writer::EventWriter;
pub use self::writer::WriterConfig;
use crate::error::StorageError;
use crate::migrations::{self, MigrationError, MigrationReport};
use crate::storage::{
    FeedbackWrite, MAX_RUN_LOOKUP, RunKey, RunLocation, SettledOrphan, Storage, StoredIdentity,
    WriteBatch,
};

/// How to reach ClickHouse.
#[derive(Clone, Debug)]
pub struct ClickHouseConfig {
    /// HTTP(S) endpoint, for example `http://127.0.0.1:18123`.
    pub url: String,
    /// User name.
    pub user: String,
    /// Password.
    pub password: SecretString,
    /// The database holding orrery's tables (created by [`migrate`]).
    ///
    /// [`migrate`]: ClickHouseStorage::migrate
    pub database: String,
    /// Server-side limit on the execution time of one query
    /// (`max_execution_time`).
    pub query_timeout: Duration,
    /// Limits on reads.
    pub reads: ReadLimits,
    /// The group-commit writer.
    pub writer: WriterConfig,
}

/// Limits on the reads of one process, so that heavy reads (merging every
/// run of a long range) fail or wait instead of taking the ClickHouse
/// server's memory from every tenant's reads and inserts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadLimits {
    /// Client deadline for a read of a few runs or of a page, including
    /// queueing and all backend calls. Independent of the server execution
    /// limit; a paused server cannot enforce its own query timeout.
    pub deadline: Duration,
    /// Client deadline for an aggregate over a whole range (statistics,
    /// totals, experiment aggregates, rule scans). Their cost grows with
    /// the range, and they run again unchanged on a retry, so a deadline
    /// they can only exceed would fail them forever on a large project; a
    /// store that says nothing at all still fails them sooner, after a
    /// liveness check's silence: about 30 s with the default limits.
    pub aggregate_deadline: Duration,
    /// The most memory one query may use (`max_memory_usage`); grouping
    /// spills to disk past half of it (`max_bytes_before_external_group_by`)
    /// before the query fails.
    pub max_query_memory: u64,
    /// Heavy reads running at once; more wait for a turn: run queries
    /// (the runs table, full-text search, LangSmith's `/runs/query`),
    /// changed runs (rule ticks), project statistics, totals and feedback
    /// statistics, threads, and experiment aggregates and comparisons:
    /// every read that merges or scans a time range rather than a few
    /// runs by id.
    pub heavy_concurrency: usize,
    /// Heavy reads that may wait for a turn; one more is refused at once
    /// as unavailable (503 with `Retry-After`) instead of queueing behind
    /// work it cannot overtake (ADR 0040).
    pub heavy_queue: usize,
    /// ClickHouse threads one heavy read may use (`max_threads`), so the
    /// heavy reads of a process leave the server's cores to inserts and
    /// small reads (ADR 0040). 0 sizes them from the server: the heavy
    /// reads of a process take at most half its cores together, which may
    /// leave fewer turns than `heavy_concurrency` (one on two cores).
    pub heavy_threads: u64,
    /// The ClickHouse `priority` of heavy reads (a larger number is a
    /// lower priority) when above 1: every other query of the process,
    /// inserts included, then runs at priority 1, and ClickHouse pauses a
    /// heavy read while one of them runs (ADR 0040). 0 or 1 sets none.
    pub heavy_priority: u64,
    /// How long a rootless trace must have received nothing before a
    /// root-only listing lists its runs whose parent is not stored, marked
    /// `parent_missing` (ADR 0041).
    pub parent_settle: Duration,
    /// The most stored rows of runs that an experiment read merges with
    /// `FINAL`, which is two to three times faster than grouping but
    /// holds every finalized state of the range at once (about 2.5 KiB a
    /// row for the aggregates); larger reads group in key order, a few
    /// runs at a time.
    pub final_merge_rows: u64,
}

impl Default for ReadLimits {
    fn default() -> Self {
        Self {
            deadline: Duration::from_secs(3),
            aggregate_deadline: Duration::from_secs(36),
            max_query_memory: 4 * 1024 * 1024 * 1024,
            heavy_concurrency: 4,
            heavy_queue: 64,
            heavy_threads: 0,
            heavy_priority: 8,
            parent_settle: orrery_core::rule::SETTLE_HORIZON,
            final_merge_rows: 300_000,
        }
    }
}

impl ClickHouseConfig {
    /// The local development defaults of `deploy/.env.example`.
    pub fn local() -> Self {
        Self {
            url: "http://127.0.0.1:18123".to_owned(),
            user: "orrery".to_owned(),
            password: SecretString::new("orrery-dev".to_owned()),
            database: "orrery".to_owned(),
            reads: ReadLimits::default(),
            query_timeout: Duration::from_secs(30),
            writer: WriterConfig::default(),
        }
    }
}

/// Trace storage on ClickHouse.
///
/// Cheap to clone: clones share the connection pool, the writer and the
/// sequence clock.
#[derive(Clone)]
pub struct ClickHouseStorage {
    /// Client bound to the orrery database for reads: read-only, so
    /// ClickHouse cancels a query whose connection closes
    /// (`cancel_http_readonly_queries_on_client_close` needs that), with the
    /// execution limit of the reads this handle runs.
    client: Client,
    /// Client bound to the orrery database for inserts and migrations.
    writes: Client,
    config: Arc<ClickHouseConfig>,
    writer: Arc<EventWriter>,
    seq: Arc<SeqClock>,
    /// Turns of heavy reads ([`ReadLimits::heavy_concurrency`]).
    heavy: Arc<tokio::sync::Semaphore>,
    /// Heavy reads waiting for a turn ([`ReadLimits::heavy_queue`]).
    heavy_waiting: Arc<std::sync::atomic::AtomicUsize>,
    /// The `max_threads` of a heavy read, once sized
    /// ([`ReadLimits::heavy_threads`]).
    heavy_sized: Arc<tokio::sync::OnceCell<u64>>,
}

impl std::fmt::Debug for ClickHouseStorage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClickHouseStorage")
            .field("url", &self.config.url)
            .field("database", &self.config.database)
            .finish_non_exhaustive()
    }
}

impl ClickHouseStorage {
    #[cfg(feature = "testing")]
    pub(crate) async fn hold_writer_budget(
        &self,
    ) -> Result<tokio::sync::OwnedSemaphorePermit, StorageError> {
        self.writer.hold_budget().await
    }

    /// A storage handle for `config`, with its writer running on the
    /// current Tokio runtime. Connections are opened lazily (and pooled),
    /// so this does not contact the server; see
    /// [`ClickHouseStorage::ping`]. Call [`Storage::shutdown`] before the
    /// runtime stops, or buffered writes are lost.
    pub fn new(config: ClickHouseConfig) -> Result<Self, StorageError> {
        migrations::validate_database_name(&config.database).map_err(|_| {
            StorageError::Invalid(orrery_core::error::ValidationError::new(
                "database",
                "must be ASCII letters, digits and underscores",
            ))
        })?;
        if tokio::runtime::Handle::try_current().is_err() {
            return Err(StorageError::Invalid(
                orrery_core::error::ValidationError::new(
                    "runtime",
                    "ClickHouseStorage needs a Tokio runtime",
                ),
            ));
        }
        let mut inserts = base_client(&config).with_database(config.database.clone());
        if config.reads.heavy_priority > 1 {
            inserts = inserts.with_setting("priority", "1");
        }
        let writer = EventWriter::start(inserts.clone(), config.writer.clone());
        let client = inserts
            .clone()
            .with_setting("readonly", "2")
            .with_setting("cancel_http_readonly_queries_on_client_close", "1")
            .with_setting(
                "max_execution_time",
                seconds(server_limit(
                    config.reads.deadline.min(execution_limit(&config)),
                    config.query_timeout,
                )),
            );
        Ok(Self {
            client,
            writes: inserts,
            heavy: Arc::new(tokio::sync::Semaphore::new(
                config.reads.heavy_concurrency.max(1),
            )),
            heavy_waiting: Arc::default(),
            heavy_sized: Arc::default(),
            config: Arc::new(config),
            writer: Arc::new(writer),
            seq: Arc::new(SeqClock::new()),
        })
    }

    /// The configuration this handle was built from.
    pub fn config(&self) -> &ClickHouseConfig {
        &self.config
    }

    /// Takes a turn of the heavy reads and holds it until the permit is
    /// dropped, so a test can show which reads wait for one.
    #[doc(hidden)]
    pub async fn hold_heavy_turn(&self) -> Option<tokio::sync::OwnedSemaphorePermit> {
        Arc::clone(&self.heavy).acquire_owned().await.ok()
    }

    /// A handle whose reads the server stops after `limit`.
    fn limited(&self, limit: Duration) -> Self {
        let mut handle = self.clone();
        handle.client = self
            .client
            .clone()
            .with_setting("max_execution_time", seconds(limit));
        handle
    }

    /// Runs a heavy read when it gets a turn, within the deadline of
    /// `class` (the wait for a turn included). The turn is the process's
    /// bound on heavy queries in ClickHouse, so it must last as long as the
    /// query: the server is told to stop the read before the client stops
    /// waiting, and a read given up on keeps its turn while the server
    /// notices the closed connection. An aggregate fails sooner when the
    /// store stops answering altogether ([`Self::stalled`]).
    async fn heavy<T, F, Fut>(
        &self,
        operation: &'static str,
        class: HeavyRead,
        read: F,
    ) -> Result<T, StorageError>
    where
        F: FnOnce(Self) -> Fut,
        Fut: std::future::Future<Output = Result<T, StorageError>>,
    {
        let limit = match class {
            HeavyRead::Page => self.config.reads.deadline,
            HeavyRead::Aggregate => self.config.reads.aggregate_deadline,
        }
        .min(execution_limit(&self.config));
        let started = std::time::Instant::now();
        let result = async {
            let turn = match Arc::clone(&self.heavy).try_acquire_owned() {
                Ok(turn) => turn,
                Err(tokio::sync::TryAcquireError::Closed) => {
                    return Err(StorageError::ShuttingDown);
                }
                Err(tokio::sync::TryAcquireError::NoPermits) => {
                    let Some(_queued) =
                        Queued::enter(&self.heavy_waiting, self.config.reads.heavy_queue)
                    else {
                        return Err(heavy_reads_busy());
                    };
                    tokio::time::timeout(limit, Arc::clone(&self.heavy).acquire_owned())
                        .await
                        .map_err(|_| no_answer(limit))?
                        .map_err(|_| StorageError::ShuttingDown)?
                }
            };
            // Sizing may publish a new share while this read waits for a turn.
            let threads = self.heavy_threads();
            let left = limit.saturating_sub(started.elapsed());
            let mut store = self.limited(server_limit(left, self.config.query_timeout));
            if threads > 0 {
                store.client = store
                    .client
                    .with_setting("max_threads", threads.to_string());
            }
            if self.config.reads.heavy_priority > 1 {
                store.client = store
                    .client
                    .with_setting("priority", self.config.reads.heavy_priority.to_string());
            }
            let read = read(store);
            let answered = tokio::select! {
                answered = tokio::time::timeout(left, read) => answered.ok(),
                () = self.stalled(class) => None,
            };
            answered.unwrap_or_else(|| {
                tokio::spawn(async move {
                    tokio::time::sleep(CANCELLATION_GRACE).await;
                    drop(turn);
                });
                Err(no_answer(limit))
            })
        }
        .await;
        record(operation, &result, started);
        result
    }

    /// The `max_threads` of a heavy read: the configured one, else the
    /// share [`ClickHouseStorage::size_heavy_reads`] found, else 0 (the
    /// server's default) until it ran.
    fn heavy_threads(&self) -> u64 {
        match self.config.reads.heavy_threads {
            0 => self.heavy_sized.get().copied().unwrap_or(0),
            configured => configured,
        }
    }

    /// Sizes heavy reads to the server once, unless a thread count is
    /// configured ([`ReadLimits::heavy_threads`]): half its cores (its
    /// `max_threads` default, cgroup limits included) across the heavy
    /// reads of this process, giving up the turns the half cannot cover and
    /// keeping at least one. Returns the threads of a heavy read. The
    /// server calls it as it starts, again until it succeeds. It waits for
    /// excess turns already in use before publishing its result; reads use
    /// their ordinary permit queue and deadline without awaiting sizing.
    pub async fn size_heavy_reads(&self) -> Result<u64, StorageError> {
        if self.config.reads.heavy_threads > 0 {
            return Ok(self.config.reads.heavy_threads);
        }
        let sized = self
            .heavy_sized
            .get_or_try_init(|| async {
                let cores: u64 = self
                    .client
                    .query("SELECT toUInt64(getSetting('max_threads'))")
                    .fetch_one()
                    .await
                    .map_err(|e| classify(&e))?;
                self.finish_heavy_sizing(cores).await
            })
            .await?;
        Ok(*sized)
    }

    /// Completes sizing before the cached thread count is published.
    async fn finish_heavy_sizing(&self, cores: u64) -> Result<u64, StorageError> {
        let wanted = self.config.reads.heavy_concurrency.max(1);
        let (turns, threads) = heavy_share(cores, wanted);
        let excess = u32::try_from(wanted - turns).map_err(|_| {
            StorageError::Invalid(orrery_core::error::ValidationError::new(
                "heavy_concurrency",
                "too many excess turns to retire",
            ))
        })?;
        if excess > 0 {
            // Reserve the entire reduction, including turns still in use.
            // Cancellation while waiting returns every reserved permit.
            Arc::clone(&self.heavy)
                .acquire_many_owned(excess)
                .await
                .map_err(|_| StorageError::ShuttingDown)?
                .forget();
        }
        tracing::info!(
            cores,
            turns,
            threads,
            "heavy reads sized to the ClickHouse server"
        );
        Ok(threads)
    }

    /// Ends when the store stops answering during an aggregate: its deadline
    /// is for slow work, not for a store that takes no calls. A page's
    /// deadline ends it sooner than any silence would.
    async fn stalled(&self, class: HeavyRead) {
        if class == HeavyRead::Page {
            return std::future::pending().await;
        }
        let period = self.liveness_period();
        watch_liveness(period, liveness_silence(period), || async {
            is_answer(&self.liveness_check().await)
        })
        .await;
    }

    /// How long an aggregate waits between liveness checks.
    fn liveness_period(&self) -> Duration {
        self.config.reads.deadline.max(MIN_LIVENESS_PERIOD)
    }

    /// One liveness check of an aggregate, under the server limit of a read:
    /// a check the server stops has still heard from it ([`is_answer`]).
    async fn liveness_check(&self) -> Result<u8, clickhouse::error::Error> {
        self.client.query("SELECT 1").fetch_one::<u8>().await
    }

    /// Runs a read within both the explicit client deadline and the
    /// server execution limit plus 20 %. The entire operation is timed,
    /// including waiting for a heavy-read permit.
    fn bounded<T>(
        &self,
        operation: &'static str,
        read: impl std::future::Future<Output = Result<T, StorageError>>,
    ) -> impl std::future::Future<Output = Result<T, StorageError>> {
        self.timed(
            operation,
            self.config
                .reads
                .deadline
                .min(execution_limit(&self.config)),
            read,
        )
    }

    /// Feedback mutations, and the reads that prepare them, have the
    /// server execution limit plus 20 %. Like a write, they are not user
    /// reads: failing one fails a write that may be healthy.
    async fn mutation<T, F, Fut>(
        &self,
        operation: &'static str,
        write: F,
    ) -> Result<T, StorageError>
    where
        F: FnOnce(Self) -> Fut,
        Fut: std::future::Future<Output = Result<T, StorageError>>,
    {
        let store = self.limited(self.config.query_timeout);
        self.timed(operation, execution_limit(&self.config), write(store))
            .await
    }

    async fn timed<T>(
        &self,
        operation: &'static str,
        limit: Duration,
        read: impl std::future::Future<Output = Result<T, StorageError>>,
    ) -> Result<T, StorageError> {
        let started = std::time::Instant::now();
        let result = tokio::time::timeout(limit, read)
            .await
            .unwrap_or_else(|_| Err(no_answer(limit)));
        record(operation, &result, started);
        result
    }

    /// Inserts `batch` with its own synchronous `INSERT` statements
    /// (retried like the writer's), bypassing the group-commit writer;
    /// with `async_insert`, as ClickHouse asynchronous inserts that wait
    /// for the server's flush. For the writer benchmark, which compares
    /// the strategies; services write through [`Storage::write`].
    #[doc(hidden)]
    pub async fn insert_unbatched(
        &self,
        batch: &WriteBatch,
        async_insert: bool,
    ) -> Result<(), StorageError> {
        batch.check_scope()?;
        let client = if async_insert {
            self.writes
                .clone()
                .with_setting("async_insert", "1")
                .with_setting("wait_for_async_insert", "1")
        } else {
            self.writes.clone()
        };
        writer::insert_with_retries(&client, &self.config.writer, &[batch]).await
    }

    /// Whether the trace store holds any event of the workspace (`orrery
    /// replay` refuses to replay into tables that do).
    pub async fn holds_events(&self, scope: &WorkspaceScope) -> Result<bool, StorageError> {
        let found: Option<u8> = self
            .client
            .query("SELECT 1 FROM run_events WHERE workspace_id = ? LIMIT 1")
            .bind(scope.workspace_id().as_uuid())
            .fetch_optional()
            .await
            .map_err(|e| classify(&e))?;
        Ok(found.is_some())
    }

    /// Creates the database if needed and applies every pending schema
    /// migration (`crates/orrery-storage/migrations/`).
    pub async fn migrate(&self) -> Result<MigrationReport, MigrationError> {
        let admin = admin_client(&self.config);
        migrations::create_database(&admin, &self.config.database).await?;
        let report = migrations::migrate(&self.writes).await?;
        // Inserts cache table metadata for row validation; the schema may
        // have changed.
        self.writes.clear_cached_metadata().await;
        Ok(report)
    }
}

#[async_trait]
impl Storage for ClickHouseStorage {
    fn seq_clock(&self) -> &SeqClock {
        &self.seq
    }

    async fn write(&self, batch: WriteBatch) -> Result<(), StorageError> {
        self.writer.write(batch).await
    }

    async fn try_write(&self, batch: WriteBatch) -> Result<(), StorageError> {
        self.writer.try_write(batch).await
    }

    async fn get_run(
        &self,
        scope: &WorkspaceScope,
        run_id: RunId,
        trace_id: Option<TraceId>,
    ) -> Result<Option<RunDetail>, StorageError> {
        self.bounded("get_run", self.read_run(scope, run_id, trace_id))
            .await
    }

    async fn attachment_by_blob_key(
        &self,
        scope: &WorkspaceScope,
        run_id: RunId,
        key: &str,
    ) -> Result<Option<orrery_core::run::Attachment>, StorageError> {
        self.bounded(
            "attachment_by_blob_key",
            self.read_attachment_by_blob_key(scope, run_id, key),
        )
        .await
    }

    async fn get_runs(
        &self,
        scope: &WorkspaceScope,
        runs: &[RunKey],
    ) -> Result<Vec<RunDetail>, StorageError> {
        self.bounded("get_runs", self.read_runs(scope, runs)).await
    }

    async fn query_runs(
        &self,
        scope: &WorkspaceScope,
        query: &RunQuery,
    ) -> Result<RunPage, StorageError> {
        self.heavy("query_runs", HeavyRead::Page, |store| async move {
            store.query_runs_page(scope, query).await
        })
        .await
    }

    async fn changed_runs(
        &self,
        scope: &WorkspaceScope,
        query: &ChangedRunsQuery,
    ) -> Result<Vec<RunSummary>, StorageError> {
        self.heavy("changed_runs", HeavyRead::Aggregate, |store| async move {
            store.query_changed_runs(scope, query).await
        })
        .await
    }

    async fn settled_orphans(
        &self,
        scope: &WorkspaceScope,
        query: &ChangedRunsQuery,
    ) -> Result<Vec<SettledOrphan>, StorageError> {
        self.heavy(
            "settled_orphans",
            HeavyRead::Aggregate,
            |store| async move { store.query_settled_orphans(scope, query).await },
        )
        .await
    }

    async fn query_threads(
        &self,
        scope: &WorkspaceScope,
        project_id: ProjectId,
        query: &ThreadQuery,
    ) -> Result<ThreadPage, StorageError> {
        self.heavy("query_threads", HeavyRead::Page, |store| async move {
            store.query_thread_page(scope, project_id, query).await
        })
        .await
    }

    async fn get_thread(
        &self,
        scope: &WorkspaceScope,
        project_id: ProjectId,
        thread_id: &str,
        query: &ThreadTurnsQuery,
        now: Timestamp,
    ) -> Result<Option<ThreadDetail>, StorageError> {
        self.heavy("get_thread", HeavyRead::Page, |store| async move {
            store
                .read_thread(scope, project_id, thread_id, query, now)
                .await
        })
        .await
    }

    async fn project_stats(
        &self,
        scope: &WorkspaceScope,
        project_id: ProjectId,
        query: &StatsQuery,
    ) -> Result<ProjectStats, StorageError> {
        self.heavy("project_stats", HeavyRead::Aggregate, |store| async move {
            store.read_project_stats(scope, project_id, query).await
        })
        .await
    }

    async fn project_totals(
        &self,
        scope: &WorkspaceScope,
        project_id: ProjectId,
        range: &TimeRange,
        root_only: bool,
    ) -> Result<StatsBucket, StorageError> {
        self.heavy("project_totals", HeavyRead::Aggregate, |store| async move {
            store
                .read_project_totals(scope, project_id, range, root_only)
                .await
        })
        .await
    }

    async fn last_run_starts(
        &self,
        scope: &WorkspaceScope,
        project_ids: &[ProjectId],
    ) -> Result<HashMap<ProjectId, Timestamp>, StorageError> {
        self.bounded(
            "last_run_starts",
            self.read_last_run_starts(scope, project_ids),
        )
        .await
    }

    async fn get_trace(
        &self,
        scope: &WorkspaceScope,
        trace_id: TraceId,
    ) -> Result<Option<TraceTree>, StorageError> {
        self.bounded("get_trace", self.read_trace(scope, trace_id))
            .await
    }

    async fn get_traces(
        &self,
        scope: &WorkspaceScope,
        trace_ids: &[TraceId],
    ) -> Result<Vec<TraceTree>, StorageError> {
        self.bounded("get_traces", self.read_traces(scope, trace_ids))
            .await
    }

    async fn query_traces(
        &self,
        scope: &WorkspaceScope,
        query: &TraceQuery,
        now: Timestamp,
    ) -> Result<TracePage, StorageError> {
        self.heavy("query_traces", HeavyRead::Page, |store| async move {
            store.query_trace_page(scope, query, now).await
        })
        .await
    }

    async fn trace_facts(
        &self,
        scope: &WorkspaceScope,
        trace_ids: &[TraceId],
        now: Timestamp,
    ) -> Result<HashMap<TraceId, TraceFacts>, StorageError> {
        self.bounded("trace_facts", self.read_trace_facts(scope, trace_ids, now))
            .await
    }

    async fn project_rootless_counts(
        &self,
        scope: &WorkspaceScope,
        project_id: ProjectId,
        query: &StatsQuery,
    ) -> Result<RootlessCounts, StorageError> {
        self.heavy(
            "project_rootless_counts",
            HeavyRead::Aggregate,
            |store| async move { store.read_rootless_counts(scope, project_id, query).await },
        )
        .await
    }

    async fn run_identities(
        &self,
        scope: &WorkspaceScope,
        run_ids: &[RunId],
    ) -> Result<Vec<StoredIdentity>, StorageError> {
        self.bounded("run_identities", self.read_identities(scope, run_ids))
            .await
    }

    async fn ingest_identities(
        &self,
        scope: &WorkspaceScope,
        run_ids: &[RunId],
    ) -> Result<Vec<StoredIdentity>, StorageError> {
        let limit = self.config.query_timeout;
        let store = self.limited(server_limit(limit, limit));
        self.timed(
            "ingest_identities",
            limit,
            store.read_identities(scope, run_ids),
        )
        .await
    }

    async fn trace_footprints(
        &self,
        scope: &WorkspaceScope,
        trace_ids: &[TraceId],
    ) -> Result<Vec<crate::storage::TraceFootprint>, StorageError> {
        self.mutation("trace_footprints", |store| async move {
            store.read_trace_footprints(scope, trace_ids).await
        })
        .await
    }

    async fn feedback_footprint(
        &self,
        scope: &WorkspaceScope,
        trace_ids: &[TraceId],
        run_ids: &[RunId],
    ) -> Result<crate::storage::FeedbackFootprint, StorageError> {
        self.mutation("feedback_footprint", |store| async move {
            store
                .read_feedback_footprint(scope, trace_ids, run_ids)
                .await
        })
        .await
    }

    async fn delete_traces(
        &self,
        scope: &WorkspaceScope,
        trace_ids: &[TraceId],
        run_ids: &[RunId],
    ) -> Result<(), StorageError> {
        self.mutation("delete_traces", |store| async move {
            store.delete_trace_rows(scope, trace_ids, run_ids).await
        })
        .await
    }

    async fn workspace_has_rows(&self, scope: &WorkspaceScope) -> Result<bool, StorageError> {
        self.mutation("workspace_has_rows", |store| async move {
            store.read_workspace_has_rows(scope).await
        })
        .await
    }

    async fn erase_workspace(&self, scope: &WorkspaceScope) -> Result<(), StorageError> {
        self.mutation("erase_workspace", |store| async move {
            store.erase_workspace_rows(scope).await
        })
        .await
    }

    async fn referenced_attachment_keys(
        &self,
        scope: &WorkspaceScope,
        run_ids: &[RunId],
        keys: &[String],
    ) -> Result<std::collections::HashSet<String>, StorageError> {
        self.bounded(
            "referenced_attachment_keys",
            self.read_attachment_keys(scope, run_ids, keys),
        )
        .await
    }

    async fn create_feedback(
        &self,
        scope: &WorkspaceScope,
        entries: Vec<NewFeedback>,
    ) -> Result<Vec<Feedback>, StorageError> {
        self.mutation("create_feedback", |store| async move {
            store.create_feedback_rows(scope, entries).await
        })
        .await
    }

    async fn prepare_feedback(
        &self,
        scope: &WorkspaceScope,
        entries: Vec<NewFeedback>,
    ) -> Result<Vec<Feedback>, StorageError> {
        self.mutation("prepare_feedback", |store| async move {
            store.prepare_feedback_rows(scope, entries).await
        })
        .await
    }

    async fn prepare_feedback_change(
        &self,
        scope: &WorkspaceScope,
        id: FeedbackId,
        change: &FeedbackChange,
        stamp: Option<FeedbackStamp>,
    ) -> Result<Vec<FeedbackWrite>, StorageError> {
        self.mutation("prepare_feedback_change", |store| async move {
            store
                .prepare_feedback_row_change(scope, id, change, stamp)
                .await
        })
        .await
    }

    async fn get_feedback(
        &self,
        scope: &WorkspaceScope,
        id: FeedbackId,
    ) -> Result<Option<Feedback>, StorageError> {
        self.bounded("get_feedback", self.read_feedback(scope, id))
            .await
    }

    async fn update_feedback(
        &self,
        scope: &WorkspaceScope,
        id: FeedbackId,
        update: &FeedbackUpdate,
    ) -> Result<Option<Feedback>, StorageError> {
        self.mutation("update_feedback", |store| async move {
            store.patch_feedback(scope, id, update).await
        })
        .await
    }

    async fn delete_feedback(
        &self,
        scope: &WorkspaceScope,
        id: FeedbackId,
    ) -> Result<bool, StorageError> {
        self.mutation("delete_feedback", |store| async move {
            store.remove_feedback(scope, id).await
        })
        .await
    }

    async fn list_feedback(
        &self,
        scope: &WorkspaceScope,
        query: &FeedbackQuery,
    ) -> Result<Page<Feedback>, StorageError> {
        self.bounded("list_feedback", self.list_feedback_page(scope, query))
            .await
    }

    async fn feedback_stats(
        &self,
        scope: &WorkspaceScope,
        runs: &[RunLocation],
    ) -> Result<HashMap<RunId, FeedbackStats>, StorageError> {
        if runs.len() > MAX_RUN_LOOKUP {
            return Err(StorageError::Invalid(
                orrery_core::error::ValidationError::new(
                    "runs",
                    format!("at most {MAX_RUN_LOOKUP} runs per lookup"),
                ),
            ));
        }
        self.bounded("feedback_stats", self.run_feedback_stats(scope, runs))
            .await
    }

    async fn project_feedback_stats(
        &self,
        scope: &WorkspaceScope,
        project_id: ProjectId,
        range: Option<&TimeRange>,
    ) -> Result<ProjectFeedbackStats, StorageError> {
        self.heavy(
            "project_feedback_stats",
            HeavyRead::Aggregate,
            |store| async move {
                store
                    .read_project_feedback_stats(scope, project_id, range)
                    .await
            },
        )
        .await
    }

    async fn experiment_aggregates(
        &self,
        scope: &WorkspaceScope,
        query: &ExperimentsQuery,
    ) -> Result<HashMap<ProjectId, ExperimentAggregates>, StorageError> {
        self.heavy(
            "experiment_aggregates",
            HeavyRead::Aggregate,
            |store| async move { store.read_experiment_aggregates(scope, query).await },
        )
        .await
    }

    async fn compare_experiments(
        &self,
        scope: &WorkspaceScope,
        query: &ComparisonQuery,
    ) -> Result<ComparisonPage, StorageError> {
        self.read_comparison(scope, query).await
    }

    async fn ping(&self) -> Result<(), StorageError> {
        self.bounded("ping", async {
            self.client
                .query("SELECT 1")
                .fetch_one::<u8>()
                .await
                .map(|_| ())
                .map_err(|err| classify(&err))
        })
        .await
    }

    async fn shutdown(&self) -> usize {
        self.writer.shutdown().await
    }
}

/// How long a read given up on keeps its heavy-read turn: ClickHouse
/// notices a closed connection at its next progress report.
const CANCELLATION_GRACE: Duration = Duration::from_secs(1);

/// The shortest time between the liveness checks of an aggregate.
const MIN_LIVENESS_PERIOD: Duration = Duration::from_secs(1);

/// The shortest silence that counts as a stall. A starved server answers
/// late but answers: held to 0.04 CPU beside four aggregates, ClickHouse
/// took up to 25.5 s over `SELECT 1`, and up to 22.5 s after a 7 s freeze.
/// This is just past that, not twice it: twice is past the 36 s an aggregate
/// waits anyway, and the check would catch nothing. A server slower still
/// can fail an aggregate, but only one that needs the last 6 s of those 36.
const MIN_LIVENESS_SILENCE: Duration = Duration::from_secs(27);

/// The fewest tries that a silence has room for.
const MIN_LIVENESS_TRIES: u32 = 6;

/// How long the store may say nothing before an aggregate fails. With
/// the wait for the first check, a stalled store fails an aggregate after
/// `period` and this: 30 s with the default limits.
fn liveness_silence(period: Duration) -> Duration {
    period.max(MIN_LIVENESS_SILENCE)
}

/// Ends once `ask` has gone `silence` without an answer, asking every
/// `period`. An answer within `silence` starts over however slow it was; a
/// failed try is repeated, as a connection can break under a healthy store,
/// and sooner than `period` when that is long: at least
/// [`MIN_LIVENESS_TRIES`] fit in `silence`.
async fn watch_liveness<F, Fut>(period: Duration, silence: Duration, ask: F)
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let retry = period.min(silence / MIN_LIVENESS_TRIES);
    loop {
        tokio::time::sleep(period).await;
        let answered = async {
            while !ask().await {
                tokio::time::sleep(retry).await;
            }
        };
        if tokio::time::timeout(silence, answered).await.is_err() {
            return;
        }
    }
}

/// Whether a liveness check heard from ClickHouse: a result, or a refusal
/// of its own (overload is not silence). A broken connection, or a body
/// that is no ClickHouse error, as from a proxy, says nothing of the store.
fn is_answer(check: &Result<u8, clickhouse::error::Error>) -> bool {
    use clickhouse::error::Error;
    match check {
        Ok(_) => true,
        Err(Error::BadResponse(message)) => is_clickhouse_error(message),
        Err(_) => false,
    }
}

/// Whether a bad response came from ClickHouse: its exception's text, which
/// may follow a row header, or the bare `Code: N` the client makes of
/// ClickHouse's exception header when it cannot read the body.
fn is_clickhouse_error(message: &str) -> bool {
    let bare_code = message
        .strip_prefix("Code: ")
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()));
    bare_code || (exception_code(message).0.is_some() && message.contains("DB::"))
}

/// The deadline of a heavy read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HeavyRead {
    /// A page of runs or threads: [`ReadLimits::deadline`].
    Page,
    /// An aggregate over a range: [`ReadLimits::aggregate_deadline`].
    Aggregate,
}

/// The server execution limit plus 20 %, the most a client waits.
fn execution_limit(config: &ClickHouseConfig) -> Duration {
    config.query_timeout + config.query_timeout / 5
}

/// The execution limit of a read that a client waits `left` for: the
/// server ends it, with its own error, before the client gives up on it.
fn server_limit(left: Duration, query_timeout: Duration) -> Duration {
    left.saturating_sub(left / 10).min(query_timeout)
}

/// `limit` as the `max_execution_time` setting; 0 would mean no limit.
fn seconds(limit: Duration) -> String {
    format!("{:.3}", limit.as_secs_f64().max(0.001))
}

/// The turns and threads of heavy reads on a server of `cores` cores, for
/// at most `turns` turns: together they take half the cores, at least one
/// thread of one turn, so inserts and small reads keep the rest.
pub(crate) fn heavy_share(cores: u64, turns: usize) -> (usize, u64) {
    let budget = (cores / 2).max(1);
    let turns = turns.clamp(1, usize::try_from(budget).unwrap_or(usize::MAX));
    let threads = (budget / u64::try_from(turns).unwrap_or(1)).max(1);
    (turns, threads)
}

/// A place in the queue of heavy reads waiting for a turn, left when
/// dropped.
struct Queued(Arc<std::sync::atomic::AtomicUsize>);

impl Queued {
    /// Takes a place when fewer than `capacity` reads wait.
    fn enter(waiting: &Arc<std::sync::atomic::AtomicUsize>, capacity: usize) -> Option<Self> {
        use std::sync::atomic::Ordering;
        waiting
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < capacity).then_some(n + 1)
            })
            .ok()
            .map(|_| Self(Arc::clone(waiting)))
    }
}

impl Drop for Queued {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

/// A heavy read refused because every turn is taken and the queue is full.
fn heavy_reads_busy() -> StorageError {
    StorageError::Unavailable {
        summary: "too many heavy reads at once".to_owned(),
        diagnostic: "every heavy-read turn is taken and the queue is full".to_owned(),
    }
}

fn no_answer(limit: Duration) -> StorageError {
    StorageError::Unavailable {
        summary: "ClickHouse did not answer in time".to_owned(),
        diagnostic: format!("no answer within {limit:?}"),
    }
}

/// Records how a query went since `started`.
fn record<T>(
    operation: &'static str,
    result: &Result<T, StorageError>,
    started: std::time::Instant,
) {
    let outcome = match result {
        Ok(_) => "ok",
        Err(err) => err.kind(),
    };
    metrics().store_query(operation, outcome, started.elapsed());
}

/// A client of the server's `default` database, for statements on whole
/// databases (creating one in `migrate`, dropping a test database).
pub(crate) fn admin_client(config: &ClickHouseConfig) -> Client {
    base_client(config).with_database("default")
}

/// How long a connection to ClickHouse may take to open.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// The HTTP client under the ClickHouse client: the crate's defaults
/// (TCP keepalive, idle connections dropped before ClickHouse's 3 s
/// keep-alive timeout) and a connect timeout.
fn http_client() -> Client {
    let mut connector = hyper_util::client::legacy::connect::HttpConnector::new();
    connector.set_keepalive(Some(Duration::from_secs(60)));
    connector.set_connect_timeout(Some(CONNECT_TIMEOUT));
    connector.set_nodelay(true);
    Client::with_http_client(
        hyper_util::client::legacy::Client::builder(hyper_util::rt::TokioExecutor::new())
            .pool_idle_timeout(Duration::from_secs(2))
            .build(connector),
    )
}

fn base_client(config: &ClickHouseConfig) -> Client {
    http_client()
        .with_url(config.url.clone())
        .with_user(config.user.clone())
        .with_password(config.password.expose().clone())
        .with_setting(
            "max_execution_time",
            config.query_timeout.as_secs().max(1).to_string(),
        )
        // Inserts are batched by the group-commit writer; the server's
        // async-insert buffer (on by default since ClickHouse 24.x) would
        // hold every group again for its adaptive 50 to 200 ms timeout.
        .with_setting("async_insert", "0")
        .with_setting(
            "max_memory_usage",
            config.reads.max_query_memory.to_string(),
        )
        .with_setting(
            "max_bytes_before_external_group_by",
            (config.reads.max_query_memory / 2).to_string(),
        )
}

/// The ClickHouse exceptions worth a retry, overload, timeouts, a full
/// disk and a server that cancels its queries as it shuts down, by code
/// and name.
const RETRYABLE_EXCEPTIONS: [(u32, &str); 8] = [
    (159, "TIMEOUT_EXCEEDED"),
    (202, "TOO_MANY_SIMULTANEOUS_QUERIES"),
    (209, "SOCKET_TIMEOUT"),
    (210, "NETWORK_ERROR"),
    (241, "MEMORY_LIMIT_EXCEEDED"),
    (243, "NOT_ENOUGH_SPACE"),
    (252, "TOO_MANY_PARTS"),
    (394, "QUERY_WAS_CANCELLED"),
];

/// Turns a ClickHouse client error into a [`StorageError`] whose message
/// carries no query text or stored values.
pub(crate) fn classify(err: &clickhouse::error::Error) -> StorageError {
    use clickhouse::error::Error;
    let diagnostic = err.to_string();
    match err {
        Error::Network(_) => StorageError::Unavailable {
            summary: "ClickHouse is unreachable".to_owned(),
            diagnostic,
        },
        Error::TimedOut => StorageError::Unavailable {
            summary: "ClickHouse timed out".to_owned(),
            diagnostic,
        },
        Error::BadResponse(message) => {
            let (code, name) = exception_code(message);
            let retryable = RETRYABLE_EXCEPTIONS
                .iter()
                .find(|known| code == Some(known.0) || name == Some(known.1));
            // The client keeps only the code when it cannot read the body.
            let name = name.or(retryable.map(|known| known.1));
            let summary = match (code, name) {
                (Some(code), Some(name)) => format!("ClickHouse error {code} ({name})"),
                (Some(code), None) => format!("ClickHouse error {code}"),
                _ => "ClickHouse rejected the request".to_owned(),
            };
            if retryable.is_some() {
                StorageError::Unavailable {
                    summary,
                    diagnostic,
                }
            } else {
                StorageError::Backend {
                    summary,
                    diagnostic,
                }
            }
        }
        _ => StorageError::Backend {
            summary: "ClickHouse client error".to_owned(),
            diagnostic,
        },
    }
}

/// The numeric code and the name of a ClickHouse exception message
/// (`Code: 62. DB::Exception: ... (SYNTAX_ERROR) (version ...)`).
fn exception_code(message: &str) -> (Option<u32>, Option<&str>) {
    let code = message.split_once("Code: ").and_then(|(_, rest)| {
        let end = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        let digits: &str = rest.get(..end).unwrap_or_default();
        digits.parse().ok()
    });
    let before_version = message
        .rfind("(version")
        .map_or(message, |end| message.get(..end).unwrap_or(message));
    let name = before_version
        .trim_end()
        .strip_suffix(')')
        .and_then(|rest| {
            let start = rest.rfind('(')? + 1;
            let name = rest.get(start..)?;
            (!name.is_empty() && name.bytes().all(|b| b.is_ascii_uppercase() || b == b'_'))
                .then_some(name)
        });
    (code, name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt as _;

    #[tokio::test]
    #[ignore = "needs containers: just test-integration"]
    async fn queued_heavy_read_uses_the_share_published_before_admission() {
        use std::future::Future as _;

        let db = crate::testing::TestClickHouse::create().await;
        let mut storage = db.storage.clone();
        // A known server default makes omitting the sized setting observable
        // regardless of the real ClickHouse container's available cores.
        storage.client = storage.client.with_setting("max_threads", "7");
        let default_threads: u64 = storage
            .client
            .query("SELECT toUInt64(getSetting('max_threads'))")
            .fetch_one()
            .await
            .unwrap();
        assert_eq!(default_threads, 7);
        let first = storage.hold_heavy_turn().await.unwrap();
        let second = storage.hold_heavy_turn().await.unwrap();
        let third = storage.hold_heavy_turn().await.unwrap();
        let last = storage.hold_heavy_turn().await.unwrap();
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        let mut sizing = Box::pin(
            storage
                .heavy_sized
                .get_or_try_init(|| storage.finish_heavy_sizing(2)),
        );
        assert!(sizing.as_mut().poll(&mut context).is_pending());
        let mut read =
            Box::pin(
                storage.heavy("queued_sizing_test", HeavyRead::Page, |store| async move {
                    store
                        .client
                        .query("SELECT toUInt64(getSetting('max_threads'))")
                        .fetch_one::<u64>()
                        .await
                        .map_err(|error| classify(&error))
                }),
            );
        assert!(read.as_mut().poll(&mut context).is_pending());
        assert_eq!(
            storage
                .heavy_waiting
                .load(std::sync::atomic::Ordering::Relaxed),
            1
        );
        assert!(storage.heavy_sized.get().is_none());
        drop(first);
        drop(second);
        assert!(sizing.as_mut().poll(&mut context).is_pending());
        drop(third);
        let std::task::Poll::Ready(result) = sizing.as_mut().poll(&mut context) else {
            panic!("returned excess permits must complete sizing before admission");
        };
        assert_eq!(*result.unwrap(), 1);
        drop(sizing);
        assert_eq!(storage.heavy_sized.get(), Some(&1));
        assert_eq!(storage.heavy.available_permits(), 0);
        assert!(read.as_mut().poll(&mut context).is_pending());
        drop(last);
        let observed = read.await;
        drop(storage);
        db.drop().await;
        assert_eq!(observed.unwrap(), 1);
    }

    #[tokio::test]
    async fn heavy_sizing_waits_for_every_excess_held_turn_before_publishing() {
        use std::future::Future as _;

        let mut context = std::task::Context::from_waker(std::task::Waker::noop());

        let storage = ClickHouseStorage::new(ClickHouseConfig::local()).unwrap();
        let first = storage.hold_heavy_turn().await.unwrap();
        let second = storage.hold_heavy_turn().await.unwrap();
        let third = storage.hold_heavy_turn().await.unwrap();
        let last = storage.hold_heavy_turn().await.unwrap();
        let mut sizing = Box::pin(
            storage
                .heavy_sized
                .get_or_try_init(|| storage.finish_heavy_sizing(2)),
        );
        assert!(sizing.as_mut().poll(&mut context).is_pending());
        assert!(storage.heavy_sized.get().is_none());
        drop(first);
        drop(second);
        assert!(sizing.as_mut().poll(&mut context).is_pending());
        assert!(storage.heavy_sized.get().is_none());
        drop(third);
        let std::task::Poll::Ready(result) = sizing.as_mut().poll(&mut context) else {
            panic!("returned excess permits must complete sizing");
        };
        assert_eq!(*result.unwrap(), 1);
        drop(sizing);
        assert_eq!(storage.heavy_sized.get(), Some(&1));
        assert_eq!(storage.heavy.available_permits(), 0);
        drop(last);
        assert_eq!(storage.heavy.available_permits(), 1);
        let cached = storage
            .heavy_sized
            .get_or_try_init(|| async { Err::<u64, StorageError>(StorageError::ShuttingDown) })
            .await
            .unwrap();
        assert_eq!(*cached, 1);
        assert_eq!(storage.heavy.available_permits(), 1);
        storage.shutdown().await;
    }

    #[tokio::test]
    async fn cancelled_heavy_sizing_restores_reservations_and_can_retry() {
        use std::future::Future as _;

        let mut context = std::task::Context::from_waker(std::task::Waker::noop());

        let storage = ClickHouseStorage::new(ClickHouseConfig::local()).unwrap();
        let first = storage.hold_heavy_turn().await.unwrap();
        let second = storage.hold_heavy_turn().await.unwrap();
        let third = storage.hold_heavy_turn().await.unwrap();
        let mut sizing = Box::pin(
            storage
                .heavy_sized
                .get_or_try_init(|| storage.finish_heavy_sizing(4)),
        );
        assert!(sizing.as_mut().poll(&mut context).is_pending());
        assert_eq!(storage.heavy.available_permits(), 0);
        drop(sizing);
        assert_eq!(storage.heavy.available_permits(), 1);
        assert!(storage.heavy_sized.get().is_none());
        drop(first);
        drop(second);
        drop(third);
        assert_eq!(storage.heavy.available_permits(), 4);
        let threads = storage
            .heavy_sized
            .get_or_try_init(|| storage.finish_heavy_sizing(4))
            .await
            .unwrap();
        assert_eq!(*threads, 1);
        assert_eq!(storage.heavy.available_permits(), 2);
        assert_eq!(storage.size_heavy_reads().await.unwrap(), 1);
        assert_eq!(storage.heavy.available_permits(), 2);
        storage.shutdown().await;
    }

    #[test]
    fn heavy_reads_take_half_the_servers_cores() {
        // C-CH-06's ClickHouse has two cores: one read at a time, one thread.
        assert_eq!(heavy_share(2, 4), (1, 1));
        assert_eq!(heavy_share(1, 4), (1, 1));
        assert_eq!(heavy_share(4, 4), (2, 1));
        assert_eq!(heavy_share(8, 4), (4, 1));
        assert_eq!(heavy_share(32, 4), (4, 4));
        assert_eq!(heavy_share(32, 1), (1, 16));
        assert_eq!(heavy_share(0, 0), (1, 1));
    }

    #[test]
    fn exception_codes_are_extracted_without_the_message() {
        let message = "Code: 62. DB::Exception: Syntax error: failed at position 8 ('secret'): \
                       secret. (SYNTAX_ERROR) (version 26.8.2.1 (official build))";
        assert_eq!(exception_code(message), (Some(62), Some("SYNTAX_ERROR")));
        let err = classify(&clickhouse::error::Error::BadResponse(message.to_owned()));
        assert_eq!(
            err.to_string(),
            "storage error: ClickHouse error 62 (SYNTAX_ERROR)"
        );
        assert!(!err.to_string().contains("secret"));
        assert!(err.diagnostic().unwrap().contains("secret"));

        let overloaded = "Code: 241. DB::Exception: Memory limit exceeded. (MEMORY_LIMIT_EXCEEDED)";
        assert!(
            classify(&clickhouse::error::Error::BadResponse(
                overloaded.to_owned()
            ))
            .is_retryable()
        );
        assert_eq!(exception_code("garbage"), (None, None));
        assert_eq!(exception_code("Code: 1. no name"), (Some(1), None));
        assert!(classify(&clickhouse::error::Error::TimedOut).is_retryable());
    }

    /// A full ClickHouse disk refuses inserts with `NOT_ENOUGH_SPACE`: a store
    /// that is unavailable until space returns (503), never an internal
    /// error (chaos scenario C-CH-05 saw 148 answers 500).
    #[test]
    fn a_full_disk_is_unavailable_not_internal() {
        let full = "Code: 243. DB::Exception: Cannot reserve 1.00 MiB, not enough space. \
                    (NOT_ENOUGH_SPACE) (version 26.8.36.1 (official build))";
        let err = classify(&clickhouse::error::Error::BadResponse(full.to_owned()));
        assert!(err.is_retryable());
        assert_eq!(
            orrery_core::error::HasErrorCode::error_code(&err),
            orrery_core::error::ErrorCode::Unavailable
        );
        assert_eq!(
            err.to_string(),
            "storage unavailable: ClickHouse error 243 (NOT_ENOUGH_SPACE)"
        );
    }

    /// A ClickHouse server that is stopping cancels the queries it holds
    /// with `QUERY_WAS_CANCELLED`, before or after the response header: a
    /// store that is unavailable until it is back (503), never an internal
    /// error (chaos scenario C-CH-04 saw one 500 on the ingest identity
    /// read during a restart; a probe of 16 restarts saw 114 such answers).
    #[test]
    fn queries_cancelled_by_a_stopping_server_are_unavailable_not_internal() {
        for cancelled in [
            "Code: 394. DB::Exception: Query was cancelled. (QUERY_WAS_CANCELLED) \
             (version 26.8.36.3 (official build))",
            "Code: 394. DB::Exception: Query 'dd3e499f-82a6-474b-bbaa-e002999b1db2' is \
             killed in pending state. (QUERY_WAS_CANCELLED) (version 26.8.36.3 (official build))",
            // Cancelled after the header of the RowBinaryWithNamesAndTypes answer.
            "\nproject_id\nstart_timerun_idtrace_id\thas_start UUIDDateTime64(6, 'UTC')\
             Code: 394. DB::Exception: Query was cancelled. (QUERY_WAS_CANCELLED) \
             (version 26.8.36.3 (official build))",
        ] {
            let err = classify(&clickhouse::error::Error::BadResponse(cancelled.to_owned()));
            assert!(err.is_retryable(), "{cancelled}");
            assert_eq!(
                orrery_core::error::HasErrorCode::error_code(&err),
                orrery_core::error::ErrorCode::Unavailable
            );
            assert_eq!(
                err.to_string(),
                "storage unavailable: ClickHouse error 394 (QUERY_WAS_CANCELLED)"
            );
        }
    }

    /// A store that takes the query and then says nothing ends the
    /// aggregate in the liveness check's time, before its deadline.
    /// The clock is paused, so the bound holds on a loaded machine; a
    /// blocking task keeps it still until the read has reached the store.
    #[tokio::test(start_paused = true)]
    async fn aggregates_fail_soon_after_a_store_stops_answering() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (reached, heard) = std::sync::mpsc::channel();
        let held = tokio::spawn(async move {
            let mut sockets = Vec::new();
            while let Ok((mut socket, _)) = listener.accept().await {
                let _ = socket.read_u8().await;
                let _ = reached.send(());
                sockets.push(socket);
            }
        });
        let clock_held =
            tokio::task::spawn_blocking(move || heard.recv_timeout(Duration::from_secs(60)));
        let mut config = ClickHouseConfig::local();
        config.url = format!("http://{addr}");
        config.reads.deadline = Duration::from_millis(100);
        let storage = ClickHouseStorage::new(config).unwrap();
        #[allow(clippy::disallowed_methods)]
        let scope = WorkspaceScope::new(orrery_core::ids::WorkspaceId::new_v7());
        let range = TimeRange {
            from: Timestamp::from_micros(0),
            to: Timestamp::from_micros(1_000_000),
        };
        let started = tokio::time::Instant::now();
        let read = storage
            .project_totals(&scope, ProjectId::new_v7(), &range, true)
            .await;
        let elapsed = started.elapsed();
        assert!(
            matches!(read, Err(StorageError::Unavailable { .. })),
            "{read:?}"
        );
        // Short of its own 36 s deadline: only the liveness check ends it.
        let stall = MIN_LIVENESS_PERIOD + MIN_LIVENESS_SILENCE;
        assert!(
            (stall..stall + MIN_LIVENESS_PERIOD).contains(&elapsed),
            "{elapsed:?}"
        );
        clock_held.await.unwrap().unwrap();
        storage.shutdown().await;
        held.abort();
    }

    /// A handle whose reads go to the in-memory store, with the deadlines of
    /// `reads`.
    fn on_fake_store(check: fake_store::Check, reads: ReadLimits) -> ClickHouseStorage {
        let mut config = ClickHouseConfig::local();
        config.reads = reads;
        let mut storage = ClickHouseStorage::new(config).unwrap();
        storage.client = fake_store::client(check);
        storage
    }

    /// The clock is paused, so the bound holds on a loaded machine.
    #[tokio::test(start_paused = true)]
    async fn reads_from_an_unanswering_server_fail_in_time() {
        // Keep the server execution limit at 30 s: only the independent
        // client read deadline can bound an unanswering peer in this test.
        let storage = on_fake_store(
            fake_store::Check::Silence,
            ReadLimits {
                deadline: Duration::from_millis(100),
                ..ReadLimits::default()
            },
        );
        #[allow(clippy::disallowed_methods)]
        let scope = WorkspaceScope::new(orrery_core::ids::WorkspaceId::new_v7());
        let started = tokio::time::Instant::now();
        let read = tokio::time::timeout(
            Duration::from_secs(1),
            storage.get_run(&scope, RunId::new_v7(), None),
        )
        .await
        .unwrap();
        assert!(
            matches!(read, Err(StorageError::Unavailable { .. })),
            "{read:?}"
        );
        assert!(matches!(
            storage.ping().await,
            Err(StorageError::Unavailable { .. })
        ));
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        storage.shutdown().await;
    }

    /// A body the client cannot read leaves it only ClickHouse's exception
    /// header: an expired read is then a bare `Code: 159`, and must still be
    /// a 503, not a 500.
    #[tokio::test(start_paused = true)]
    async fn a_bare_exception_code_is_classified_like_its_exception() {
        let storage = on_fake_store(
            fake_store::Check::Reply(fake_store::response(
                "408 Request Time-out",
                "X-ClickHouse-Exception-Code: 159\r\n",
                b"\xff",
            )),
            ReadLimits::default(),
        );
        let read = storage.ping().await;
        let Err(err @ StorageError::Unavailable { .. }) = read else {
            panic!("{read:?}");
        };
        assert_eq!(
            err.to_string(),
            "storage unavailable: ClickHouse error 159 (TIMEOUT_EXCEEDED)"
        );
        storage.shutdown().await;

        let bare = |code: u32| {
            classify(&clickhouse::error::Error::BadResponse(format!(
                "Code: {code}"
            )))
        };
        for (code, name) in RETRYABLE_EXCEPTIONS {
            let err = bare(code);
            assert!(err.is_retryable(), "{err:?}");
            assert!(err.to_string().contains(name), "{err:?}");
        }
        assert!(matches!(bare(62), StorageError::Backend { .. }));
    }

    /// How long an aggregate that the store never finishes lasts, with the
    /// default limits, when the store treats liveness checks as `check`.
    async fn aggregate_lasts(check: fake_store::Check) -> Duration {
        let storage = on_fake_store(check, ReadLimits::default());
        #[allow(clippy::disallowed_methods)]
        let scope = WorkspaceScope::new(orrery_core::ids::WorkspaceId::new_v7());
        let range = TimeRange {
            from: Timestamp::from_micros(0),
            to: Timestamp::from_micros(1_000_000),
        };
        let started = tokio::time::Instant::now();
        let read = storage
            .project_totals(&scope, ProjectId::new_v7(), &range, true)
            .await;
        let lasted = started.elapsed();
        assert!(
            matches!(read, Err(StorageError::Unavailable { .. })),
            "{read:?}"
        );
        storage.shutdown().await;
        lasted
    }

    /// The row header of `SELECT 1` and its row.
    const ROW: &[u8] = b"\x01\x011\x05UInt8\x01";
    const REFUSAL: &[u8] = b"Code: 202. DB::Exception: Too many simultaneous queries. \
                             (TOO_MANY_SIMULTANEOUS_QUERIES) (version 26.8.2.1 (official build))";

    /// Everything ClickHouse says to a check keeps the aggregate going, whatever
    /// it is: only the read's own deadline ends it. The clock is paused, and the
    /// store is in memory, so each answer lands before the clock moves on.
    #[tokio::test(start_paused = true)]
    async fn an_answer_or_a_refusal_lets_an_aggregate_reach_its_deadline() {
        let deadline = ReadLimits::default().aggregate_deadline;
        let after_a_stall = PERIOD + MIN_LIVENESS_SILENCE + PERIOD;
        let says = [
            ("a result", fake_store::response("200 OK", "", ROW)),
            (
                "a refusal",
                fake_store::response("500 Internal Server Error", "", REFUSAL),
            ),
            (
                "a refusal of an unreadable body",
                fake_store::response(
                    "408 Request Time-out",
                    "X-ClickHouse-Exception-Code: 159\r\n",
                    b"\xff",
                ),
            ),
        ];
        for (what, reply) in says {
            let lasted = aggregate_lasts(fake_store::Check::Reply(reply)).await;
            assert!(
                (after_a_stall..=deadline).contains(&lasted),
                "{what}: {lasted:?}"
            );
        }
    }

    /// A proxy in front of a stalled store is no sign of the store, even when
    /// its page names a status code.
    #[tokio::test(start_paused = true)]
    async fn silence_ends_an_aggregate_before_its_deadline() {
        let stall = PERIOD + MIN_LIVENESS_SILENCE;
        assert!(stall + MIN_LIVENESS_PERIOD < ReadLimits::default().aggregate_deadline);
        let proxy = fake_store::response("502 Bad Gateway", "", b"Status Code: 502");
        for check in [fake_store::Check::Silence, fake_store::Check::Reply(proxy)] {
            let lasted = aggregate_lasts(check).await;
            assert!(
                (stall..stall + MIN_LIVENESS_PERIOD).contains(&lasted),
                "{lasted:?}"
            );
        }
    }

    const PERIOD: Duration = Duration::from_secs(3);
    const HOUR: Duration = Duration::from_secs(3_600);

    /// When `ask` ended the watch, or `None` if it never did within the hour.
    async fn stalled_after<F, Fut>(ask: F) -> Option<Duration>
    where
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = bool>,
    {
        stalled_every(PERIOD, ask).await
    }

    /// The same with a check every `period`.
    async fn stalled_every<F, Fut>(period: Duration, ask: F) -> Option<Duration>
    where
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = bool>,
    {
        let started = tokio::time::Instant::now();
        let silence = liveness_silence(period);
        tokio::time::timeout(HOUR, watch_liveness(period, silence, ask))
            .await
            .ok()
            .map(|()| started.elapsed())
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_answer_is_not_a_stall() {
        // Later than the period and the read deadline, but an answer.
        let slowest = MIN_LIVENESS_SILENCE.saturating_sub(Duration::from_secs(1));
        let answers_late = || async {
            tokio::time::sleep(slowest).await;
            true
        };
        assert_eq!(stalled_after(answers_late).await, None);
    }

    /// The slowest answer measured beside four aggregates at 0.04 CPU, which
    /// finished, and the slowest after a 7 s freeze.
    #[tokio::test(start_paused = true)]
    async fn the_slowest_answers_of_a_starved_server_are_not_a_stall() {
        for slowest in [25_528, 22_487] {
            let answers_late = || async {
                tokio::time::sleep(Duration::from_millis(slowest)).await;
                true
            };
            assert_eq!(stalled_after(answers_late).await, None, "{slowest} ms");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn silence_is_a_stall_after_the_period_and_the_silence() {
        let never = || std::future::pending();
        assert_eq!(
            stalled_after(never).await,
            Some(PERIOD + MIN_LIVENESS_SILENCE)
        );
        // The same answer, one second too late, is silence.
        let too_late = || async {
            tokio::time::sleep(MIN_LIVENESS_SILENCE + Duration::from_secs(1)).await;
            true
        };
        assert_eq!(
            stalled_after(too_late).await,
            Some(PERIOD + MIN_LIVENESS_SILENCE)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn tries_that_fail_are_tried_again_until_the_silence_ends() {
        let tries = std::cell::Cell::new(0);
        let breaks_twice = || async {
            tries.set(tries.get() + 1);
            tries.get() % 3 == 0
        };
        assert_eq!(stalled_after(breaks_twice).await, None);
        let always_breaks = || async { false };
        assert_eq!(
            stalled_after(always_breaks).await,
            Some(PERIOD + MIN_LIVENESS_SILENCE)
        );
    }

    /// A long read deadline makes the period as long as the silence, or
    /// nearly: a connection that breaks must still not end the watch.
    #[tokio::test(start_paused = true)]
    async fn a_failed_try_is_repeated_inside_the_silence_however_long_the_period() {
        for seconds in [9, 15, 18, 30, 60, 300] {
            let period = Duration::from_secs(seconds);
            let tries = std::cell::Cell::new(0);
            let breaks_twice = || async {
                tries.set(tries.get() + 1);
                tokio::time::sleep(Duration::from_millis(50)).await;
                tries.get() % 3 == 0
            };
            assert_eq!(
                stalled_every(period, breaks_twice).await,
                None,
                "{period:?}"
            );
            assert!(tries.get() >= 3, "{period:?}");
            let always_breaks = || async { false };
            assert_eq!(
                stalled_every(period, always_breaks).await,
                Some(period + liveness_silence(period))
            );
        }
    }

    #[test]
    fn the_silence_outlasts_a_short_read_deadline_and_follows_a_long_one() {
        assert_eq!(liveness_silence(PERIOD), Duration::from_secs(27));
        assert_eq!(
            liveness_silence(Duration::from_secs(30)),
            Duration::from_secs(30)
        );
    }

    #[test]
    fn only_clickhouse_itself_counts_as_an_answer() {
        use clickhouse::error::Error;
        let refused = "Code: 202. DB::Exception: Too many simultaneous queries. \
                       (TOO_MANY_SIMULTANEOUS_QUERIES) (version 26.8.2.1 (official build))";
        // As they arrive: after the row header of a result begun, and with
        // the body lost.
        let after_a_row_header = "\u{1}\u{1}1\u{5}UInt8\u{1}Code: 159. DB::Exception: Timeout \
                                  exceeded: elapsed 1.023 ms, maximum: 1.000 ms. \
                                  (TIMEOUT_EXCEEDED) (version 26.8.36.3 (official build))";
        assert!(is_answer(&Ok(1)));
        for message in [refused, after_a_row_header, "Code: 159"] {
            assert!(is_answer(&Err(Error::BadResponse(message.to_owned()))));
        }
        for message in [
            "<html>502 Bad Gateway</html>",
            "<html><body>Status Code: 502</body></html>",
            "upstream error. Error Code: 503",
            "HTTP Error Code: 504 Gateway Timeout",
            "502 Bad Gateway",
            "Code: ",
        ] {
            assert!(
                !is_answer(&Err(Error::BadResponse(message.to_owned()))),
                "{message}"
            );
        }
        assert!(!is_answer(&Err(Error::TimedOut)));
        assert!(!is_answer(&Err(Error::Network(
            std::io::Error::other("connection reset").into()
        ))));
    }

    /// The real server's refusal, as the client hands it over. `SELECT 1`
    /// passes its 1 ms limit only now and then, so a slower read proves the
    /// rule, and the checks themselves must be answers either way.
    #[tokio::test]
    #[ignore = "needs containers: just test-integration"]
    async fn a_read_clickhouse_stops_is_an_answer() {
        let mut config = crate::testing::config("default");
        config.reads.deadline = Duration::from_micros(1);
        let store = ClickHouseStorage::new(config).unwrap();
        for _ in 0..20 {
            let stopped = store
                .client
                .query("SELECT toUInt8(sleep(0.01))")
                .fetch_one::<u8>()
                .await;
            assert!(stopped.is_err() && is_answer(&stopped), "{stopped:?}");
            let check = store.liveness_check().await;
            assert!(is_answer(&check), "{check:?}");
        }
        store.shutdown().await;
    }

    #[test]
    fn the_server_stops_a_read_before_its_client_does() {
        let left = Duration::from_secs(3);
        assert_eq!(
            server_limit(left, Duration::from_secs(30)),
            Duration::from_millis(2_700)
        );
        assert_eq!(
            server_limit(Duration::from_secs(36), Duration::from_secs(30)),
            Duration::from_secs(30)
        );
        assert_eq!(seconds(Duration::from_millis(2_700)), "2.700");
        assert_eq!(seconds(Duration::ZERO), "0.001");
    }

    #[tokio::test]
    async fn invalid_database_names_are_rejected_and_secrets_hidden() {
        let mut config = ClickHouseConfig::local();
        config.database = "orrery; DROP".to_owned();
        assert!(ClickHouseStorage::new(config).is_err());
        let storage = ClickHouseStorage::new(ClickHouseConfig::local()).unwrap();
        let debug = format!("{storage:?} {:?}", storage.config());
        assert!(!debug.contains("orrery-dev"), "{debug}");
    }
}
