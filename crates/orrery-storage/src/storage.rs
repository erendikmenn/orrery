//! The engine-agnostic storage interface (`docs/architecture.md` section
//! 16.3).
//!
//! Every method is scoped to one workspace through a
//! [`WorkspaceScope`], and every query is bounded (by time, ids or a
//! watermark). No engine type appears here, so another engine can
//! implement the trait and pass the same conformance tests.
//!
//! **Run order.** Every read that orders runs, or that keeps only the first
//! of them, does so by `(start_time, run_id)` after whatever it sorts by, and
//! compares ids as [`RunId`] does: by their bytes, whatever the engine's own
//! UUID comparison is (`docs/contracts/data-model.md` section 6). A cursor
//! continues the order it was issued in. `tests/run_order.rs` holds this.

use std::collections::HashMap;

use async_trait::async_trait;
use orrery_core::experiment::{
    ComparisonPage, ComparisonQuery, ExperimentAggregates, ExperimentsQuery,
};
use orrery_core::feedback::{
    Feedback, FeedbackChange, FeedbackQuery, FeedbackStamp, FeedbackStats, FeedbackUpdate,
    NewFeedback, ProjectFeedbackStats,
};
use orrery_core::ids::{FeedbackId, ProjectId, RunId, TraceId, WorkspaceScope};
use orrery_core::page::Page;
use orrery_core::query::{ChangedRunsCursor, ChangedRunsQuery, RunPage, RunQuery, TimeRange};
use orrery_core::run::{Attachment, RunAttachment, RunDetail, RunEvent, RunIdentity, RunSummary};
use orrery_core::seq::SeqClock;
use orrery_core::stats::{ProjectStats, RootlessCounts, StatsBucket, StatsQuery};
use orrery_core::thread::{ThreadDetail, ThreadPage, ThreadQuery, ThreadTurnsQuery};
use orrery_core::time::Timestamp;
use orrery_core::trace::{TraceFacts, TracePage, TraceQuery, TraceTree};

use crate::error::StorageError;

/// A settled missing-parent run and its separate scheduler scan position.
/// The position uses the whole trace's latest selected receive time; the
/// summary keeps the run's own receive time.
#[derive(Clone, Debug)]
pub struct SettledOrphan {
    /// The selected full identity's merged list state.
    pub run: RunSummary,
    /// Its position in trace-receive, start-time and run-id byte order.
    pub position: ChangedRunsCursor,
}

/// One feedback row to write as is: a create or update (`deleted = false`)
/// or a delete tombstone (`deleted = true`). The row's `version` decides
/// which write wins.
#[derive(Clone, Debug, PartialEq)]
pub struct FeedbackWrite {
    /// The complete row.
    pub feedback: Feedback,
    /// Whether this write deletes the feedback.
    pub deleted: bool,
}

/// Rows of one workspace to store together.
#[derive(Clone, Debug, PartialEq)]
pub struct WriteBatch {
    /// The workspace every row belongs to.
    pub scope: WorkspaceScope,
    /// Run events (their identity names the same workspace).
    pub events: Vec<RunEvent>,
    /// Feedback rows.
    pub feedback: Vec<FeedbackWrite>,
    /// Run attachments (their identity names the same workspace).
    pub attachments: Vec<RunAttachment>,
    /// Store without waiting for other writes to group with (interactive
    /// API writes); ingest leaves it off.
    pub urgent: bool,
}

impl WriteBatch {
    /// An empty batch for `scope`.
    pub fn new(scope: WorkspaceScope) -> Self {
        Self {
            scope,
            events: Vec::new(),
            feedback: Vec::new(),
            attachments: Vec::new(),
            urgent: false,
        }
    }

    /// A batch of `events`.
    pub fn of_events(scope: WorkspaceScope, events: Vec<RunEvent>) -> Self {
        Self {
            events,
            ..Self::new(scope)
        }
    }

    /// Whether the batch holds no rows.
    pub fn is_empty(&self) -> bool {
        self.events.is_empty() && self.feedback.is_empty() && self.attachments.is_empty()
    }

    /// Number of rows.
    pub fn len(&self) -> usize {
        self.events.len() + self.feedback.len() + self.attachments.len()
    }

    /// Checks that every row belongs to the batch's workspace, so a bug in
    /// a caller cannot write into another tenant.
    pub fn check_scope(&self) -> Result<(), StorageError> {
        let workspace = self.scope.workspace_id();
        let foreign_event = self
            .events
            .iter()
            .any(|e| e.identity.workspace_id != workspace);
        let foreign_attachment = self
            .attachments
            .iter()
            .any(|a| a.identity.workspace_id != workspace);
        if foreign_event || foreign_attachment {
            return Err(StorageError::Invalid(
                orrery_core::error::ValidationError::new(
                    "workspace_id",
                    "a row belongs to another workspace than the batch",
                ),
            ));
        }
        Ok(())
    }
}

/// The most runs a trace load returns; `TraceTree::run_count` tells how
/// many the trace holds.
pub const MAX_TRACE_RUNS: u64 = 50_000;

/// The most runs one [`Storage::get_runs`] call may name.
pub const MAX_RUN_LOOKUP: usize = 1_000;

/// The most traces one [`Storage::get_traces`] call may name.
pub const MAX_TRACE_LOOKUP: usize = 1_000;

/// The most projects one [`Storage::last_run_starts`] call may name.
pub const MAX_PROJECT_LOOKUP: usize = 1_000;

/// The most traces one deletion may name.
pub const MAX_TRACE_DELETE: usize = 1_000;

/// What a trace occupies: its runs, projects, receive hours and blobs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TraceFootprint {
    /// The trace.
    pub trace_id: TraceId,
    /// The projects holding its runs.
    pub project_ids: std::collections::BTreeSet<ProjectId>,
    /// Its runs.
    pub run_ids: std::collections::BTreeSet<RunId>,
    /// The unix hours its events were received in.
    pub received_hours: std::collections::BTreeSet<i64>,
    /// Its offloaded payload blobs.
    pub payload_keys: std::collections::BTreeSet<String>,
    /// Its attachment blobs.
    pub attachment_keys: std::collections::BTreeSet<String>,
}

/// What the feedback of deleted runs and traces occupies.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FeedbackFootprint {
    /// The source runs it names (candidate judge traces).
    pub source_runs: std::collections::BTreeSet<RunId>,
    /// The feedback ids.
    pub ids: std::collections::BTreeSet<orrery_core::ids::FeedbackId>,
    /// The unix hours its archive records may be in: every hour from a
    /// row's creation to its last change.
    pub hours: std::collections::BTreeSet<i64>,
}

/// A run named together with its trace, which makes its lookup a
/// primary-key read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RunKey {
    /// The run's trace.
    pub trace_id: TraceId,
    /// The run.
    pub run_id: RunId,
}

/// A stored run's project, start time and id: where its feedback is
/// filed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RunLocation {
    /// The run's project.
    pub project_id: ProjectId,
    /// The run's identity start time.
    pub start_time: Timestamp,
    /// The run.
    pub run_id: RunId,
}

impl RunLocation {
    /// The location of a run read from the store.
    pub fn of(run: &RunSummary) -> Self {
        Self {
            project_id: run.project_id,
            start_time: run.start_time,
            run_id: run.id,
        }
    }
}

/// The stored identity of a run, for completing updates that omit it,
/// placing children that name only their parent, and detecting duplicate
/// creates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredIdentity {
    /// The identity.
    pub identity: RunIdentity,
    /// A start (LangSmith create) was received for it.
    pub has_start: bool,
    /// Latest receive time of this immutable identity.
    pub last_received_at: Timestamp,
    /// The merged `dotted_order`, when one is stored (LangSmith runs).
    pub dotted_order: Option<String>,
}

impl StoredIdentity {
    /// The identity reads by run id show of each run in `identities`: the
    /// one [`orrery_core::run::identity_preference`] selects (a run id
    /// stored under conflicting identities is a producer error).
    pub fn selected(identities: Vec<Self>) -> HashMap<RunId, Self> {
        let rank = |stored: &Self| {
            let id = stored.identity;
            orrery_core::run::identity_preference(
                id.project_id,
                id.trace_id,
                id.run_id,
                id.start_time,
                stored.has_start,
                stored.last_received_at,
            )
        };
        let mut found: HashMap<RunId, Self> = HashMap::new();
        for stored in identities {
            if found
                .get(&stored.identity.run_id)
                .is_none_or(|kept| rank(&stored) > rank(kept))
            {
                found.insert(stored.identity.run_id, stored);
            }
        }
        found
    }
}

/// Trace storage: run events, merged runs, traces, threads, stats and
/// feedback.
#[async_trait]
pub trait Storage: Send + Sync + std::fmt::Debug {
    /// The process-wide clock of `seq` values. Ingest reserves a block per
    /// request from it, and feedback versions come from it, so all values
    /// of a process are unique and increasing.
    fn seq_clock(&self) -> &SeqClock;

    /// Stores `batch` durably, waiting for buffer space when the write
    /// buffer is full (backpressure). Returns once the rows are stored and
    /// visible to reads.
    async fn write(&self, batch: WriteBatch) -> Result<(), StorageError>;

    /// Like [`Storage::write`], but fails with
    /// [`StorageError::Overloaded`] instead of waiting when the buffer is
    /// full, so a server can answer 429/503 at once.
    async fn try_write(&self, batch: WriteBatch) -> Result<(), StorageError>;

    /// The merged state of a run with full payloads (offloaded ones as
    /// previews and pointers), attachments and feedback stats, or `None`. `trace_id`, when
    /// known, makes the lookup a primary-key read. A run id stored under
    /// conflicting identities (a producer error) returns the most recently
    /// changed one.
    async fn get_run(
        &self,
        scope: &WorkspaceScope,
        run_id: RunId,
        trace_id: Option<TraceId>,
    ) -> Result<Option<RunDetail>, StorageError>;

    /// Original metadata for an exact attachment blob of a run, including
    /// retained older uploads of the same name. Legacy signed URLs use
    /// this to verify bytes rather than trusting their current extent.
    async fn attachment_by_blob_key(
        &self,
        scope: &WorkspaceScope,
        run_id: RunId,
        key: &str,
    ) -> Result<Option<Attachment>, StorageError>;

    /// The merged state of several runs, each named with its trace, as
    /// [`Storage::get_run`] returns it (full payloads, attachments,
    /// feedback stats), in no particular order. Runs that are not stored
    /// are absent. At most [`MAX_RUN_LOOKUP`] runs.
    async fn get_runs(
        &self,
        scope: &WorkspaceScope,
        runs: &[RunKey],
    ) -> Result<Vec<RunDetail>, StorageError>;

    /// A page of runs of one or more projects whose start time lies in
    /// the query's range, matching its filter and full-text search, in the
    /// requested order, with payload previews (and feedback stats when
    /// asked). Filters apply to the merged state.
    async fn query_runs(
        &self,
        scope: &WorkspaceScope,
        query: &RunQuery,
    ) -> Result<RunPage, StorageError>;

    /// The runs of one or more projects (up to
    /// [`orrery_core::query::MAX_CHANGED_PROJECTS`]) that received an
    /// event after `query.since` (and at or before `query.until`), in
    /// receive order, whatever their start time: a run that started long
    /// ago and ended just now is found. Serves rule scans, live views and
    /// zombie sweeps. Filters may not use full-text search here.
    async fn changed_runs(
        &self,
        scope: &WorkspaceScope,
        query: &ChangedRunsQuery,
    ) -> Result<Vec<RunSummary>, StorageError>;

    /// A bounded page of selected runs whose parent is not stored, in
    /// rootless traces settled as of the required `query.until` (ADR 0041).
    /// The exclusive `since`, inclusive `until` and seek position apply to
    /// the whole trace's latest selected receive time, then start time and
    /// run-id byte order. Apply the query filter before its limit. Summaries
    /// and positions come from the same read: no materialization may silently
    /// discard a candidate and thereby make a full page appear exhausted.
    async fn settled_orphans(
        &self,
        scope: &WorkspaceScope,
        query: &ChangedRunsQuery,
    ) -> Result<Vec<SettledOrphan>, StorageError>;

    /// A page of a project's threads (turns grouped by `thread_id`: root
    /// runs and the heads of rootless traces) with a turn that started in
    /// the query's range, most recently active first: turn and error
    /// counts, first and last activity, the first input and last output
    /// previews of its root turns, tokens and cost of the model runs in the
    /// turns' traces, and feedback on the thread and its turns.
    async fn query_threads(
        &self,
        scope: &WorkspaceScope,
        project_id: ProjectId,
        query: &ThreadQuery,
    ) -> Result<ThreadPage, StorageError>;

    /// One thread over all its turns, with a page of turns in start order
    /// and the traces of the page's rootless turns, or `None` when the
    /// project has no turn with that thread id. `now` decides `root_state`.
    async fn get_thread(
        &self,
        scope: &WorkspaceScope,
        project_id: ProjectId,
        thread_id: &str,
        query: &ThreadTurnsQuery,
        now: Timestamp,
    ) -> Result<Option<ThreadDetail>, StorageError>;

    /// Statistics of a project over a range of start time: totals and one
    /// bucket per interval (gaps included). Run counts, errors, latency and
    /// first-token percentiles count root runs only when
    /// `query.root_only`; token and cost totals count model runs only.
    async fn project_stats(
        &self,
        scope: &WorkspaceScope,
        project_id: ProjectId,
        query: &StatsQuery,
    ) -> Result<ProjectStats, StorageError>;

    /// The totals of [`Storage::project_stats`] over `range`, without
    /// buckets, so the range may be as long as the project's history.
    async fn project_totals(
        &self,
        scope: &WorkspaceScope,
        project_id: ProjectId,
        range: &TimeRange,
        root_only: bool,
    ) -> Result<StatsBucket, StorageError>;

    /// The latest start time of a run in each of `project_ids` (at most
    /// [`MAX_PROJECT_LOOKUP`]); projects without runs are absent.
    async fn last_run_starts(
        &self,
        scope: &WorkspaceScope,
        project_ids: &[ProjectId],
    ) -> Result<HashMap<ProjectId, Timestamp>, StorageError>;

    /// The tree of a trace, or `None` when no run of it is stored: every
    /// run as a payload-free skeleton in `dotted_order` order, with
    /// placeholders for parents that have not arrived. At most
    /// [`MAX_TRACE_RUNS`] runs (the first in the run order) are returned.
    async fn get_trace(
        &self,
        scope: &WorkspaceScope,
        trace_id: TraceId,
    ) -> Result<Option<TraceTree>, StorageError>;

    /// The trees of several traces, as [`Storage::get_trace`] builds them,
    /// in no particular order; traces without a stored run are absent. At
    /// most [`MAX_TRACE_LOOKUP`] traces, and at most [`MAX_TRACE_RUNS`]
    /// runs over all of them, taken trace by trace in the order of their
    /// ids: when they hold more, the traces that do not fit come back with
    /// their earliest runs only, or not at all (a tree's `run_count` counts
    /// every stored run of its trace).
    async fn get_traces(
        &self,
        scope: &WorkspaceScope,
        trace_ids: &[TraceId],
    ) -> Result<Vec<TraceTree>, StorageError>;

    /// A page of traces (data model 5.7): one summary per trace whose head
    /// lies in the query's projects and range, in the order of its head.
    /// `now` decides `root_state`. A root's arrival can change a trace's
    /// head, and so its project, start time and position in a list.
    async fn query_traces(
        &self,
        scope: &WorkspaceScope,
        query: &TraceQuery,
        now: Timestamp,
    ) -> Result<TracePage, StorageError>;

    /// The facts of `trace_ids` (at most [`MAX_TRACE_LOOKUP`]) over every
    /// run of each, whatever a tree's cap holds. Traces without a stored
    /// run are absent.
    async fn trace_facts(
        &self,
        scope: &WorkspaceScope,
        trace_ids: &[TraceId],
        now: Timestamp,
    ) -> Result<HashMap<TraceId, TraceFacts>, StorageError>;

    /// The rootless traces of a project by their heads' start time, per
    /// bucket and over the range, with those holding an error run.
    async fn project_rootless_counts(
        &self,
        scope: &WorkspaceScope,
        project_id: ProjectId,
        query: &StatsQuery,
    ) -> Result<RootlessCounts, StorageError>;

    /// What each of `trace_ids` (at most [`MAX_TRACE_DELETE`]) occupies;
    /// traces without stored runs are absent.
    async fn trace_footprints(
        &self,
        scope: &WorkspaceScope,
        trace_ids: &[TraceId],
    ) -> Result<Vec<TraceFootprint>, StorageError>;

    /// What the feedback on `run_ids` or naming `trace_ids` occupies.
    async fn feedback_footprint(
        &self,
        scope: &WorkspaceScope,
        trace_ids: &[TraceId],
        run_ids: &[RunId],
    ) -> Result<FeedbackFootprint, StorageError>;

    /// Removes every row of `trace_ids` from the trace store (ClickHouse
    /// mutations, waited for): run events, merged runs, attachments and
    /// the feedback on `run_ids`. Idempotent.
    async fn delete_traces(
        &self,
        scope: &WorkspaceScope,
        trace_ids: &[TraceId],
        run_ids: &[RunId],
    ) -> Result<(), StorageError>;

    /// Removes every row of the workspace from the trace store
    /// (synchronous ClickHouse mutations). Idempotent.
    async fn erase_workspace(&self, scope: &WorkspaceScope) -> Result<(), StorageError>;

    /// Whether the trace store holds any row of the workspace.
    async fn workspace_has_rows(&self, scope: &WorkspaceScope) -> Result<bool, StorageError>;

    /// The stored identities of `run_ids` (at most 10,000), with their
    /// merged `dotted_order`; runs not stored are absent. Used to complete
    /// updates that omit their identity, to place a child that names only
    /// its parent, and to detect duplicate creates.
    async fn run_identities(
        &self,
        scope: &WorkspaceScope,
        run_ids: &[RunId],
    ) -> Result<Vec<StoredIdentity>, StorageError>;

    /// [`Storage::run_identities`] for a write: a request being
    /// acknowledged waits as long as for its writes, not the user-read
    /// deadline, which would turn a busy store into failed ingest.
    async fn ingest_identities(
        &self,
        scope: &WorkspaceScope,
        run_ids: &[RunId],
    ) -> Result<Vec<StoredIdentity>, StorageError>;

    /// Which of `keys`, blob keys of attachments of the runs `run_ids` of
    /// the workspace (at most 10,000 of each), a stored attachment row
    /// points to, in any of its versions: the orphaned-blob sweep deletes
    /// the others.
    async fn referenced_attachment_keys(
        &self,
        scope: &WorkspaceScope,
        run_ids: &[RunId],
        keys: &[String],
    ) -> Result<std::collections::HashSet<String>, StorageError>;

    /// Creates feedback (at most 1,000 entries), idempotently by id: an
    /// entry whose id exists rewrites it with the new content, keeping its
    /// target, the project and start time it is filed under, and its
    /// creation time. A new run entry is filed under its run's project and
    /// start time when the run is stored, else under the project and start
    /// time the entry names (unknown ones are resolved through the run at
    /// read time). Returns the stored rows.
    async fn create_feedback(
        &self,
        scope: &WorkspaceScope,
        entries: Vec<NewFeedback>,
    ) -> Result<Vec<Feedback>, StorageError>;

    /// The rows [`Storage::create_feedback`] would write for `entries`
    /// (at most 1,000), without writing them: stamped (with each entry's
    /// `written` stamp, else a fresh version and now), filed, and keeping
    /// the target, filing and creation time of entries that exist. A
    /// writer that must archive what it writes before storing it (with
    /// [`Storage::write`]) prepares the rows with this.
    async fn prepare_feedback(
        &self,
        scope: &WorkspaceScope,
        entries: Vec<NewFeedback>,
    ) -> Result<Vec<Feedback>, StorageError>;

    /// The rows that apply `change` to the stored entry `id`, stamped
    /// with `stamp` (else a fresh version and now), without writing them;
    /// none when the entry does not exist (or is deleted). An update
    /// rewrites the entry's newest row, as stored (its filing is kept); a
    /// delete tombstones every live row of the id (concurrent first
    /// writes may have filed it twice).
    async fn prepare_feedback_change(
        &self,
        scope: &WorkspaceScope,
        id: FeedbackId,
        change: &FeedbackChange,
        stamp: Option<FeedbackStamp>,
    ) -> Result<Vec<FeedbackWrite>, StorageError>;

    /// One feedback entry, or `None` (also when deleted).
    async fn get_feedback(
        &self,
        scope: &WorkspaceScope,
        id: FeedbackId,
    ) -> Result<Option<Feedback>, StorageError>;

    /// Applies a JSON Merge Patch to an entry; `None` if it does not exist.
    async fn update_feedback(
        &self,
        scope: &WorkspaceScope,
        id: FeedbackId,
        update: &FeedbackUpdate,
    ) -> Result<Option<Feedback>, StorageError>;

    /// Deletes an entry; `false` if it does not exist.
    async fn delete_feedback(
        &self,
        scope: &WorkspaceScope,
        id: FeedbackId,
    ) -> Result<bool, StorageError>;

    /// A page of feedback matching `query`, newest first.
    async fn list_feedback(
        &self,
        scope: &WorkspaceScope,
        query: &FeedbackQuery,
    ) -> Result<Page<Feedback>, StorageError>;

    /// Feedback statistics per key of each run of `runs` (at most
    /// [`MAX_RUN_LOOKUP`]; runs without feedback are absent).
    async fn feedback_stats(
        &self,
        scope: &WorkspaceScope,
        runs: &[RunLocation],
    ) -> Result<HashMap<RunId, FeedbackStats>, StorageError>;

    /// Feedback statistics of a project per key: over the feedback on its
    /// runs (those that started in `range`, when given) and over the
    /// feedback on the project itself.
    async fn project_feedback_stats(
        &self,
        scope: &WorkspaceScope,
        project_id: ProjectId,
        range: Option<&TimeRange>,
    ) -> Result<ProjectFeedbackStats, StorageError>;

    /// The aggregates of each experiment of `query` (at most
    /// [`orrery_core::experiment::MAX_AGGREGATED_EXPERIMENTS`]) over its
    /// runs in the query's range: its root runs that reference an example
    /// (counts, errors, latency percentiles, distinct examples), the sums
    /// of its model runs, its open root runs and last activity, the
    /// feedback on those root runs and on the experiment itself
    /// (restricted to the query's keys). Every experiment of the query is
    /// present, empty when it has nothing.
    async fn experiment_aggregates(
        &self,
        scope: &WorkspaceScope,
        query: &ExperimentsQuery,
    ) -> Result<HashMap<ProjectId, ExperimentAggregates>, StorageError>;

    /// A page of a comparison of experiments: the examples that root runs
    /// of the experiments reference, by example id in byte order, each
    /// with every experiment's earliest root runs for it (their state,
    /// trace rollups and newest feedback per key), and the cursor of the
    /// next page (`docs/contracts/data-model.md` section 11).
    async fn compare_experiments(
        &self,
        scope: &WorkspaceScope,
        query: &ComparisonQuery,
    ) -> Result<ComparisonPage, StorageError>;

    /// Checks that the engine answers.
    async fn ping(&self) -> Result<(), StorageError>;

    /// Stops accepting writes and flushes every buffered write. Called on
    /// graceful shutdown. Returns how many buffered writes could not be
    /// stored (their callers were answered with an error).
    async fn shutdown(&self) -> usize;
}
