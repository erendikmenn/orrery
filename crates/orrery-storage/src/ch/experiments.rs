//! Experiment aggregates and comparisons (`docs/contracts/data-model.md`
//! section 11), from the merged runs and the feedback of experiment
//! projects.
//!
//! - **Aggregates** merge every run of the experiments once, grouped by
//!   project: root runs with a reference example are counted, model runs
//!   summed. Their feedback is joined to those root runs; summary feedback
//!   is the projects' own. The merge reads `runs FINAL` up to a number of
//!   stored rows and `runs_merged` in key order above it ([`Merge`]).
//! - **Comparison pages** find a page of example ids and the keys of
//!   their root runs (start time, run, trace) in one merge of the
//!   experiments' runs; everything else is read by trace from
//!   `run_events` (`traces_runs`, rollups), whose sort key starts with the
//!   trace, so a page costs the same wherever its runs lie in time.

use std::collections::{BTreeMap, HashMap};

use orrery_core::experiment::{
    ComparedRun, ComparisonPage, ComparisonQuery, ComparisonRow, ExperimentAggregates,
    ExperimentRunStats, ExperimentsQuery, FEEDBACK_PREVIEW_CHARS, FeedbackEntry,
    MAX_AGGREGATED_EXPERIMENTS, MAX_FEEDBACK_PER_KEY, MAX_FEEDBACK_PER_PAGE, MAX_FEEDBACK_PER_RUN,
    MAX_RUNS_PER_EXAMPLE, MAX_RUNS_PER_PAGE, PREVIEW_CHARS,
};
use orrery_core::feedback::{Score, StatsAccumulator};
use orrery_core::ids::{ExampleId, FeedbackId, ProjectId, RunId, TraceId, WorkspaceScope};
use orrery_core::time::Timestamp;
use orrery_core::usage::Usd;
use serde::Deserialize;
use uuid::Uuid;

use super::feedback::{NIL_PROJECT, NO_TIME, TABLE, add_stats, stats_sql};
use super::read_rows::parse_status;
use super::sql::{MODEL_TOKEN_SUMS, Params, RUN_ID_KEY, Value};
use super::{ClickHouseStorage, classify, cursor};
use crate::error::StorageError;
use crate::storage::MAX_TRACE_LOOKUP;

const CURSOR_KIND: &str = "cmp1";

/// `cursor` decoded as a comparison cursor and encoded again
/// (`crate::fuzzing`).
#[cfg(feature = "fuzzing")]
pub(super) fn cursor_again(cursor: &str) -> Result<String, StorageError> {
    let after: Uuid = cursor::decode(CURSOR_KIND, cursor)?;
    Ok(cursor::encode(CURSOR_KIND, &after))
}

/// The run aggregates of one experiment.
#[derive(Debug, clickhouse::Row, Deserialize)]
struct RunStatsRow {
    #[serde(with = "clickhouse::serde::uuid")]
    project_id: Uuid,
    run_count: u64,
    error_count: u64,
    latency: Vec<f64>,
    prompt_tokens: u64,
    completion_tokens: u64,
    total_tokens: u64,
    /// NULL when no model run has a cost: unknown, not 0.
    total_cost: Option<i128>,
    example_count: u64,
    open_roots: u64,
    last_activity: i64,
    last_root_end: Option<i64>,
}

/// A summed `Decimal(38, 9)` amount as dollars, saturating at the bounds.
fn usd(nanos: i128) -> Usd {
    Usd::from_nanos(i64::try_from(nanos).unwrap_or(if nanos < 0 { i64::MIN } else { i64::MAX }))
}

impl RunStatsRow {
    fn into_stats(self) -> ExperimentRunStats {
        let counted = self.run_count > 0;
        ExperimentRunStats {
            run_count: self.run_count,
            error_count: self.error_count,
            latency_p50_ms: self
                .latency
                .first()
                .copied()
                .and_then(super::quantiles::answered)
                .filter(|_| counted),
            latency_p99_ms: self
                .latency
                .get(1)
                .copied()
                .and_then(super::quantiles::answered)
                .filter(|_| counted),
            tokens: orrery_core::usage::TokenUsage {
                prompt_tokens: Some(self.prompt_tokens),
                completion_tokens: Some(self.completion_tokens),
                total_tokens: Some(self.total_tokens),
            },
            total_cost: self.total_cost.map(usd),
            example_count: self.example_count,
            open_roots: self.open_roots,
            // The epoch is max() over no rows.
            last_activity: (self.last_activity > 0)
                .then(|| Timestamp::from_micros(self.last_activity)),
            last_root_end: self.last_root_end.map(Timestamp::from_micros),
        }
    }
}

/// Feedback stats of one experiment (on its counted root runs, or
/// `summary`: on itself) and key ([`stats_sql`]).
#[derive(Debug, clickhouse::Row, Deserialize)]
struct FeedbackStatsRow {
    #[serde(with = "clickhouse::serde::uuid")]
    project_id: Uuid,
    summary: u8,
    key: String,
    n: u64,
    scored: u64,
    score_sum: f64,
    errors: u64,
    comments: u64,
    values: Vec<(String, u64)>,
}

impl FeedbackStatsRow {
    fn add_to(&self, stats: &mut StatsAccumulator) {
        add_stats(
            stats,
            &self.key,
            [self.n, self.scored, self.errors, self.comments],
            self.score_sum,
            &self.values,
        );
    }
}

/// The root runs of one experiment for one example of a page.
#[derive(Debug, clickhouse::Row, Deserialize)]
struct PageRow {
    example: String,
    project: String,
    starts: Vec<i64>,
    runs: Vec<String>,
    traces: Vec<String>,
}

/// A compared run as `traces_runs` merges it.
#[derive(Debug, clickhouse::Row, Deserialize)]
struct RunRow {
    trace: String,
    run: String,
    status: String,
    latency_ms: Option<f64>,
    outputs_preview: Option<String>,
    error_preview: Option<String>,
}

/// A feedback entry of a compared run.
#[derive(Debug, clickhouse::Row, Deserialize)]
struct EntryRow {
    run: String,
    key: String,
    id: String,
    score: Option<f64>,
    score_is_bool: u8,
    value: Option<String>,
    comment: Option<String>,
    truncated: u8,
    source_run: Option<String>,
}

fn parse_uuid(text: &str, what: &str) -> Result<Uuid, StorageError> {
    text.parse()
        .map_err(|_| StorageError::Corrupt(format!("{what} is not a UUID")))
}

/// The key of a compared run: where it starts and its trace.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct RunKey {
    start: Timestamp,
    run: RunId,
    trace: TraceId,
}

/// The feedback entries of compared runs, per run and key.
type RunFeedback = HashMap<RunId, BTreeMap<String, Vec<FeedbackEntry>>>;

/// The keys of an example's runs per experiment.
type ExampleKeys = (ExampleId, Vec<(ProjectId, Vec<RunKey>)>);

/// A page's examples with the keys of their runs per experiment.
struct PageKeys {
    rows: Vec<ExampleKeys>,
    next_cursor: Option<String>,
}

/// How a read merges the stored rows of the experiments' runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Merge {
    /// `runs FINAL`: the table engine's merge, which passes the rows of
    /// runs stored in one row through and merges only the others, in
    /// parallel: two to three times faster than grouping, but holding the
    /// finalized states of the whole range at once.
    Final,
    /// `runs_merged`, grouped in key order: a few runs' states at a time,
    /// whatever the range holds.
    Grouped,
}

impl Merge {
    /// The merge for a read of `rows` stored rows that may use `FINAL` up
    /// to `max_final` rows ([`crate::ReadLimits::final_merge_rows`]).
    const fn for_rows(rows: u64, max_final: u64) -> Self {
        if rows <= max_final {
            Self::Final
        } else {
            Self::Grouped
        }
    }

    /// A subquery of the merged runs of `projects` that started in
    /// `[from, to)`, with the columns of `runs_merged` the experiment
    /// reads use: `project_id`, `start_time`, `run_id`, `trace_id`,
    /// `status`, `is_root`, `latency_ms`, `end_time`,
    /// `reference_example_id`, `run_type`, the token and cost columns and
    /// `last_received_at`. Unused columns are not read.
    fn source(self, projects: &str, from: &str, to: &str) -> String {
        let scope = format!(
            "workspace_id = {{ws:UUID}} AND project_id IN {projects} \
             AND start_time >= {from} AND start_time < {to}"
        );
        match self {
            // The flags give status and is_root exactly (migration 0007).
            Self::Final => format!(
                "(SELECT project_id, start_time, run_id, trace_id, status, is_root, \
                   if(isNotNull(f_end), greatest(toUnixTimestamp64Micro(assumeNotNull(f_end)) \
                     - toUnixTimestamp64Micro(start_time), 0) / 1000., NULL) AS latency_ms, \
                   f_end AS end_time, f_ref AS reference_example_id, f_type AS run_type, \
                   f_prompt AS prompt_tokens, f_completion AS completion_tokens, \
                   f_total AS total_tokens, f_cost AS total_cost, last_received_at \
                 FROM ( \
                   SELECT project_id, start_time, run_id, trace_id, last_received_at, \
                     multiIf(has_error = 1, 'error', has_end = 1, 'success', 'pending') AS status, \
                     toUInt8(has_parent = 0) AS is_root, \
                     finalizeAggregation(end_time) AS f_end, \
                     finalizeAggregation(reference_example_id) AS f_ref, \
                     finalizeAggregation(run_type) AS f_type, \
                     finalizeAggregation(prompt_tokens) AS f_prompt, \
                     finalizeAggregation(completion_tokens) AS f_completion, \
                     finalizeAggregation(total_tokens) AS f_total, \
                     finalizeAggregation(total_cost) AS f_cost \
                   FROM runs FINAL WHERE {scope}))"
            ),
            Self::Grouped => {
                format!("(SELECT * FROM runs_merged(workspace_id = {{ws:UUID}}) WHERE {scope})")
            }
        }
    }

    /// The `optimize_aggregation_in_order` setting of the read.
    const fn in_order(self) -> &'static str {
        match self {
            Self::Final => "0",
            Self::Grouped => "1",
        }
    }
}

/// The `key IN` condition of a feedback key filter, or nothing.
fn keys_condition(params: &mut Params, keys: Option<&Vec<String>>) -> String {
    keys.map_or_else(String::new, |keys| {
        let keys = params.bind("Array(String)", Value::TextList(keys.clone()));
        format!(" AND key IN {keys}")
    })
}

impl ClickHouseStorage {
    /// The aggregates of each experiment of `query` (experiments without
    /// runs or feedback get empty ones).
    pub(crate) async fn read_experiment_aggregates(
        &self,
        scope: &WorkspaceScope,
        query: &ExperimentsQuery,
    ) -> Result<HashMap<ProjectId, ExperimentAggregates>, StorageError> {
        query.validate(MAX_AGGREGATED_EXPERIMENTS)?;
        let rows = self.stored_rows(scope, query).await?;
        let merge = Merge::for_rows(rows, self.config.reads.final_merge_rows);
        tracing::debug!(
            experiments = query.project_ids.len(),
            stored_rows = rows,
            merge = ?merge,
            "aggregating experiments"
        );
        let (runs, feedback) = tokio::try_join!(
            self.experiment_run_stats(scope, query, merge),
            self.experiment_feedback_stats(scope, query, merge),
        )?;
        let mut aggregates: HashMap<ProjectId, ExperimentAggregates> = query
            .project_ids
            .iter()
            .map(|id| (*id, ExperimentAggregates::default()))
            .collect();
        for row in runs {
            let id = ProjectId::from_uuid(row.project_id);
            if let Some(entry) = aggregates.get_mut(&id) {
                entry.runs = row.into_stats();
            }
        }
        let mut accumulators: HashMap<(ProjectId, bool), StatsAccumulator> = HashMap::new();
        for row in &feedback {
            let id = ProjectId::from_uuid(row.project_id);
            row.add_to(accumulators.entry((id, row.summary == 1)).or_default());
        }
        for ((id, summary), stats) in accumulators {
            if let Some(entry) = aggregates.get_mut(&id) {
                if summary {
                    entry.feedback.project = stats.finish();
                } else {
                    entry.feedback.runs = stats.finish();
                }
            }
        }
        Ok(aggregates)
    }

    /// The stored rows of the experiments' runs in the query's range: a
    /// count from the primary key, which picks the [`Merge`] of a read.
    async fn stored_rows(
        &self,
        scope: &WorkspaceScope,
        query: &ExperimentsQuery,
    ) -> Result<u64, StorageError> {
        let mut params = Params::default();
        let projects = params.projects(&query.project_ids);
        let from = params.time(query.range.from);
        let to = params.time(query.range.to);
        let sql = format!(
            "SELECT count() FROM runs WHERE workspace_id = {{ws:UUID}} \
             AND project_id IN {projects} AND start_time >= {from} AND start_time < {to}"
        );
        params
            .apply(self.client.query_raw(&sql))
            .param("ws", scope.workspace_id().as_uuid().to_string())
            .fetch_one::<u64>()
            .await
            .map_err(|e| classify(&e))
    }

    /// One merge of the experiments' runs, grouped by experiment.
    async fn experiment_run_stats(
        &self,
        scope: &WorkspaceScope,
        query: &ExperimentsQuery,
        merge: Merge,
    ) -> Result<Vec<RunStatsRow>, StorageError> {
        let mut params = Params::default();
        let projects = params.projects(&query.project_ids);
        let from = params.time(query.range.from);
        let to = params.time(query.range.to);
        let source = merge.source(&projects, &from, &to);
        let latency =
            super::quantiles::aggregate("latency_ms", "quantilesExactInclusive(0.5,0.99)");
        let identity = super::quantiles::IDENTITY;
        let sql = format!(
            "SELECT project_id, \
               countIf(counted) AS run_count, \
               countIf(counted AND status = 'error') AS error_count, \
               {latency} AS latency, \
               {MODEL_TOKEN_SUMS}, \
               sumIf(total_cost, is_model) AS total_cost, \
               uniqExactIf(reference_example_id, counted) AS example_count, \
               countIf(is_root = 1 AND status = 'pending') AS open_roots, \
               toUnixTimestamp64Micro(max(last_received_at)) AS last_activity, \
               toUnixTimestamp64Micro(maxIf(end_time, is_root = 1)) AS last_root_end \
             FROM ( \
               SELECT project_id, status, is_root, latency_ms, prompt_tokens, \
                      completion_tokens, total_tokens, total_cost, reference_example_id, \
                      last_received_at, end_time, {identity} AS sample_identity, \
                      (is_root = 1 AND isNotNull(reference_example_id)) AS counted, \
                      ifNull(run_type IN ('llm', 'embedding'), 0) AS is_model \
               FROM {source}) \
             GROUP BY project_id"
        );
        params
            .apply(self.client.query_raw(&sql))
            .param("ws", scope.workspace_id().as_uuid().to_string())
            .with_setting("optimize_aggregation_in_order", merge.in_order())
            .fetch_all::<RunStatsRow>()
            .await
            .map_err(|e| classify(&e))
    }

    /// The feedback on the experiments' counted root runs and on the
    /// experiments themselves, per experiment, key and value.
    async fn experiment_feedback_stats(
        &self,
        scope: &WorkspaceScope,
        query: &ExperimentsQuery,
        merge: Merge,
    ) -> Result<Vec<FeedbackStatsRow>, StorageError> {
        let mut params = Params::default();
        let projects = params.projects(&query.project_ids);
        let from = params.time(query.range.from);
        let to = params.time(query.range.to);
        let keys = keys_condition(&mut params, query.feedback_keys.as_ref());
        let source = merge.source(&projects, &from, &to);
        // Run feedback is filed under the run's project, or unfiled (the
        // nil project, or the project at the epoch); the join keeps the
        // entries on counted root runs.
        let entries = format!(
            "SELECT r.project_id AS project_id, toUInt8(0) AS summary, f.key AS key, \
               f.value AS value, f.score AS score, f.is_error AS is_error, f.comment AS comment \
             FROM ( \
               SELECT run_id, key, value, score, is_error, comment FROM {TABLE} FINAL \
               WHERE workspace_id = {{ws:UUID}} AND target = 'run' \
                 AND (project_id IN {projects} OR project_id = {NIL_PROJECT}){keys}) AS f \
             INNER JOIN ( \
               SELECT project_id, run_id FROM {source} \
               WHERE is_root = 1 AND isNotNull(reference_example_id)) AS r \
             ON f.run_id = r.run_id \
             UNION ALL \
             SELECT project_id, toUInt8(1) AS summary, key, value, score, is_error, comment \
             FROM {TABLE} FINAL \
             WHERE workspace_id = {{ws:UUID}} AND target = 'project' \
               AND project_id IN {projects} AND run_start_time = {NO_TIME}{keys}"
        );
        let sql = stats_sql("project_id, summary", &entries);
        params
            .apply(self.client.query_raw(&sql))
            .param("ws", scope.workspace_id().as_uuid().to_string())
            .with_setting("optimize_aggregation_in_order", merge.in_order())
            .fetch_all::<FeedbackStatsRow>()
            .await
            .map_err(|e| classify(&e))
    }

    /// The examples of a comparison page, by example id in byte order,
    /// with the keys of each experiment's earliest root runs for them:
    /// one merge of the experiments' runs.
    async fn comparison_keys(
        &self,
        scope: &WorkspaceScope,
        query: &ComparisonQuery,
    ) -> Result<PageKeys, StorageError> {
        let after: Option<Uuid> = query
            .cursor
            .as_deref()
            .map(|c| cursor::decode(CURSOR_KIND, c))
            .transpose()?;
        let experiments = &query.experiments;
        let rows = self.stored_rows(scope, experiments).await?;
        let merge = Merge::for_rows(rows, self.config.reads.final_merge_rows);
        tracing::debug!(
            experiments = experiments.project_ids.len(),
            stored_rows = rows,
            merge = ?merge,
            "reading a comparison page"
        );
        let mut params = Params::default();
        let projects = params.projects(&experiments.project_ids);
        let from = params.time(experiments.range.from);
        let to = params.time(experiments.range.to);
        let source = merge.source(&projects, &from, &to);
        let after = after.map_or_else(String::new, |after| {
            let after = params.bind("UUID", Value::Text(after.to_string()));
            format!(" AND UUIDToNum(assumeNotNull(reference_example_id)) > UUIDToNum({after})")
        });
        let limit = params.bind("UInt32", Value::UInt(u64::from(query.limit) + 1));
        let sql = format!(
            "SELECT toString(example_id) AS example, toString(e.1) AS project, \
               arrayMap(r -> toUnixTimestamp64Micro(r.1), e.2) AS starts, \
               arrayMap(r -> UUIDNumToString(r.2), e.2) AS runs, \
               arrayMap(r -> toString(r.3), e.2) AS traces \
             FROM ( \
               SELECT example_id, groupArray((project_id, runs)) AS experiments \
               FROM ( \
                 SELECT assumeNotNull(reference_example_id) AS example_id, project_id, \
                   groupArraySorted({MAX_RUNS_PER_EXAMPLE})((start_time, {RUN_ID_KEY}, trace_id)) AS runs \
                 FROM {source} \
                 WHERE is_root = 1 AND isNotNull(reference_example_id){after} \
                 GROUP BY example_id, project_id) \
               GROUP BY example_id \
               ORDER BY UUIDToNum(example_id) \
               LIMIT {limit}) \
             ARRAY JOIN experiments AS e \
             ORDER BY UUIDToNum(example_id), project"
        );
        let rows = params
            .apply(self.client.query_raw(&sql))
            .param("ws", scope.workspace_id().as_uuid().to_string())
            .with_setting("optimize_aggregation_in_order", merge.in_order())
            .fetch_all::<PageRow>()
            .await
            .map_err(|e| classify(&e))?;
        page_keys(rows, query.limit)
    }

    /// The rows of a page: each compared run's merged state, rollup and
    /// feedback, read by trace.
    async fn comparison_rows(
        &self,
        scope: &WorkspaceScope,
        query: &ComparisonQuery,
        keys: PageKeys,
    ) -> Result<ComparisonPage, StorageError> {
        let all: Vec<RunKey> = keys
            .rows
            .iter()
            .flat_map(|(_, experiments)| experiments.iter().flat_map(|(_, runs)| runs))
            .copied()
            .collect();
        // The feedback first: it may shorten the page.
        let page_runs: Vec<String> = all.iter().map(|k| k.run.to_string()).collect();
        let entries = self
            .compared_feedback(scope, &query.experiments, &page_runs)
            .await?;
        let (keys, mut feedback, feedback_truncated) = within_feedback_budget(keys, entries);
        let all: Vec<RunKey> = keys
            .rows
            .iter()
            .flat_map(|(_, experiments)| experiments.iter().flat_map(|(_, runs)| runs))
            .copied()
            .collect();
        let mut states: HashMap<RunId, (TraceId, RunRow)> = HashMap::new();
        let mut rollups = super::rollup::Rollups::default();
        for chunk in all.chunks(MAX_TRACE_LOOKUP) {
            let traces = super::runs::unique(chunk.iter().map(|k| k.trace.to_string()));
            let runs: Vec<String> = chunk.iter().map(|k| k.run.to_string()).collect();
            let (found, rolled) = tokio::try_join!(
                self.compared_states(scope, &query.experiments.project_ids, &traces, &runs),
                self.read_rollups(scope, &traces),
            )?;
            for row in found {
                let run = RunId::from_uuid(parse_uuid(&row.run, "run id")?);
                let trace = TraceId::from_uuid(parse_uuid(&row.trace, "trace id")?);
                states.insert(run, (trace, row));
            }
            rollups.extend(rolled);
        }
        let mut rows = Vec::with_capacity(keys.rows.len());
        for (example_id, experiments) in keys.rows {
            let mut runs = Vec::new();
            for (project_id, run_keys) in experiments {
                for key in run_keys {
                    // A run is read by its trace; one stored under
                    // another trace too (a producer error) is left out.
                    let Some(state) = states
                        .get(&key.run)
                        .filter(|(trace, _)| *trace == key.trace)
                        .map(|(_, state)| state)
                    else {
                        continue;
                    };
                    // Compared runs are root runs: their trace's totals.
                    let rollup = rollups.of(key.trace, key.run, true);
                    runs.push(ComparedRun {
                        project_id,
                        run_id: key.run,
                        trace_id: key.trace,
                        status: parse_status(&state.status)?,
                        start_time: key.start,
                        outputs_preview: state.outputs_preview.clone(),
                        error_preview: state.error_preview.clone(),
                        latency_ms: state.latency_ms,
                        tokens: rollup.tokens,
                        cost: rollup.cost,
                        feedback: feedback.remove(&key.run).unwrap_or_default(),
                    });
                }
            }
            rows.push(ComparisonRow { example_id, runs });
        }
        Ok(ComparisonPage {
            rows,
            next_cursor: keys.next_cursor,
            feedback_truncated,
        })
    }

    /// The merged state of the compared runs `runs` of `traces`.
    async fn compared_states(
        &self,
        scope: &WorkspaceScope,
        project_ids: &[ProjectId],
        traces: &[String],
        runs: &[String],
    ) -> Result<Vec<RunRow>, StorageError> {
        let mut params = Params::default();
        let projects = params.projects(project_ids);
        let sql = format!(
            "SELECT toString(trace_id) AS trace, toString(run_id) AS run, status, latency_ms, \
               substringUTF8(outputs, 1, {PREVIEW_CHARS}) AS outputs_preview, \
               substringUTF8(error, 1, {PREVIEW_CHARS}) AS error_preview \
             FROM traces_runs(workspace_id = {{ws:UUID}}, trace_ids = {{traces:Array(UUID)}}) \
             WHERE project_id IN {projects} AND run_id IN {{runs:Array(UUID)}}"
        );
        params
            .apply(self.client.query_raw(&sql))
            .param("ws", scope.workspace_id().as_uuid().to_string())
            .param("traces", traces)
            .param("runs", runs)
            .fetch_all::<RunRow>()
            .await
            .map_err(|e| classify(&e))
    }

    /// The feedback entries of the compared runs `runs` (in page order),
    /// by run id whatever they are filed under, in that order: per run by key, newest first within a key (at most
    /// [`MAX_FEEDBACK_PER_KEY`] per key and [`MAX_FEEDBACK_PER_RUN`] per
    /// run), with their comments and values cut to previews; at most one
    /// more than [`MAX_FEEDBACK_PER_PAGE`] in all.
    async fn compared_feedback(
        &self,
        scope: &WorkspaceScope,
        experiments: &ExperimentsQuery,
        runs: &[String],
    ) -> Result<Vec<(RunId, String, FeedbackEntry)>, StorageError> {
        if runs.is_empty() {
            return Ok(Vec::new());
        }
        let mut params = Params::default();
        let keys = keys_condition(&mut params, experiments.feedback_keys.as_ref());
        let page_limit = MAX_FEEDBACK_PER_PAGE + 1;
        let sql = format!(
            "SELECT toString(run_id) AS run, key, toString(id) AS id, score, score_is_bool, \
               value_preview AS value, comment_preview AS comment, truncated, \
               toString(source_run_id) AS source_run \
             FROM ( \
               SELECT run_id, key, id, score, score_is_bool, source_run_id, created_at, \
                 if(ifNull(length(value) <= {FEEDBACK_PREVIEW_CHARS}, 0), value, NULL) \
                   AS value_preview, \
                 substringUTF8(comment, 1, {FEEDBACK_PREVIEW_CHARS}) AS comment_preview, \
                 toUInt8(ifNull(length(value) > {FEEDBACK_PREVIEW_CHARS}, 0) \
                   OR ifNull(lengthUTF8(comment) > {FEEDBACK_PREVIEW_CHARS}, 0)) AS truncated, \
                 indexOf({{runs:Array(UUID)}}, run_id) AS position \
               FROM {TABLE} FINAL \
               WHERE workspace_id = {{ws:UUID}} AND target = 'run' \
                 AND run_id IN {{runs:Array(UUID)}}{keys} \
               ORDER BY position, key, created_at DESC, id DESC \
               LIMIT {MAX_FEEDBACK_PER_KEY} BY position, key) \
             ORDER BY position, key, created_at DESC, id DESC \
             LIMIT {MAX_FEEDBACK_PER_RUN} BY position \
             LIMIT {page_limit}"
        );
        let rows = params
            .apply(self.client.query_raw(&sql))
            .param("ws", scope.workspace_id().as_uuid().to_string())
            .param("runs", runs)
            .fetch_all::<EntryRow>()
            .await
            .map_err(|e| classify(&e))?;
        rows.into_iter()
            .map(|row| {
                let run = RunId::from_uuid(parse_uuid(&row.run, "feedback run id")?);
                let value = row
                    .value
                    .as_deref()
                    .map(orrery_core::json::parse)
                    .transpose()
                    .map_err(|_| {
                        StorageError::Corrupt("a feedback value is not JSON".to_owned())
                    })?;
                let entry = FeedbackEntry {
                    id: FeedbackId::from_uuid(parse_uuid(&row.id, "feedback id")?),
                    score: row
                        .score
                        .map(|score| Score::from_stored(score, row.score_is_bool == 1)),
                    value,
                    comment: row.comment,
                    truncated: row.truncated == 1,
                    source_run_id: row
                        .source_run
                        .as_deref()
                        .map(|id| parse_uuid(id, "source run id").map(RunId::from_uuid))
                        .transpose()?,
                };
                Ok((run, row.key, entry))
            })
            .collect()
    }

    /// A page of a comparison of experiments.
    pub(crate) async fn read_comparison(
        &self,
        scope: &WorkspaceScope,
        query: &ComparisonQuery,
    ) -> Result<ComparisonPage, StorageError> {
        query.validate()?;
        let keys = self
            .heavy(
                "compare_experiments",
                super::HeavyRead::Aggregate,
                |store| async move { store.comparison_keys(scope, query).await },
            )
            .await?;
        self.bounded(
            "compare_experiment_runs",
            self.comparison_rows(scope, query, keys),
        )
        .await
    }
}

/// The page `keys` within [`MAX_FEEDBACK_PER_PAGE`] feedback entries,
/// given its runs' `entries` in page order (at most one past the budget):
/// it stops before the example of the first entry past the budget; when
/// that is the first example, the page is that example alone, with the
/// entries within the budget (truncated). Returns the page, its entries
/// by run and key, and whether they were truncated.
fn within_feedback_budget(
    mut keys: PageKeys,
    mut entries: Vec<(RunId, String, FeedbackEntry)>,
) -> (PageKeys, RunFeedback, bool) {
    let mut truncated = false;
    if entries.len() > MAX_FEEDBACK_PER_PAGE {
        let row_of: HashMap<RunId, usize> = keys
            .rows
            .iter()
            .enumerate()
            .flat_map(|(row, (_, experiments))| {
                experiments
                    .iter()
                    .flat_map(move |(_, runs)| runs.iter().map(move |key| (key.run, row)))
            })
            .collect();
        let past = entries
            .get(MAX_FEEDBACK_PER_PAGE)
            .and_then(|(run, _, _)| row_of.get(run))
            .copied()
            .unwrap_or(0);
        let rows = keys.rows.len();
        if past > 0 {
            keys.rows.truncate(past);
            entries.retain(|(run, _, _)| row_of.get(run).is_some_and(|row| *row < past));
        } else {
            keys.rows.truncate(1);
            entries.truncate(MAX_FEEDBACK_PER_PAGE);
            truncated = true;
        }
        if keys.rows.len() < rows {
            keys.next_cursor = keys
                .rows
                .last()
                .map(|(example, _)| cursor::encode(CURSOR_KIND, &example.as_uuid()));
        }
    }
    let mut feedback = RunFeedback::new();
    for (run, key, entry) in entries {
        feedback
            .entry(run)
            .or_default()
            .entry(key)
            .or_default()
            .push(entry);
    }
    (keys, feedback, truncated)
}

/// The page of `rows` (at most `limit` examples, and at most
/// [`MAX_RUNS_PER_PAGE`] runs over them, but at least one example), in
/// example order, and the cursor after it.
fn page_keys(rows: Vec<PageRow>, limit: u32) -> Result<PageKeys, StorageError> {
    let mut examples: Vec<ExampleKeys> = Vec::new();
    for row in rows {
        let example = ExampleId::from_uuid(parse_uuid(&row.example, "example id")?);
        let project = ProjectId::from_uuid(parse_uuid(&row.project, "project id")?);
        if row.starts.len() != row.runs.len() || row.runs.len() != row.traces.len() {
            return Err(StorageError::Corrupt(
                "comparison keys of unequal lengths".to_owned(),
            ));
        }
        let mut keys = Vec::with_capacity(row.runs.len());
        for ((start, run), trace) in row.starts.iter().zip(&row.runs).zip(&row.traces) {
            keys.push(RunKey {
                start: Timestamp::from_micros(*start),
                run: RunId::from_uuid(parse_uuid(run, "run id")?),
                trace: TraceId::from_uuid(parse_uuid(trace, "trace id")?),
            });
        }
        keys.sort_unstable();
        match examples.last_mut() {
            Some((last, experiments)) if *last == example => experiments.push((project, keys)),
            _ => examples.push((example, vec![(project, keys)])),
        }
    }
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    let mut more = examples.len() > limit;
    examples.truncate(limit);
    let mut taken = 0;
    let mut runs = 0;
    for (_, experiments) in &examples {
        let count: usize = experiments.iter().map(|(_, keys)| keys.len()).sum();
        if taken > 0 && runs + count > MAX_RUNS_PER_PAGE {
            more = true;
            break;
        }
        runs += count;
        taken += 1;
    }
    examples.truncate(taken);
    let next_cursor = if more {
        examples
            .last()
            .map(|(example, _)| cursor::encode(CURSOR_KIND, &example.as_uuid()))
    } else {
        None
    };
    Ok(PageKeys {
        rows: examples,
        next_cursor,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page_row(example: u128, project: u128, runs: &[u128]) -> PageRow {
        PageRow {
            example: Uuid::from_u128(example).to_string(),
            project: Uuid::from_u128(project).to_string(),
            starts: runs
                .iter()
                .map(|r| i64::try_from(*r).unwrap_or(0))
                .rev()
                .collect(),
            runs: runs
                .iter()
                .rev()
                .map(|r| Uuid::from_u128(*r).to_string())
                .collect(),
            traces: runs
                .iter()
                .rev()
                .map(|r| Uuid::from_u128(*r).to_string())
                .collect(),
        }
    }

    fn entries(runs: &[(u128, usize)]) -> Vec<(RunId, String, FeedbackEntry)> {
        runs.iter()
            .flat_map(|(run, count)| {
                (0..*count).map(move |_| {
                    (
                        RunId::from_uuid(Uuid::from_u128(*run)),
                        "k".to_owned(),
                        FeedbackEntry {
                            id: FeedbackId::new_v7(),
                            score: None,
                            value: None,
                            comment: None,
                            truncated: false,
                            source_run_id: None,
                        },
                    )
                })
            })
            .collect()
    }

    #[test]
    fn pages_stop_before_the_example_past_the_feedback_budget() {
        let rows = || {
            vec![
                page_row(1, 10, &[101]),
                page_row(2, 10, &[102]),
                page_row(3, 10, &[103]),
            ]
        };
        // Within the budget: the page and its entries are kept.
        let (page, feedback, truncated) = within_feedback_budget(
            page_keys(rows(), 2).unwrap(),
            entries(&[(101, 3), (102, 4)]),
        );
        assert_eq!((page.rows.len(), truncated), (2, false));
        let run = |n: u128| RunId::from_uuid(Uuid::from_u128(n));
        assert_eq!(feedback[&run(102)]["k"].len(), 4);
        // Past it at the second example: the page stops before it.
        let over = MAX_FEEDBACK_PER_PAGE - 10;
        let (page, feedback, truncated) = within_feedback_budget(
            page_keys(rows(), 3).unwrap(),
            entries(&[(101, over), (102, 11)]),
        );
        assert_eq!((page.rows.len(), truncated), (1, false));
        assert!(!feedback.contains_key(&run(102)));
        let after: Uuid =
            cursor::decode(CURSOR_KIND, page.next_cursor.as_deref().unwrap()).unwrap();
        assert_eq!(after, Uuid::from_u128(1));
        // Past it within the first example: that example alone, truncated.
        let (page, feedback, truncated) = within_feedback_budget(
            page_keys(rows(), 3).unwrap(),
            entries(&[(101, MAX_FEEDBACK_PER_PAGE + 1)]),
        );
        assert_eq!((page.rows.len(), truncated), (1, true));
        assert_eq!(feedback[&run(101)]["k"].len(), MAX_FEEDBACK_PER_PAGE);
        assert!(page.next_cursor.is_some());
    }

    #[test]
    fn pages_group_runs_by_example_and_sort_them() {
        let rows = vec![
            page_row(1, 10, &[3, 4]),
            page_row(1, 11, &[5]),
            page_row(2, 10, &[6]),
            page_row(3, 10, &[7]),
        ];
        let page = page_keys(rows, 2).unwrap();
        assert_eq!(page.rows.len(), 2);
        let (example, experiments) = &page.rows[0];
        assert_eq!(example.as_uuid(), Uuid::from_u128(1));
        assert_eq!(experiments.len(), 2);
        let starts: Vec<i64> = experiments[0]
            .1
            .iter()
            .map(|k| k.start.as_micros())
            .collect();
        assert_eq!(starts, [3, 4]);
        let after: Uuid =
            cursor::decode(CURSOR_KIND, page.next_cursor.as_deref().unwrap()).unwrap();
        assert_eq!(after, Uuid::from_u128(2));
        // The last page has no cursor.
        let last = page_keys(vec![page_row(1, 10, &[3])], 2).unwrap();
        assert_eq!(last.next_cursor, None);
    }

    #[test]
    fn pages_stop_at_the_run_cap_but_hold_one_example() {
        let many: Vec<u128> = (1..=u128::try_from(MAX_RUNS_PER_PAGE).unwrap()).collect();
        let page = page_keys(vec![page_row(1, 10, &many), page_row(2, 10, &[1])], 5).unwrap();
        assert_eq!(page.rows.len(), 1);
        assert!(page.next_cursor.is_some());
        let bigger: Vec<u128> = (1..=u128::try_from(MAX_RUNS_PER_PAGE + 1).unwrap()).collect();
        let page = page_keys(vec![page_row(1, 10, &bigger)], 5).unwrap();
        assert_eq!(page.rows.len(), 1);
        assert_eq!(page.next_cursor, None);
    }

    #[test]
    fn small_reads_merge_with_final_and_large_ones_in_key_order() {
        assert_eq!(Merge::for_rows(300, 300), Merge::Final);
        assert_eq!(Merge::for_rows(301, 300), Merge::Grouped);
        let final_source = Merge::Final.source("(p)", "f", "t");
        assert!(final_source.contains("FROM runs FINAL WHERE workspace_id = {ws:UUID}"));
        assert!(final_source.contains("start_time >= f AND start_time < t"));
        let grouped = Merge::Grouped.source("(p)", "f", "t");
        assert!(grouped.contains("FROM runs_merged(workspace_id = {ws:UUID})"));
        assert_eq!(Merge::Final.in_order(), "0");
        assert_eq!(Merge::Grouped.in_order(), "1");
    }

    #[test]
    fn unequal_key_arrays_are_corrupt() {
        let mut row = page_row(1, 10, &[3, 4]);
        row.traces.pop();
        assert!(page_keys(vec![row], 5).is_err());
    }
}
