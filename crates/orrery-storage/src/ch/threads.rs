//! Threads (`docs/contracts/data-model.md` section 7): the root runs of a
//! project grouped by `thread_id`, from the merged state.

use std::collections::{BTreeMap, HashMap};

use orrery_core::feedback::StatsAccumulator;
use orrery_core::ids::{ProjectId, RunId, WorkspaceScope};
use orrery_core::page::Page;
use orrery_core::thread::{ThreadDetail, ThreadPage, ThreadQuery, ThreadSummary, ThreadTurnsQuery};
use orrery_core::time::Timestamp;
use orrery_core::usage::Usd;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::read_rows::{SUMMARY_COLUMNS, SummaryRow};
use super::sql::{Params, SearchScope, Value, search_runs, token_sum};
use super::{ClickHouseStorage, classify, cursor};
use crate::error::StorageError;
use crate::storage::RunLocation;

const THREADS_CURSOR: &str = "threads1";
const TURNS_CURSOR: &str = "turns1";

/// The aggregate of a thread's turns.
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
    argMin(run_id, (start_time, run_id)) AS first_run, \
    argMax(run_id, (start_time, run_id)) AS last_run, \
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
}

/// How many ids one follow-up query sends as a parameter (parameters
/// travel in the request URL).
const IDS_PER_QUERY: usize = 5_000;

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

/// `cursor` decoded as a turn cursor and encoded again (`crate::fuzzing`).
#[cfg(feature = "fuzzing")]
pub(super) fn turn_cursor_again(cursor: &str) -> Result<String, StorageError> {
    let position: TurnPosition = cursor::decode(TURNS_CURSOR, cursor)?;
    Ok(cursor::encode(TURNS_CURSOR, &position))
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
            error_count: self.error_count,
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

/// The turns a threads query counts: root runs of the project with a
/// thread id, started in the range, matching the search if any.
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
        let mut having = vec!["1".to_owned()];
        if let Some(cursor) = &query.cursor {
            let position: ThreadPosition = cursor::decode(THREADS_CURSOR, cursor)?;
            let last = params.time(Timestamp::from_micros(position.last_start_time));
            let thread = params.bind("String", Value::Text(position.thread_id));
            having.push(format!("(last_start_time, thread) < ({last}, {thread})"));
        }
        let limit = params.bind("UInt32", Value::UInt(u64::from(query.limit) + 1));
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
        let mut items = Vec::with_capacity(rows.len());
        let mut turns = Vec::new();
        let mut ends = Vec::with_capacity(rows.len());
        for row in rows.into_iter().take(query.limit as usize + 1) {
            let (summary, mut thread_turns, thread_ends) = row.split(project_id)?;
            items.push(summary);
            turns.append(&mut thread_turns);
            ends.push(thread_ends);
        }
        let limit = query.limit as usize;
        let next_cursor = if items.len() > limit {
            items.truncate(limit);
            ends.truncate(limit);
            items.last().map(|last| {
                cursor::encode(
                    THREADS_CURSOR,
                    &ThreadPosition {
                        last_start_time: last.last_start_time.as_micros(),
                        thread_id: last.thread_id.clone(),
                    },
                )
            })
        } else {
            None
        };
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
        ends: &[Ends],
        threads: &mut [ThreadSummary],
    ) -> Result<(), StorageError> {
        let keys = ends.iter().flat_map(|e| [e.first, e.last]);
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
        // Model runs of the turns' traces (children start at or after
        // their turn, so after the earliest turn).
        let mut usage: HashMap<Uuid, TraceUsageRow> = HashMap::new();
        for chunk in turns.chunks(IDS_PER_QUERY) {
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

        let thread_of_run: HashMap<String, &str> = turns
            .iter()
            .map(|t| (t.run_id.to_string(), t.thread.as_str()))
            .collect();
        let names: Vec<String> = threads.iter().map(|t| t.thread_id.clone()).collect();
        let mut stats: HashMap<String, StatsAccumulator> = HashMap::new();
        for chunk in turns.chunks(IDS_PER_QUERY) {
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
            let traces = turns
                .iter()
                .filter(|t| t.thread == thread.thread_id)
                .filter_map(|t| usage.get(&t.trace_id));
            for row in traces {
                if let Some(tokens) = row.tokens {
                    thread.total_tokens =
                        Some(thread.total_tokens.unwrap_or(0).saturating_add(tokens));
                }
                if let Some(cost) = row.cost {
                    thread.total_cost = Some(
                        thread
                            .total_cost
                            .unwrap_or(Usd::ZERO)
                            .saturating_add(nanos(cost)),
                    );
                }
            }
            if let Some(acc) = stats.remove(&thread.thread_id) {
                thread.feedback_stats = acc.finish();
            }
        }
        Ok(())
    }

    /// One thread of a project, with a page of its turns in start order.
    pub(crate) async fn read_thread(
        &self,
        scope: &WorkspaceScope,
        project_id: ProjectId,
        thread_id: &str,
        query: &ThreadTurnsQuery,
    ) -> Result<Option<ThreadDetail>, StorageError> {
        query.validate()?;
        // The turns' keys through the thread_id bloom filter of
        // run_events, then only those runs are merged.
        let turns = "project_id = {project:UUID} AND (start_time, run_id) IN ( \
               SELECT start_time, run_id FROM run_events \
               WHERE workspace_id = {ws:UUID} AND project_id = {project:UUID} \
                 AND thread_id = {thread:String}) \
             AND is_root = 1 AND thread_id = {thread:String}";
        let ws = scope.workspace_id().as_uuid().to_string();
        let row = self
            .client
            .query_raw(&format!(
                "SELECT {THREAD_AGGREGATES} FROM runs_merged(workspace_id = {{ws:UUID}}) \
                 WHERE {turns} GROUP BY thread_id"
            ))
            .param("ws", &ws)
            .param("project", project_id.to_string())
            .param("thread", thread_id)
            .fetch_optional::<ThreadRow>()
            .await
            .map_err(|e| classify(&e))?;
        let Some(row) = row else {
            return Ok(None);
        };
        let (mut thread, all_turns, ends) = row.split(project_id)?;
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

        let mut params = Params::default();
        let mut conditions = vec![turns.to_owned()];
        if let Some(cursor) = &query.cursor {
            let position: TurnPosition = cursor::decode(TURNS_CURSOR, cursor)?;
            let start = params.time(Timestamp::from_micros(position.start_time));
            let run = params.bind("UUID", Value::Text(position.run_id.to_string()));
            conditions.push(format!("(start_time, run_id) > ({start}, {run})"));
        }
        let limit = params.bind("UInt32", Value::UInt(u64::from(query.limit) + 1));
        let sql = format!(
            "SELECT {SUMMARY_COLUMNS} FROM runs_merged(workspace_id = {{ws:UUID}}) \
             WHERE {} ORDER BY start_time ASC, run_id ASC LIMIT {limit}",
            conditions.join(" AND ")
        );
        let rows = params
            .apply(self.client.query_raw(&sql))
            .param("ws", &ws)
            .param("project", project_id.to_string())
            .param("thread", thread_id)
            .fetch_all::<SummaryRow>()
            .await
            .map_err(|e| classify(&e))?;
        let mut turns = rows
            .into_iter()
            .map(SummaryRow::into_summary)
            .collect::<Result<Vec<_>, _>>()?;
        let limit = query.limit as usize;
        let next_cursor = if turns.len() > limit {
            turns.truncate(limit);
            turns.last().map(|last| {
                cursor::encode(
                    TURNS_CURSOR,
                    &TurnPosition {
                        start_time: last.start_time.as_micros(),
                        run_id: last.id.as_uuid(),
                    },
                )
            })
        } else {
            None
        };
        self.apply_rollups(scope, &mut turns.iter_mut().collect::<Vec<_>>())
            .await?;
        self.attach_feedback_stats(scope, &mut turns).await?;
        Ok(Some(ThreadDetail {
            thread,
            turns,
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
