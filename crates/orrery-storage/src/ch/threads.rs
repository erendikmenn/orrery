//! Threads (`docs/contracts/data-model.md` section 7): the turns of a
//! project grouped by `thread_id`, from the merged state. A turn is a root
//! run, which one aggregation groups, or the head of a rootless trace,
//! which only a read of its whole trace can confirm: those are merged into
//! the root runs' aggregates here.

use std::collections::{BTreeMap, HashMap, HashSet};

use orrery_core::feedback::StatsAccumulator;
use orrery_core::ids::{ProjectId, RunId, TraceId, WorkspaceScope};
use orrery_core::page::Page;
use orrery_core::rollup::Rollup;
use orrery_core::run::RunSummary;
use orrery_core::thread::{ThreadDetail, ThreadPage, ThreadQuery, ThreadSummary, ThreadTurnsQuery};
use orrery_core::time::Timestamp;
use orrery_core::trace::HeadRun;
use orrery_core::usage::Usd;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::cursor::{self, IdOrder, RunCursors};
use super::read_rows::{SUMMARY_COLUMNS, SummaryRow};
use super::sql::{Params, SearchScope, UUIDS_PER_LIST, Value, search_runs, text_lists, token_sum};
use super::traces::{Shape, shapes_sql};
use super::{ClickHouseStorage, classify};
use crate::error::StorageError;
use crate::storage::RunLocation;

const THREADS_CURSOR: &str = "threads1";
const TURNS_CURSORS: RunCursors = RunCursors {
    bytes: "turns2",
    halves: "turns1",
};

/// The aggregate of a thread's turns. Turns sort by start time, then run id
/// in byte order, which is `UUIDToNum`: ClickHouse's own `UUID` comparison
/// does not follow it, and turns of both kinds merge in Rust.
/// The thread id is selected as `thread`: a `thread_id` alias would
/// replace the column in the `WHERE` clause too (ClickHouse resolves
/// aliases there), turning `isNotNull(thread_id)` into a tautology.
/// The first and last turns are named by id; their previews are merged
/// afterwards for the page's threads alone (late materialization), not
/// for every run in the range.
const THREAD_AGGREGATES: &str = "assumeNotNull(thread_id) AS thread, \
    count() AS turn_count, countIf(status = 'error') AS error_count, \
    min(start_time) AS first_start_time, max(start_time) AS last_start_time, \
    max(end_time) AS last_end_time, \
    argMin(run_id, (start_time, UUIDToNum(run_id))) AS first_run, \
    argMax(run_id, (start_time, UUIDToNum(run_id))) AS last_run, \
    groupArray(toString(run_id)) AS turn_runs, groupArray(toString(trace_id)) AS turn_traces, \
    groupArray(toUnixTimestamp64Micro(start_time)) AS turn_starts";

#[derive(Debug, clickhouse::Row, Deserialize)]
struct ThreadRow {
    thread: String,
    turn_count: u64,
    error_count: u64,
    first_start_time: i64,
    last_start_time: i64,
    last_end_time: Option<i64>,
    #[serde(with = "clickhouse::serde::uuid")]
    first_run: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    last_run: Uuid,
    /// The run ids of the turns, aligned with `turn_traces` and
    /// `turn_starts`.
    turn_runs: Vec<String>,
    turn_traces: Vec<String>,
    turn_starts: Vec<i64>,
}

/// A turn of a thread.
struct Turn {
    thread: String,
    run_id: Uuid,
    trace_id: Uuid,
    start_time: Timestamp,
    /// The head of a rootless trace, not a root run.
    rootless: bool,
}

/// The previews of a first or last turn.
#[derive(Debug, clickhouse::Row, Deserialize)]
struct PreviewRow {
    #[serde(with = "clickhouse::serde::uuid")]
    run_id: Uuid,
    inputs_preview: Option<String>,
    outputs_preview: Option<String>,
}

/// The first and last turn of a thread, whose previews it shows.
struct Ends {
    first: (Timestamp, Uuid),
    last: (Timestamp, Uuid),
}

#[derive(Debug, clickhouse::Row, Deserialize)]
struct RunIdRow {
    #[serde(with = "clickhouse::serde::uuid")]
    run_id: Uuid,
}

#[derive(Debug, clickhouse::Row, Deserialize)]
struct TraceUsageRow {
    #[serde(with = "clickhouse::serde::uuid")]
    trace_id: Uuid,
    tokens: Option<u64>,
    cost: Option<i128>,
}

/// The position after the last thread of a page (most recent first).
#[derive(Serialize, Deserialize)]
struct ThreadPosition {
    last_start_time: i64,
    thread_id: String,
}

/// The position after the last turn of a page (in start order).
#[derive(Serialize, Deserialize)]
struct TurnPosition {
    start_time: i64,
    run_id: Uuid,
}

/// `cursor` decoded as a thread cursor and encoded again
/// (`crate::fuzzing`).
#[cfg(feature = "fuzzing")]
pub(super) fn thread_cursor_again(cursor: &str) -> Result<String, StorageError> {
    let position: ThreadPosition = cursor::decode(THREADS_CURSOR, cursor)?;
    Ok(cursor::encode(THREADS_CURSOR, &position))
}

/// `cursor` decoded as a turn cursor and encoded again, with the kind of
/// the walk it decoded to (of a new walk when it decodes to none)
/// (`crate::fuzzing`).
#[cfg(feature = "fuzzing")]
pub(super) fn turn_cursor_again(cursor: &str) -> (&'static str, Result<String, StorageError>) {
    match TURNS_CURSORS.decode::<TurnPosition>(cursor) {
        Ok((position, ids)) => (
            TURNS_CURSORS.kind(ids),
            Ok(TURNS_CURSORS.encode(ids, &position)),
        ),
        Err(err) => (TURNS_CURSORS.kind(IdOrder::Bytes), Err(err)),
    }
}

/// Nano-dollars of a `Decimal(38, 9)` sum, saturating.
fn nanos(sum: i128) -> Usd {
    Usd::from_nanos(i64::try_from(sum).unwrap_or(if sum < 0 { i64::MIN } else { i64::MAX }))
}

impl ThreadRow {
    /// The summary (without previews), the turns and the first and last
    /// turn of the thread.
    fn split(
        self,
        project_id: ProjectId,
    ) -> Result<(ThreadSummary, Vec<Turn>, Ends), StorageError> {
        let turns = self
            .turn_runs
            .iter()
            .zip(&self.turn_traces)
            .zip(&self.turn_starts)
            .map(|((run, trace), start)| {
                Ok(Turn {
                    thread: self.thread.clone(),
                    rootless: false,
                    start_time: Timestamp::from_micros(*start),
                    run_id: run
                        .parse()
                        .map_err(|_| StorageError::Corrupt("turn run id".to_owned()))?,
                    trace_id: trace
                        .parse()
                        .map_err(|_| StorageError::Corrupt("turn trace id".to_owned()))?,
                })
            })
            .collect::<Result<Vec<_>, StorageError>>()?;
        let ends = Ends {
            first: (
                Timestamp::from_micros(self.first_start_time),
                self.first_run,
            ),
            last: (Timestamp::from_micros(self.last_start_time), self.last_run),
        };
        let summary = ThreadSummary {
            thread_id: self.thread,
            project_id,
            turn_count: self.turn_count,
            rootless_turn_count: 0,
            error_count: self.error_count,
            rootless_error_turn_count: 0,
            first_start_time: Timestamp::from_micros(self.first_start_time),
            last_start_time: Timestamp::from_micros(self.last_start_time),
            last_end_time: self.last_end_time.map(Timestamp::from_micros),
            total_tokens: None,
            total_cost: None,
            first_inputs_preview: None,
            last_outputs_preview: None,
            feedback_stats: BTreeMap::new(),
        };
        Ok((summary, turns, ends))
    }
}

/// A thread, ready to be listed.
struct Listed {
    summary: ThreadSummary,
    turns: Vec<Turn>,
    /// Its root turns' ends; a thread of rootless turns has none.
    ends: Option<Ends>,
}

impl Listed {
    /// The thread of a row of root turns, without rootless turns yet.
    fn of(row: ThreadRow, project_id: ProjectId) -> Result<Self, StorageError> {
        let (summary, turns, ends) = row.split(project_id)?;
        Ok(Self {
            summary,
            turns,
            ends: Some(ends),
        })
    }

    /// A thread of no root turn, `heads` being its rootless turns.
    fn rootless(thread: &str, project_id: ProjectId, heads: &[Shape]) -> Option<Self> {
        let first = heads.iter().map(|shape| shape.head.start_time).min()?;
        let last = heads.iter().map(|shape| shape.head.start_time).max()?;
        Some(Self {
            summary: ThreadSummary {
                thread_id: thread.to_owned(),
                project_id,
                turn_count: 0,
                rootless_turn_count: 0,
                error_count: 0,
                rootless_error_turn_count: 0,
                first_start_time: first,
                last_start_time: last,
                last_end_time: None,
                total_tokens: None,
                total_cost: None,
                first_inputs_preview: None,
                last_outputs_preview: None,
                feedback_stats: BTreeMap::new(),
            },
            turns: Vec::new(),
            ends: None,
        })
    }

    /// Adds rootless turns: they count as turns and move the thread's
    /// start times. Error counts, end time and previews stay on root runs.
    fn add_rootless(&mut self, heads: &[Shape]) {
        for shape in heads {
            let head = shape.head;
            let summary = &mut self.summary;
            summary.turn_count += 1;
            summary.rootless_turn_count += 1;
            summary.rootless_error_turn_count += u64::from(shape.error_run_count > 0);
            summary.first_start_time = summary.first_start_time.min(head.start_time);
            summary.last_start_time = summary.last_start_time.max(head.start_time);
            self.turns.push(Turn {
                thread: summary.thread_id.clone(),
                run_id: head.run_id.as_uuid(),
                trace_id: shape.trace_id.as_uuid(),
                start_time: head.start_time,
                rootless: true,
            });
        }
    }
}

/// The turns a threads query counts of root runs: root runs of the project
/// with a thread id, started in the range, matching the search if any.
fn turn_conditions(params: &mut Params, project_id: ProjectId, query: &ThreadQuery) -> String {
    let projects = params.projects(&[project_id]);
    let from = params.time(query.time_range.from);
    let to = params.time(query.time_range.to);
    let mut turns = vec![
        format!("project_id IN {projects}"),
        format!("start_time >= {from}"),
        format!("start_time < {to}"),
        "is_root = 1".to_owned(),
        "isNotNull(thread_id)".to_owned(),
    ];
    if let Some(text) = &query.search {
        let scope = SearchScope {
            projects,
            from,
            to,
            range: query.time_range,
        };
        turns.push(search_runs(params, &scope, text));
    }
    turns.join(" AND ")
}

impl ClickHouseStorage {
    /// The rootless turns of a project's range by thread: heads in the
    /// project and range of rootless traces that have a thread id. A search
    /// matches a turn by its own text, as it does a root run's.
    async fn range_rootless_turns(
        &self,
        scope: &WorkspaceScope,
        project_id: ProjectId,
        query: &ThreadQuery,
    ) -> Result<BTreeMap<String, Vec<Shape>>, StorageError> {
        let mut shapes = self
            .rootless_shapes(scope, &[project_id], &query.time_range)
            .await?;
        shapes.retain(|shape| {
            shape.thread_id.is_some()
                && shape.head.project_id == project_id
                && query.time_range.contains(shape.head.start_time)
        });
        if let Some(text) = &query.search {
            let matched = self
                .matching_heads(scope, project_id, query, text, &shapes)
                .await?;
            shapes.retain(|shape| matched.contains(&shape.head.run_id.as_uuid()));
        }
        let mut turns: BTreeMap<String, Vec<Shape>> = BTreeMap::new();
        for shape in shapes {
            if let Some(thread) = shape.thread_id.clone() {
                turns.entry(thread).or_default().push(shape);
            }
        }
        Ok(turns)
    }

    /// The heads of `shapes` that the search `text` finds.
    async fn matching_heads(
        &self,
        scope: &WorkspaceScope,
        project_id: ProjectId,
        query: &ThreadQuery,
        text: &str,
        shapes: &[Shape],
    ) -> Result<HashSet<Uuid>, StorageError> {
        let mut matched = HashSet::new();
        for chunk in shapes.chunks(UUIDS_PER_LIST) {
            let runs: Vec<String> = chunk.iter().map(|s| s.head.run_id.to_string()).collect();
            let mut params = Params::default();
            let projects = params.projects(&[project_id]);
            let from = params.time(query.time_range.from);
            let to = params.time(query.time_range.to);
            let list = params.bind("Array(UUID)", Value::TextList(runs));
            let search = SearchScope {
                projects: projects.clone(),
                from: from.clone(),
                to: to.clone(),
                range: query.time_range,
            };
            let found = search_runs(&mut params, &search, text);
            let sql = format!(
                "SELECT run_id FROM runs_merged(workspace_id = {{ws:UUID}}) \
                 WHERE project_id IN {projects} AND start_time >= {from} AND start_time < {to} \
                   AND run_id IN {list} AND {found}"
            );
            let rows = params
                .apply(self.client.query_raw(&sql))
                .param("ws", scope.workspace_id().as_uuid().to_string())
                .fetch_all::<RunIdRow>()
                .await
                .map_err(|e| classify(&e))?;
            matched.extend(rows.into_iter().map(|row| row.run_id));
        }
        Ok(matched)
    }

    /// The rootless turns of one thread, in start order: any run of the
    /// workspace may carry the id (through the `thread_id` bloom filter of
    /// `run_events`), and the rootless traces that hold one are read whole
    /// for the thread id they settle on and the project of their head.
    async fn thread_rootless_turns(
        &self,
        scope: &WorkspaceScope,
        project_id: ProjectId,
        thread_id: &str,
    ) -> Result<Vec<Shape>, StorageError> {
        let candidates = "(SELECT trace_id FROM run_events \
             WHERE workspace_id = {ws:UUID} AND thread_id = {thread:String})";
        let mut shapes = self
            .read_shapes(
                self.client
                    .query_raw(&shapes_sql(candidates, "HAVING root_count = 0"))
                    .param("ws", scope.workspace_id().as_uuid().to_string())
                    .param("thread", thread_id),
            )
            .await?;
        shapes.retain(|shape| {
            shape.head.project_id == project_id && shape.thread_id.as_deref() == Some(thread_id)
        });
        shapes.sort_by_key(Shape::key);
        Ok(shapes)
    }

    /// The threads of a page before their order is known: those without a
    /// rootless turn, from where the cursor left off, and every thread with
    /// one, by name, whatever its place. Each of those can take one row of
    /// the first kind's page, so past them that page is still full.
    #[allow(clippy::too_many_arguments)]
    async fn root_listings(
        &self,
        scope: &WorkspaceScope,
        project_id: ProjectId,
        mut params: Params,
        turns: &str,
        position: Option<&ThreadPosition>,
        query: &ThreadQuery,
        rootless: &BTreeMap<String, Vec<Shape>>,
    ) -> Result<Vec<Listed>, StorageError> {
        let names: Vec<String> = rootless.keys().cloned().collect();
        let named_params = params.clone();
        let mut having = vec!["1".to_owned()];
        if let Some(position) = position {
            let last = params.time(Timestamp::from_micros(position.last_start_time));
            let thread = params.bind("String", Value::Text(position.thread_id.clone()));
            having.push(format!("(last_start_time, thread) < ({last}, {thread})"));
        }
        let wanted = u64::from(query.limit) + 1 + u64::try_from(names.len()).unwrap_or(u64::MAX);
        let limit = params.bind("UInt64", Value::UInt(wanted));
        let sql = format!(
            "SELECT * FROM ( \
               SELECT {THREAD_AGGREGATES} FROM runs_merged(workspace_id = {{ws:UUID}}) \
               WHERE {turns} GROUP BY thread_id) \
             WHERE {} ORDER BY last_start_time DESC, thread DESC LIMIT {limit}",
            having.join(" AND "),
        );
        let rows = params
            .apply(self.client.query_raw(&sql))
            .param("ws", scope.workspace_id().as_uuid().to_string())
            .fetch_all::<ThreadRow>()
            .await
            .map_err(|e| classify(&e))?;
        let mut listed = Vec::with_capacity(rows.len());
        for row in rows {
            if !rootless.contains_key(&row.thread) {
                listed.push(Listed::of(row, project_id)?);
            }
        }
        let mut root_rows: HashMap<String, ThreadRow> = HashMap::new();
        for chunk in text_lists(&names) {
            let mut params = named_params.clone();
            let list = params.bind("Array(String)", Value::TextList(chunk.to_vec()));
            let sql = format!(
                "SELECT {THREAD_AGGREGATES} FROM runs_merged(workspace_id = {{ws:UUID}}) \
                 WHERE {turns} AND thread_id IN {list} GROUP BY thread_id"
            );
            let rows = params
                .apply(self.client.query_raw(&sql))
                .param("ws", scope.workspace_id().as_uuid().to_string())
                .fetch_all::<ThreadRow>()
                .await
                .map_err(|e| classify(&e))?;
            root_rows.extend(rows.into_iter().map(|row| (row.thread.clone(), row)));
        }
        for (name, heads) in rootless {
            let base = match root_rows.remove(name) {
                Some(row) => Some(Listed::of(row, project_id)?),
                None => Listed::rootless(name, project_id, heads),
            };
            if let Some(mut thread) = base {
                thread.add_rootless(heads);
                listed.push(thread);
            }
        }
        Ok(listed)
    }

    /// A page of a project's threads with a turn in the time range, most
    /// recently active first.
    pub(crate) async fn query_thread_page(
        &self,
        scope: &WorkspaceScope,
        project_id: ProjectId,
        query: &ThreadQuery,
    ) -> Result<ThreadPage, StorageError> {
        query.validate()?;
        let mut params = Params::default();
        let turns = turn_conditions(&mut params, project_id, query);
        let rootless = self.range_rootless_turns(scope, project_id, query).await?;
        let position: Option<ThreadPosition> = query
            .cursor
            .as_deref()
            .map(|cursor| cursor::decode(THREADS_CURSOR, cursor))
            .transpose()?;

        let mut listed = self
            .root_listings(
                scope,
                project_id,
                params,
                &turns,
                position.as_ref(),
                query,
                &rootless,
            )
            .await?;
        let key = |item: &Listed| {
            (
                item.summary.last_start_time.as_micros(),
                item.summary.thread_id.clone(),
            )
        };
        listed.sort_by_key(|item| std::cmp::Reverse(key(item)));
        if let Some(position) = position {
            let at = (position.last_start_time, position.thread_id);
            listed.retain(|item| key(item) < at);
        }
        let limit = query.limit as usize;
        let has_more = listed.len() > limit;
        listed.truncate(limit);
        let mut items = Vec::with_capacity(listed.len());
        let mut turns = Vec::new();
        let mut ends = Vec::with_capacity(listed.len());
        for mut thread in listed {
            items.push(thread.summary);
            turns.append(&mut thread.turns);
            ends.push(thread.ends);
        }
        let next_cursor = has_more
            .then(|| {
                items.last().map(|last| {
                    cursor::encode(
                        THREADS_CURSOR,
                        &ThreadPosition {
                            last_start_time: last.last_start_time.as_micros(),
                            thread_id: last.thread_id.clone(),
                        },
                    )
                })
            })
            .flatten();
        self.add_previews(scope, project_id, &ends, &mut items)
            .await?;
        self.add_totals_and_feedback(scope, project_id, query.time_range.from, &turns, &mut items)
            .await?;
        Ok(Page { items, next_cursor })
    }

    /// The first turn's inputs preview and the last turn's outputs preview
    /// of each thread (`ends` aligned with `threads`), merged for those
    /// runs alone.
    async fn add_previews(
        &self,
        scope: &WorkspaceScope,
        project_id: ProjectId,
        ends: &[Option<Ends>],
        threads: &mut [ThreadSummary],
    ) -> Result<(), StorageError> {
        let keys = ends.iter().flatten().flat_map(|e| [e.first, e.last]);
        let (Some(from), Some(to)) = (
            keys.clone().map(|(start, _)| start).min(),
            keys.clone().map(|(start, _)| start).max(),
        ) else {
            return Ok(());
        };
        let runs: Vec<String> = keys.map(|(_, run)| run.to_string()).collect();
        let mut params = Params::default();
        let project = params.bind("UUID", Value::Text(project_id.to_string()));
        let from = params.time(from);
        let to = params.time(to);
        let list = params.bind("Array(UUID)", Value::TextList(runs));
        let sql = format!(
            "SELECT run_id, inputs_preview, outputs_preview \
             FROM runs_merged(workspace_id = {{ws:UUID}}) \
             WHERE project_id = {project} AND start_time >= {from} AND start_time <= {to} \
               AND run_id IN {list}"
        );
        let rows = params
            .apply(self.client.query_raw(&sql))
            .param("ws", scope.workspace_id().as_uuid().to_string())
            .fetch_all::<PreviewRow>()
            .await
            .map_err(|e| classify(&e))?;
        let previews: HashMap<Uuid, PreviewRow> =
            rows.into_iter().map(|row| (row.run_id, row)).collect();
        for (thread, ends) in threads.iter_mut().zip(ends) {
            let Some(ends) = ends else {
                continue;
            };
            thread.first_inputs_preview = previews
                .get(&ends.first.1)
                .and_then(|row| row.inputs_preview.clone());
            thread.last_outputs_preview = previews
                .get(&ends.last.1)
                .and_then(|row| row.outputs_preview.clone());
        }
        Ok(())
    }

    async fn add_totals_and_feedback(
        &self,
        scope: &WorkspaceScope,
        project_id: ProjectId,
        earliest: Timestamp,
        turns: &[Turn],
        threads: &mut [ThreadSummary],
    ) -> Result<(), StorageError> {
        if threads.is_empty() {
            return Ok(());
        }
        // Model runs of the root turns' traces (children start at or after
        // their turn, so after the earliest turn).
        let root_turns: Vec<&Turn> = turns.iter().filter(|t| !t.rootless).collect();
        let mut usage: HashMap<Uuid, TraceUsageRow> = HashMap::new();
        for chunk in root_turns.chunks(UUIDS_PER_LIST) {
            let traces: Vec<String> = chunk.iter().map(|t| t.trace_id.to_string()).collect();
            let mut params = Params::default();
            let project = params.bind("UUID", Value::Text(project_id.to_string()));
            let from = params.time(earliest);
            let list = params.bind("Array(UUID)", Value::TextList(traces));
            let tokens = token_sum!("sum(toUInt128(total_tokens))");
            let sql = format!(
                "SELECT trace_id, {tokens} AS tokens, sum(total_cost) AS cost \
                 FROM runs_merged(workspace_id = {{ws:UUID}}) \
                 WHERE project_id = {project} AND start_time >= {from} AND trace_id IN {list} \
                   AND run_type IN ('llm', 'embedding') \
                 GROUP BY trace_id"
            );
            let rows = params
                .apply(self.client.query_raw(&sql))
                .param("ws", scope.workspace_id().as_uuid().to_string())
                .fetch_all::<TraceUsageRow>()
                .await
                .map_err(|e| classify(&e))?;
            usage.extend(rows.into_iter().map(|row| (row.trace_id, row)));
        }
        // A rootless turn adds its whole trace's totals, in any project.
        let mut totals = HashMap::new();
        let rootless: Vec<String> = turns
            .iter()
            .filter(|t| t.rootless)
            .map(|t| t.trace_id.to_string())
            .collect();
        for chunk in rootless.chunks(UUIDS_PER_LIST) {
            totals.extend(self.trace_totals(scope, chunk).await?);
        }

        let thread_of_run: HashMap<String, &str> = turns
            .iter()
            .map(|t| (t.run_id.to_string(), t.thread.as_str()))
            .collect();
        let names: Vec<String> = threads.iter().map(|t| t.thread_id.clone()).collect();
        let mut stats: HashMap<String, StatsAccumulator> = HashMap::new();
        for chunk in turns.chunks(UUIDS_PER_LIST) {
            let runs: Vec<RunLocation> = chunk
                .iter()
                .map(|t| RunLocation {
                    project_id,
                    start_time: t.start_time,
                    run_id: RunId::from_uuid(t.run_id),
                })
                .collect();
            for group in self.run_feedback_groups(scope, &runs).await? {
                if let Some(thread) = thread_of_run.get(&group.stats_group) {
                    group.add_to(stats.entry((*thread).to_owned()).or_default());
                }
            }
        }
        for group in self
            .thread_feedback_groups(scope, project_id, &names)
            .await?
        {
            group.add_to(stats.entry(group.stats_group.clone()).or_default());
        }

        for thread in threads.iter_mut() {
            let own = turns.iter().filter(|t| t.thread == thread.thread_id);
            for turn in own {
                let (tokens, cost) = if turn.rootless {
                    let rollup = totals.get(&TraceId::from_uuid(turn.trace_id));
                    (
                        rollup.and_then(|r: &Rollup| r.tokens.total_tokens),
                        rollup.and_then(|r: &Rollup| r.cost.total_cost),
                    )
                } else {
                    let row = usage.get(&turn.trace_id);
                    (
                        row.and_then(|r| r.tokens),
                        row.and_then(|r| r.cost).map(nanos),
                    )
                };
                if let Some(tokens) = tokens {
                    thread.total_tokens =
                        Some(thread.total_tokens.unwrap_or(0).saturating_add(tokens));
                }
                if let Some(cost) = cost {
                    thread.total_cost =
                        Some(thread.total_cost.unwrap_or(Usd::ZERO).saturating_add(cost));
                }
            }
            if let Some(acc) = stats.remove(&thread.thread_id) {
                thread.feedback_stats = acc.finish();
            }
        }
        Ok(())
    }

    /// A page of a thread's turns in start order, with the shapes of its
    /// rootless ones and the next cursor. `heads` are the thread's rootless
    /// turns in start order; `root_turns` selects its root runs.
    async fn turn_page(
        &self,
        scope: &WorkspaceScope,
        project_id: ProjectId,
        thread_id: &str,
        query: &ThreadTurnsQuery,
        root_turns: &str,
        heads: Vec<Shape>,
    ) -> Result<(Vec<RunSummary>, Vec<Shape>, Option<String>), StorageError> {
        let mut ids = IdOrder::Bytes;
        let position: Option<TurnPosition> = query
            .cursor
            .as_deref()
            .map(|cursor| {
                let (position, order) = TURNS_CURSORS.decode(cursor)?;
                ids = order;
                Ok::<_, StorageError>(position)
            })
            .transpose()?;
        let mut params = Params::default();
        let mut conditions = vec![root_turns.to_owned()];
        if let Some(position) = &position {
            let start = params.time(Timestamp::from_micros(position.start_time));
            let run = params.bind("UUID", Value::Text(position.run_id.to_string()));
            conditions.push(format!(
                "(start_time, {id}) > ({start}, {run})",
                id = ids.column(),
                run = ids.value(&run)
            ));
        }
        let limit = params.bind("UInt32", Value::UInt(u64::from(query.limit) + 1));
        let sql = format!(
            "SELECT {SUMMARY_COLUMNS} FROM runs_merged(workspace_id = {{ws:UUID}}) \
             WHERE {} ORDER BY start_time ASC, {id} ASC LIMIT {limit}",
            conditions.join(" AND "),
            id = ids.column(),
        );
        let rows = params
            .apply(self.client.query_raw(&sql))
            .param("ws", scope.workspace_id().as_uuid().to_string())
            .param("project", project_id.to_string())
            .param("thread", thread_id)
            .fetch_all::<SummaryRow>()
            .await
            .map_err(|e| classify(&e))?;
        let mut turns = rows
            .into_iter()
            .map(SummaryRow::into_summary)
            .collect::<Result<Vec<_>, _>>()?;
        // The next rootless turns join the root runs in start order.
        let limit = query.limit as usize;
        let mut heads = heads;
        heads.sort_by_key(|shape| (shape.key().0, ids.rank(shape.key().1)));
        let later: Vec<Shape> = heads
            .into_iter()
            .filter(|shape| {
                position.as_ref().is_none_or(|at| {
                    (shape.key().0, ids.rank(shape.key().1)) > (at.start_time, ids.rank(at.run_id))
                })
            })
            .take(limit + 1)
            .collect();
        let located: Vec<HeadRun> = later.iter().map(|shape| shape.head).collect();
        let mut head_runs = self.head_summaries(scope, &located).await?;
        turns.extend(
            located
                .iter()
                .filter_map(|h| head_runs.remove(&(h.project_id, h.start_time, h.run_id))),
        );
        turns.sort_by_key(|run| (run.start_time, ids.rank(run.id.as_uuid())));
        let next_cursor = if turns.len() > limit {
            turns.truncate(limit);
            turns.last().map(|last| {
                TURNS_CURSORS.encode(
                    ids,
                    &TurnPosition {
                        start_time: last.start_time.as_micros(),
                        run_id: last.id.as_uuid(),
                    },
                )
            })
        } else {
            None
        };
        let on_page: HashSet<RunId> = turns.iter().map(|run| run.id).collect();
        let shown: Vec<Shape> = later
            .into_iter()
            .filter(|shape| on_page.contains(&shape.head.run_id))
            .collect();
        Ok((turns, shown, next_cursor))
    }

    /// One thread of a project, with a page of its turns in start order.
    pub(crate) async fn read_thread(
        &self,
        scope: &WorkspaceScope,
        project_id: ProjectId,
        thread_id: &str,
        query: &ThreadTurnsQuery,
        now: Timestamp,
    ) -> Result<Option<ThreadDetail>, StorageError> {
        query.validate()?;
        // The turns' keys through the thread_id bloom filter of
        // run_events, then only those runs are merged.
        let root_turns = "project_id = {project:UUID} AND (start_time, run_id) IN ( \
               SELECT start_time, run_id FROM run_events \
               WHERE workspace_id = {ws:UUID} AND project_id = {project:UUID} \
                 AND thread_id = {thread:String}) \
             AND is_root = 1 AND thread_id = {thread:String}";
        let ws = scope.workspace_id().as_uuid().to_string();
        let row = self
            .client
            .query_raw(&format!(
                "SELECT {THREAD_AGGREGATES} FROM runs_merged(workspace_id = {{ws:UUID}}) \
                 WHERE {root_turns} GROUP BY thread_id"
            ))
            .param("ws", &ws)
            .param("project", project_id.to_string())
            .param("thread", thread_id)
            .fetch_optional::<ThreadRow>()
            .await
            .map_err(|e| classify(&e))?;
        let heads = self
            .thread_rootless_turns(scope, project_id, thread_id)
            .await?;
        let base = match row {
            Some(row) => Some(Listed::of(row, project_id)?),
            None => Listed::rootless(thread_id, project_id, &heads),
        };
        let Some(mut listed) = base else {
            return Ok(None);
        };
        listed.add_rootless(&heads);
        let (mut thread, all_turns, ends) = (listed.summary, listed.turns, listed.ends);
        let first_start = thread.first_start_time;
        self.add_previews(
            scope,
            project_id,
            std::slice::from_ref(&ends),
            std::slice::from_mut(&mut thread),
        )
        .await?;
        self.add_totals_and_feedback(
            scope,
            project_id,
            first_start,
            &all_turns,
            std::slice::from_mut(&mut thread),
        )
        .await?;

        let (mut turns, shown, next_cursor) = self
            .turn_page(scope, project_id, thread_id, query, root_turns, heads)
            .await?;
        let rootless_traces = self.trace_summaries(scope, shown, now).await?;
        self.apply_rollups(scope, &mut turns.iter_mut().collect::<Vec<_>>())
            .await?;
        self.attach_feedback_stats(scope, &mut turns).await?;
        Ok(Some(ThreadDetail {
            thread,
            turns,
            rootless_traces,
            next_cursor,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimal_sums_saturate() {
        assert_eq!(nanos(5), Usd::from_nanos(5));
        assert_eq!(nanos(i128::MAX), Usd::from_nanos(i64::MAX));
        assert_eq!(nanos(i128::MIN), Usd::from_nanos(i64::MIN));
    }
}
