//! Trace summaries (`docs/contracts/data-model.md` section 5.7): the facts
//! of a trace, read apart from its runs.
//!
//! A trace has no row of its own, and whether it has a root is only known
//! over all of it, in every project and at every start time. So a query
//! works in two steps. `candidate_bounds` lists the traces with a run in
//! the query's projects and range, with the earliest and latest start of
//! those runs, from the raw rows of `runs` (a filter or search joins as a
//! semi-join on the trace). A head in scope is one of those runs, so these
//! bound its start. The traces are then read whole, most promising first,
//! until no other can reach the page. A trace's shape never depends on a
//! cap on its runs.

use std::collections::HashMap;

use orrery_core::feedback::FeedbackStats;
use orrery_core::ids::{ProjectId, RunId, TraceId, WorkspaceScope};
use orrery_core::query::{SortDirection, TimeRange};
use orrery_core::run::RunSummary;
use orrery_core::stats::{RootlessCounts, StatsQuery};
use orrery_core::time::Timestamp;
use orrery_core::trace::{
    HeadRun, RootState, SPAN_FLAG_REMOTE, SPAN_FLAG_REMOTE_KNOWN, TraceFacts, TracePage,
    TraceQuery, TraceSummary, head_of, remote_parent, root_state,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::query::{USE_ROLLUPS_SETTINGS, filter_needs_rollups, rolled_select};
use super::read_rows::{SUMMARY_COLUMNS, SummaryRow};
use super::rollup::SELECTION_ORDER;
use super::sql::{Params, SearchScope, Value, compile_filter, search_runs};
use super::{ClickHouseStorage, classify, cursor};
use crate::error::StorageError;
use crate::storage::{MAX_TRACE_LOOKUP, RunLocation};

const CURSOR_KIND: &str = "traces1";

/// How many traces one whole-trace read names.
const TRACES_PER_QUERY: usize = MAX_TRACE_LOOKUP;

/// How many candidates the first scan lists; each further scan lists four
/// times as many, up to [`MAX_WINDOW`]. Nearly every page ends in the first.
const FIRST_WINDOW: u64 = 1_024;
const MAX_WINDOW: u64 = 262_144;

/// `HAVING` of `runs_merged` rows grouped by trace: what a read of rootless
/// traces keeps. A root row alone rules a trace out, unless a run has two
/// rows here: a losing identity may hold no parent, and only the trace's
/// selected runs say whether it has a root.
const MAY_BE_ROOTLESS: &str = "HAVING max(is_root) = 0 OR count() > uniqExact(run_id)";

/// The position after the last trace of a page.
#[derive(Serialize, Deserialize)]
struct Position {
    /// The direction the cursor was issued for.
    direction: SortDirection,
    start_time: i64,
    run_id: Uuid,
}

/// The selected run of every run id of the traces `traces` names (a SQL
/// set: a subquery, or a parameter), with the columns a trace's shape
/// needs. The trace is the sort key's prefix of `run_events`, so each trace
/// is one key range, and no payload is read: a run failed when any event
/// provided an error, since nulls never overwrite values.
fn selected_runs(traces: &str) -> String {
    format!(
        "SELECT * FROM (SELECT project_id, start_time, trace_id, run_id, \
           max(kind = 'start') AS has_start, max(received_at) AS last_received_at, \
           argMaxIf(parent_run_id, k, isNotNull(parent_run_id)) AS parent_run_id, \
           argMaxIf(thread_id, k, isNotNull(thread_id)) AS thread_id, \
           argMaxIf(first_token_time, k, isNotNull(first_token_time)) AS first_token_time, \
           max(isNotNull(error)) AS failed \
         FROM ( \
           SELECT *, (toUInt8(kind != 'heartbeat'), event_time, toUInt8(kind), seq, \
                      UUIDToNum(event_id)) AS k \
           FROM run_events \
           WHERE workspace_id = {{ws:UUID}} AND trace_id IN {traces}) \
         GROUP BY project_id, start_time, trace_id, run_id) \
         ORDER BY {SELECTION_ORDER} LIMIT 1 BY trace_id, run_id"
    )
}

/// The shape of every trace `traces` names, one [`ShapeRow`] each. A run's
/// parent is stored when a selected run of the trace has its id. Sibling
/// order is `(start_time, run_id)`; `UUIDToNum` sorts like the text form.
pub(super) fn shapes_sql(traces: &str, having: &str) -> String {
    let selected = selected_runs(traces);
    format!(
        "WITH sel AS ({selected}) \
         SELECT trace_id, count() AS run_count, countIf(failed = 1) AS error_run_count, \
           countIf(isNull(parent_run_id)) AS root_count, \
           max(last_received_at) AS last_received, min(first_token_time) AS first_token, \
           argMin(run_id, sibling) AS first_run, argMin(project_id, sibling) AS first_project, \
           argMin(start_time, sibling) AS first_start, \
           argMinIf(run_id, sibling, isNull(parent_run_id)) AS root_run, \
           argMinIf(project_id, sibling, isNull(parent_run_id)) AS root_project, \
           argMinIf(start_time, sibling, isNull(parent_run_id)) AS root_start, \
           countIf(unparented) AS unparented_count, \
           argMinIf(run_id, sibling, unparented) AS top_run, \
           argMinIf(project_id, sibling, unparented) AS top_project, \
           argMinIf(start_time, sibling, unparented) AS top_start, \
           argMinIf(thread_id, sibling, isNotNull(thread_id)) AS thread \
         FROM (SELECT *, (start_time, UUIDToNum(run_id)) AS sibling, \
                 isNotNull(parent_run_id) AND (trace_id, assumeNotNull(parent_run_id)) \
                   NOT IN (SELECT trace_id, run_id FROM sel) AS unparented \
               FROM sel) \
         GROUP BY trace_id {having}"
    )
}

/// The full selected identity `(project_id, start_time, trace_id, run_id)`
/// plus its trace's latest selected receive time, of every run whose
/// parent is not stored, in traces `traces` names (a
/// SQL set) that have no root and are settled: no
/// run of the trace was received after `settled` (ADR 0041). With
/// `received_from`, only traces whose latest receive time is at or after
/// it. Read over each whole trace, as a trace's shape is.
pub(super) fn parent_missing_sql(
    traces: &str,
    settled: &str,
    received_from: Option<&str>,
) -> String {
    let selected = selected_runs(traces);
    let from = received_from
        .map(|from| format!(" AND max(last_received_at) >= {from}"))
        .unwrap_or_default();
    format!(
        "SELECT project_id, start_time, trace_id, run_id, trace_latest_received FROM ( \
           WITH sel AS ({selected}), \
             quiet AS (SELECT trace_id, max(last_received_at) AS trace_latest_received \
               FROM sel GROUP BY trace_id \
               HAVING countIf(isNull(parent_run_id)) = 0 \
                 AND max(last_received_at) <= {settled}{from}) \
           SELECT sel.project_id, sel.start_time, sel.trace_id, sel.run_id, \
             quiet.trace_latest_received FROM sel INNER JOIN quiet USING (trace_id) \
           WHERE isNotNull(parent_run_id) \
             AND (trace_id, assumeNotNull(parent_run_id)) NOT IN (SELECT trace_id, run_id FROM sel))"
    )
}

/// The traces with a run in `range` (conditions on the raw rows of `runs`)
/// none of whose runs in it is a root: the candidates of
/// [`parent_missing_sql`] for a root-only listing of that range.
pub(super) fn rootless_in_range(range: &str) -> String {
    format!(
        "(SELECT trace_id FROM ( \
           SELECT trace_id, run_id, max(has_parent) AS parented FROM runs \
           WHERE workspace_id = {{ws:UUID}} AND {range} GROUP BY trace_id, run_id) \
         GROUP BY trace_id HAVING min(parented) = 1)"
    )
}

/// One trace, read whole.
#[derive(Debug, clickhouse::Row, Deserialize)]
struct ShapeRow {
    #[serde(with = "clickhouse::serde::uuid")]
    trace_id: Uuid,
    run_count: u64,
    error_run_count: u64,
    root_count: u64,
    last_received: i64,
    first_token: Option<i64>,
    #[serde(with = "clickhouse::serde::uuid")]
    first_run: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    first_project: Uuid,
    first_start: i64,
    #[serde(with = "clickhouse::serde::uuid")]
    root_run: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    root_project: Uuid,
    root_start: i64,
    unparented_count: u64,
    #[serde(with = "clickhouse::serde::uuid")]
    top_run: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    top_project: Uuid,
    top_start: i64,
    thread: Option<String>,
}

/// What a whole-trace read says of a trace.
#[derive(Clone, Debug)]
pub(super) struct Shape {
    pub trace_id: TraceId,
    pub head: HeadRun,
    pub has_root: bool,
    pub run_count: u64,
    pub error_run_count: u64,
    pub last_received_at: Timestamp,
    pub first_token_time: Option<Timestamp>,
    /// The thread id of the first run that has one.
    pub thread_id: Option<String>,
}

fn head_run(run: Uuid, project: Uuid, start: i64) -> HeadRun {
    HeadRun {
        run_id: RunId::from_uuid(run),
        project_id: ProjectId::from_uuid(project),
        start_time: Timestamp::from_micros(start),
    }
}

impl ShapeRow {
    fn into_shape(self) -> Shape {
        let has_root = self.root_count > 0;
        let head = head_of(
            has_root.then(|| head_run(self.root_run, self.root_project, self.root_start)),
            (self.unparented_count > 0)
                .then(|| head_run(self.top_run, self.top_project, self.top_start)),
            head_run(self.first_run, self.first_project, self.first_start),
        );
        Shape {
            trace_id: TraceId::from_uuid(self.trace_id),
            head,
            has_root,
            run_count: self.run_count,
            error_run_count: self.error_run_count,
            last_received_at: Timestamp::from_micros(self.last_received),
            first_token_time: self.first_token.map(Timestamp::from_micros),
            thread_id: self.thread,
        }
    }
}

impl Shape {
    /// The order of heads in a list.
    pub(super) fn key(&self) -> (i64, Uuid) {
        (self.head.start_time.as_micros(), self.head.run_id.as_uuid())
    }

    fn state(&self, now: Timestamp) -> RootState {
        root_state(self.has_root, self.last_received_at, now)
    }
}

/// A trace with a run in scope, and the first and last start of those runs.
#[derive(Debug, clickhouse::Row, Deserialize)]
struct BoundRow {
    #[serde(with = "clickhouse::serde::uuid")]
    trace_id: Uuid,
    first_start: i64,
    last_start: i64,
}

/// How many runs of a trace have no stored parent, and how many of those
/// carry both remote flags.
#[derive(Debug, clickhouse::Row, Deserialize)]
struct RemoteRow {
    #[serde(with = "clickhouse::serde::uuid")]
    trace_id: Uuid,
    unparented: u64,
    remote: u64,
}

fn is_after(direction: SortDirection, key: (i64, Uuid), position: (i64, Uuid)) -> bool {
    match direction {
        SortDirection::Asc => key > position,
        SortDirection::Desc => key < position,
    }
}

/// The part of a trace query every window of the scan shares.
struct Scan {
    /// A `WITH` clause the scan needs (usage filters), or nothing.
    prefix: String,
    /// The `FROM` and `WHERE` of the runs in scope, past the cursor.
    source: String,
    /// `HAVING` of the trace groups.
    having: &'static str,
    params: Params,
    rollups: bool,
}

/// The conditions of a trace query's scan. The cursor's bound applies to
/// the runs scanned, not to what a filter may match: a head past the
/// cursor is one of the runs past it, whichever run matched.
fn scan(query: &TraceQuery, position: Option<(i64, Uuid)>) -> Result<Scan, StorageError> {
    let mut params = Params::default();
    let projects = params.projects(&query.project_ids);
    let from = params.time(query.time_range.from);
    let to = params.time(query.time_range.to);
    let range = format!("project_id IN {projects} AND start_time >= {from} AND start_time < {to}");
    let search_scope = SearchScope {
        projects,
        from,
        to,
        range: query.time_range,
    };
    let mut matching = Vec::new();
    if let Some(filter) = &query.filter {
        matching.push(compile_filter(&mut params, filter, Some(&search_scope))?);
    }
    if let Some(text) = &query.search {
        matching.push(search_runs(&mut params, &search_scope, text));
    }
    let rollups = filter_needs_rollups(query.filter.as_ref());
    let mut conditions = vec![range.clone()];
    let mut prefix = String::new();
    if !matching.is_empty() {
        let matching = matching.join(" AND ");
        conditions.push(if rollups {
            let (cte, select) = rolled_select(&range, false);
            prefix = cte;
            format!("trace_id IN (SELECT trace_id FROM ({select}) WHERE {matching})")
        } else {
            format!(
                "trace_id IN (SELECT trace_id FROM runs_merged(workspace_id = {{ws:UUID}}) \
                 WHERE {range} AND {matching})"
            )
        });
    }
    if let Some((start, _)) = position {
        let bound = match query.sort.direction {
            SortDirection::Asc => ">=",
            SortDirection::Desc => "<=",
        };
        let start = params.time(Timestamp::from_micros(start));
        conditions.push(format!("start_time {bound} {start}"));
    }
    // A trace with a selected root can only read `present` or leave the
    // list, so a query for rootless traces need not read it. `is_root`
    // takes the merge; the bare scan reads the raw rows of `runs`.
    let rootless_only = !query.wants(RootState::Present);
    let (source, having) = if rootless_only {
        (
            "runs_merged(workspace_id = {ws:UUID}) WHERE ",
            MAY_BE_ROOTLESS,
        )
    } else {
        ("runs WHERE workspace_id = {ws:UUID} AND ", "")
    };
    Ok(Scan {
        prefix,
        source: format!("{source}{}", conditions.join(" AND ")),
        having,
        params,
        rollups,
    })
}

impl ClickHouseStorage {
    /// The next window of candidates of a scan: the traces whose best
    /// possible head sorts first. `after` is the last trace of the window
    /// before.
    async fn candidate_bounds(
        &self,
        scope: &WorkspaceScope,
        scan: &Scan,
        direction: SortDirection,
        after: Option<(i64, Uuid)>,
        window: u64,
    ) -> Result<Vec<BoundRow>, StorageError> {
        let mut params = scan.params.clone();
        let (bound, order, cmp) = match direction {
            SortDirection::Asc => ("first_start", "ASC", ">"),
            SortDirection::Desc => ("last_start", "DESC", "<"),
        };
        let next = after.map_or_else(
            || "1".to_owned(),
            |(value, trace)| {
                let value = params.bind("Int64", Value::Int(value));
                let trace = params.bind("UUID", Value::Text(trace.to_string()));
                format!("({bound}, UUIDToNum(trace_id)) {cmp} ({value}, UUIDToNum({trace}))")
            },
        );
        let limit = params.bind("UInt64", Value::UInt(window));
        let sql = format!(
            "{prefix} SELECT trace_id, first_start, last_start FROM ( \
               SELECT trace_id, toUnixTimestamp64Micro(min(start_time)) AS first_start, \
                 toUnixTimestamp64Micro(max(start_time)) AS last_start \
               FROM {source} GROUP BY trace_id {having}) \
             WHERE {next} ORDER BY {bound} {order}, UUIDToNum(trace_id) {order} LIMIT {limit}",
            prefix = scan.prefix,
            source = scan.source,
            having = scan.having,
        );
        let mut request = params
            .apply(self.client.query_raw(&sql))
            .param("ws", scope.workspace_id().as_uuid().to_string());
        if scan.rollups {
            for (name, value) in USE_ROLLUPS_SETTINGS {
                request = request.with_setting(name, value);
            }
        }
        request
            .fetch_all::<BoundRow>()
            .await
            .map_err(|e| classify(&e))
    }

    /// The shapes of `traces`, each read whole; traces without a stored
    /// run are absent.
    pub(super) async fn trace_shapes(
        &self,
        scope: &WorkspaceScope,
        traces: &[String],
    ) -> Result<Vec<Shape>, StorageError> {
        let mut shapes = Vec::with_capacity(traces.len());
        for chunk in traces.chunks(TRACES_PER_QUERY) {
            let rows = self
                .client
                .query_raw(&shapes_sql("{traces:Array(UUID)}", ""))
                .param("ws", scope.workspace_id().as_uuid().to_string())
                .param("traces", chunk)
                .fetch_all::<ShapeRow>()
                .await
                .map_err(|e| classify(&e))?;
            shapes.extend(rows.into_iter().map(ShapeRow::into_shape));
        }
        Ok(shapes)
    }

    /// The shapes of the rootless traces with a run in `projects` and
    /// `range`, in one read: a trace with a root there is not one, so only
    /// the others are read whole. The caller keeps those whose head is in
    /// scope.
    ///
    /// A losing identity with no parent still hides its trace when the run's
    /// selected identity lies outside `projects` and `range`: nothing in
    /// scope shows the conflict (`docs/contracts/data-model.md` section 14).
    pub(super) async fn rootless_shapes(
        &self,
        scope: &WorkspaceScope,
        projects: &[ProjectId],
        range: &TimeRange,
    ) -> Result<Vec<Shape>, StorageError> {
        let mut params = Params::default();
        let projects = params.projects(projects);
        let from = params.time(range.from);
        let to = params.time(range.to);
        let candidates = format!(
            "(SELECT trace_id FROM runs_merged(workspace_id = {{ws:UUID}}) \
             WHERE project_id IN {projects} AND start_time >= {from} AND start_time < {to} \
             GROUP BY trace_id {MAY_BE_ROOTLESS})"
        );
        self.read_shapes(
            params
                .apply(
                    self.client
                        .query_raw(&shapes_sql(&candidates, "HAVING root_count = 0")),
                )
                .param("ws", scope.workspace_id().as_uuid().to_string()),
        )
        .await
    }

    /// The shapes a [`shapes_sql`] query returns.
    pub(super) async fn read_shapes(
        &self,
        query: clickhouse::query::Query,
    ) -> Result<Vec<Shape>, StorageError> {
        let rows = query
            .fetch_all::<ShapeRow>()
            .await
            .map_err(|e| classify(&e))?;
        Ok(rows.into_iter().map(ShapeRow::into_shape).collect())
    }

    /// Per rootless trace of `traces`, how many of its runs have no stored
    /// parent and how many of those carry both remote flags. `attributes`
    /// is only in `run_events`, so a page's traces alone read it.
    async fn remote_counts(
        &self,
        scope: &WorkspaceScope,
        traces: &[String],
    ) -> Result<HashMap<TraceId, (u64, u64)>, StorageError> {
        if traces.is_empty() {
            return Ok(HashMap::new());
        }
        let both = SPAN_FLAG_REMOTE | SPAN_FLAG_REMOTE_KNOWN;
        let sql = format!(
            "WITH sel AS ( \
               SELECT * FROM (SELECT project_id, start_time, trace_id, run_id, \
                 max(kind = 'start') AS has_start, max(received_at) AS last_received_at, \
                 argMaxIf(parent_run_id, k, isNotNull(parent_run_id)) AS parent_run_id, \
                 argMaxIf(attributes, k, isNotNull(attributes)) AS attributes \
               FROM (SELECT *, (toUInt8(kind != 'heartbeat'), event_time, toUInt8(kind), seq, \
                                UUIDToNum(event_id)) AS k \
                     FROM run_events \
                     WHERE workspace_id = {{ws:UUID}} AND trace_id IN {{traces:Array(UUID)}}) \
               GROUP BY project_id, start_time, trace_id, run_id) \
               ORDER BY {SELECTION_ORDER} LIMIT 1 BY trace_id, run_id) \
             SELECT trace_id, count() AS unparented, \
               countIf(bitAnd(JSONExtractUInt(ifNull(attributes, ''), 'flags'), {both}) = {both}) \
                 AS remote \
             FROM sel \
             WHERE isNotNull(parent_run_id) AND (trace_id, assumeNotNull(parent_run_id)) \
               NOT IN (SELECT trace_id, run_id FROM sel) \
             GROUP BY trace_id"
        );
        let mut counts = HashMap::with_capacity(traces.len());
        for chunk in traces.chunks(TRACES_PER_QUERY) {
            let rows = self
                .client
                .query_raw(&sql)
                .param("ws", scope.workspace_id().as_uuid().to_string())
                .param("traces", chunk)
                .fetch_all::<RemoteRow>()
                .await
                .map_err(|e| classify(&e))?;
            counts.extend(
                rows.into_iter()
                    .map(|r| (TraceId::from_uuid(r.trace_id), (r.unparented, r.remote))),
            );
        }
        Ok(counts)
    }

    /// The list columns of `heads`, keyed by identity.
    pub(super) async fn head_summaries(
        &self,
        scope: &WorkspaceScope,
        heads: &[HeadRun],
    ) -> Result<HashMap<(ProjectId, Timestamp, RunId), RunSummary>, StorageError> {
        let (Some(from), Some(to)) = (
            heads.iter().map(|h| h.start_time).min(),
            heads.iter().map(|h| h.start_time).max(),
        ) else {
            return Ok(HashMap::new());
        };
        let mut params = Params::default();
        let mut projects: Vec<ProjectId> = heads.iter().map(|h| h.project_id).collect();
        projects.sort_unstable();
        projects.dedup();
        let projects = params.projects(&projects);
        let from = params.time(from);
        let to = params.time(to);
        let runs: Vec<String> = heads.iter().map(|h| h.run_id.to_string()).collect();
        let runs = params.bind("Array(UUID)", Value::TextList(runs));
        let sql = format!(
            "SELECT {SUMMARY_COLUMNS} FROM runs_merged(workspace_id = {{ws:UUID}}) \
             WHERE project_id IN {projects} AND start_time >= {from} AND start_time <= {to} \
               AND run_id IN {runs}"
        );
        let rows = params
            .apply(self.client.query_raw(&sql))
            .param("ws", scope.workspace_id().as_uuid().to_string())
            .fetch_all::<SummaryRow>()
            .await
            .map_err(|e| classify(&e))?;
        rows.into_iter()
            .map(|row| {
                let run = row.into_summary()?;
                Ok(((run.project_id, run.start_time, run.id), run))
            })
            .collect()
    }

    /// The summaries of `shapes`, in their order.
    pub(super) async fn trace_summaries(
        &self,
        scope: &WorkspaceScope,
        shapes: Vec<Shape>,
        now: Timestamp,
    ) -> Result<Vec<TraceSummary>, StorageError> {
        if shapes.is_empty() {
            return Ok(Vec::new());
        }
        let traces: Vec<String> = shapes.iter().map(|s| s.trace_id.to_string()).collect();
        let rootless: Vec<String> = shapes
            .iter()
            .filter(|s| !s.has_root)
            .map(|s| s.trace_id.to_string())
            .collect();
        let heads: Vec<HeadRun> = shapes.iter().map(|s| s.head).collect();
        let locations: Vec<RunLocation> = heads
            .iter()
            .map(|head| RunLocation {
                project_id: head.project_id,
                start_time: head.start_time,
                run_id: head.run_id,
            })
            .collect();
        let (remote, totals, mut runs, mut feedback) = tokio::try_join!(
            self.remote_counts(scope, &rootless),
            self.trace_totals(scope, &traces),
            self.head_summaries(scope, &heads),
            self.run_feedback_stats(scope, &locations),
        )?;
        let mut summaries = Vec::with_capacity(shapes.len());
        for shape in shapes {
            let head = shape.head;
            // The trace store erases nothing, a deleted project's runs
            // included, but an insert reaches `runs` just after `run_events`.
            let Some(run) = runs.remove(&(head.project_id, head.start_time, head.run_id)) else {
                continue;
            };
            let total = totals.get(&shape.trace_id).copied().unwrap_or_default();
            let (unparented, remote_runs) =
                remote.get(&shape.trace_id).copied().unwrap_or_default();
            let root = shape.has_root;
            summaries.push(TraceSummary {
                trace_id: shape.trace_id,
                project_id: head.project_id,
                head_run_id: head.run_id,
                name: run.name,
                run_type: run.run_type,
                start_time: head.start_time,
                root_state: shape.state(now),
                remote_parent: remote_parent(root, unparented, remote_runs),
                thread_id: if root { run.thread_id } else { shape.thread_id },
                status: root.then_some(run.status),
                end_time: run.end_time.filter(|_| root),
                latency_ms: run.latency_ms.filter(|_| root),
                inputs_preview: run.inputs_preview.filter(|_| root),
                outputs_preview: run.outputs_preview.filter(|_| root),
                run_count: shape.run_count,
                error_run_count: shape.error_run_count,
                first_token_time: shape.first_token_time,
                last_received_at: shape.last_received_at,
                total_tokens: total.tokens.total_tokens,
                total_cost: total.cost.total_cost,
                feedback_stats: feedback
                    .remove(&head.run_id)
                    .unwrap_or_else(FeedbackStats::new),
            });
        }
        Ok(summaries)
    }

    /// A page of traces: one entry per trace whose head lies in the
    /// query's projects and range.
    pub(crate) async fn query_trace_page(
        &self,
        scope: &WorkspaceScope,
        query: &TraceQuery,
        now: Timestamp,
    ) -> Result<TracePage, StorageError> {
        query.validate()?;
        let direction = query.sort.direction;
        let position = match &query.cursor {
            Some(cursor) => {
                let position: Position = cursor::decode(CURSOR_KIND, cursor)?;
                if position.direction != direction {
                    return Err(StorageError::InvalidCursor);
                }
                Some((position.start_time, position.run_id))
            }
            None => None,
        };
        let scan = scan(query, position)?;
        let limit = query.limit as usize;
        let chunk_size = (2 * (limit + 1)).clamp(64, TRACES_PER_QUERY);
        let keeps = |shape: &Shape| {
            query.project_ids.contains(&shape.head.project_id)
                && query.time_range.contains(shape.head.start_time)
                && query.wants(shape.state(now))
                && position.is_none_or(|at| is_after(direction, shape.key(), at))
        };
        let in_order = |shapes: &mut Vec<Shape>| match direction {
            SortDirection::Asc => shapes.sort_by_key(Shape::key),
            SortDirection::Desc => shapes.sort_by_key(|s| std::cmp::Reverse(s.key())),
        };
        let mut kept: Vec<Shape> = Vec::new();
        let mut window = FIRST_WINDOW;
        let mut after = None;
        'scan: loop {
            let rows = self
                .candidate_bounds(scope, &scan, direction, after, window)
                .await?;
            for chunk in rows.chunks(chunk_size) {
                let best = chunk.first().map(|row| match direction {
                    SortDirection::Asc => row.first_start,
                    SortDirection::Desc => row.last_start,
                });
                // Every later trace's head sorts after this bound.
                let settled = kept.get(limit).zip(best).is_some_and(|(last, best)| {
                    let start = last.head.start_time.as_micros();
                    match direction {
                        SortDirection::Asc => start < best,
                        SortDirection::Desc => start > best,
                    }
                });
                if settled {
                    break 'scan;
                }
                let traces: Vec<String> = chunk.iter().map(|r| r.trace_id.to_string()).collect();
                let shapes = self.trace_shapes(scope, &traces).await?;
                kept.extend(shapes.into_iter().filter(&keeps));
                in_order(&mut kept);
                kept.truncate(limit + 1);
            }
            if u64::try_from(rows.len()).unwrap_or(u64::MAX) < window {
                break;
            }
            after = rows.last().map(|row| match direction {
                SortDirection::Asc => (row.first_start, row.trace_id),
                SortDirection::Desc => (row.last_start, row.trace_id),
            });
            window = (window * 4).min(MAX_WINDOW);
        }
        let next_cursor = (kept.len() > limit).then(|| {
            kept.truncate(limit);
            kept.last().map(|last| {
                cursor::encode(
                    CURSOR_KIND,
                    &Position {
                        direction,
                        start_time: last.head.start_time.as_micros(),
                        run_id: last.head.run_id.as_uuid(),
                    },
                )
            })
        });
        let items = self.trace_summaries(scope, kept, now).await?;
        Ok(TracePage {
            items,
            next_cursor: next_cursor.flatten(),
        })
    }

    /// The facts of `traces` over every run, whatever a tree's cap holds.
    pub(crate) async fn read_trace_facts(
        &self,
        scope: &WorkspaceScope,
        traces: &[TraceId],
        now: Timestamp,
    ) -> Result<HashMap<TraceId, TraceFacts>, StorageError> {
        if traces.len() > MAX_TRACE_LOOKUP {
            return Err(StorageError::Invalid(
                orrery_core::error::ValidationError::new(
                    "trace_ids",
                    format!("at most {MAX_TRACE_LOOKUP} traces per lookup"),
                ),
            ));
        }
        let ids: Vec<String> = traces.iter().map(ToString::to_string).collect();
        let shapes = self.trace_shapes(scope, &ids).await?;
        let rootless: Vec<String> = shapes
            .iter()
            .filter(|s| !s.has_root)
            .map(|s| s.trace_id.to_string())
            .collect();
        let (remote, totals) = tokio::try_join!(
            self.remote_counts(scope, &rootless),
            self.trace_totals(scope, &ids),
        )?;
        Ok(shapes
            .into_iter()
            .map(|shape| {
                let (unparented, remote_runs) =
                    remote.get(&shape.trace_id).copied().unwrap_or_default();
                let total = totals.get(&shape.trace_id).copied().unwrap_or_default();
                let facts = TraceFacts {
                    head: shape.head,
                    root_state: shape.state(now),
                    remote_parent: remote_parent(shape.has_root, unparented, remote_runs),
                    run_count: shape.run_count,
                    error_run_count: shape.error_run_count,
                    first_token_time: shape.first_token_time,
                    last_received_at: shape.last_received_at,
                    total_tokens: total.tokens.total_tokens,
                    total_cost: total.cost.total_cost,
                };
                (shape.trace_id, facts)
            })
            .collect())
    }

    /// The rootless traces of a project over a range, by their heads.
    pub(crate) async fn read_rootless_counts(
        &self,
        scope: &WorkspaceScope,
        project_id: ProjectId,
        query: &StatsQuery,
    ) -> Result<RootlessCounts, StorageError> {
        query.validate()?;
        let range = TimeRange {
            from: query.from,
            to: query.to,
        };
        let shapes = self.rootless_shapes(scope, &[project_id], &range).await?;
        let mut counts = RootlessCounts::default();
        for shape in shapes {
            let head = shape.head;
            if head.project_id != project_id || !range.contains(head.start_time) {
                continue;
            }
            let failed = u64::from(shape.error_run_count > 0);
            let bucket = counts
                .buckets
                .entry(query.interval.bucket_start(head.start_time))
                .or_default();
            for count in [&mut counts.totals, bucket] {
                count.rootless_trace_count += 1;
                count.rootless_error_trace_count += failed;
            }
        }
        Ok(counts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_head_is_after_a_position_in_the_direction_of_the_page() {
        let at = (5, Uuid::from_u128(5));
        let later = (5, Uuid::from_u128(6));
        assert!(is_after(SortDirection::Asc, later, at));
        assert!(!is_after(SortDirection::Asc, at, at));
        assert!(is_after(SortDirection::Desc, at, later));
        assert!(!is_after(SortDirection::Desc, later, at));
    }

    #[test]
    fn a_head_is_a_root_first() {
        let row = ShapeRow {
            trace_id: Uuid::from_u128(1),
            run_count: 3,
            error_run_count: 1,
            root_count: 1,
            last_received: 9,
            first_token: Some(4),
            first_run: Uuid::from_u128(2),
            first_project: Uuid::from_u128(7),
            first_start: 1,
            root_run: Uuid::from_u128(3),
            root_project: Uuid::from_u128(7),
            root_start: 2,
            unparented_count: 1,
            top_run: Uuid::from_u128(2),
            top_project: Uuid::from_u128(7),
            top_start: 1,
            thread: None,
        };
        let shape = row.into_shape();
        assert!(shape.has_root);
        assert_eq!(shape.head.run_id, RunId::from_uuid(Uuid::from_u128(3)));
        assert_eq!(shape.state(Timestamp::from_micros(10)), RootState::Present);
    }
}
