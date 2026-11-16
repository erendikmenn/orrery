//! Token and cost rollups (`docs/contracts/langsmith-compat.md` section
//! 9.1): the sums of `orrery_core::rollup`, over the events of a set of
//! traces.
//!
//! A run's own usage is merged from `run_events` (the trace is the sort
//! key's prefix, so each trace is one key range). The rollups of a page of
//! runs ([`ClickHouseStorage::apply_rollups`]) are a root run's trace
//! totals, summed by ClickHouse over every run of the trace as filters
//! sum them, and any other run's subtree sums, computed in Rust from one
//! read of at most [`MAX_ROLLUP_RUNS_PER_TRACE`] runs of each trace;
//! filters and sorts over a range
//! compute them in ClickHouse: a root run's are its trace's totals over
//! model runs ([`roots_cte`], one aggregation), any other run's the sum
//! over the model runs whose ancestors include it ([`rolled_cte`]): the
//! runs a stored `dotted_order` names, else the chain of stored parents,
//! followed by a recursive query up to [`MAX_PARENT_CHAIN`] levels
//! (cycles end it).

use std::collections::HashMap;

use orrery_core::ids::{RunId, TraceId, WorkspaceScope};
use orrery_core::rollup::{MAX_PARENT_CHAIN, Rollup, UsageNode, rollups};
use orrery_core::run::RunSummary;
use orrery_core::usage::{CostUsage, TokenUsage, Usd};
use serde::Deserialize;
use uuid::Uuid;

use super::runs::unique;
use super::sql::{RUN_ID_KEY, token_sum};
use super::{ClickHouseStorage, classify};
use crate::error::StorageError;

/// The identity order of `runs` within each run. The run comes first and is unique for
/// nearly every row, so the rest is rarely compared, and `UUIDToNum` sorts
/// like the text form without building it: sorting every run in range by
/// stringified ids made filters over token rollups twice as slow.
pub(super) const SELECTION_ORDER: &str = "trace_id, run_id, has_start DESC, last_received_at DESC, \
    UUIDToNum(project_id), start_time";

/// The own usage of every run of the traces `traces` names (a SQL set:
/// a subquery, or a parameter), merged by the data model's rule.
fn own_usage(traces: &str) -> String {
    format!(
        "SELECT * FROM (SELECT project_id, start_time, trace_id, run_id, \
           max(kind = 'start') AS has_start, max(received_at) AS last_received_at, \
           argMaxIf(parent_run_id, k, isNotNull(parent_run_id)) AS parent_run_id, \
           argMaxIf(dotted_order, k, isNotNull(dotted_order)) AS dotted_order, \
           argMaxIf(run_type, k, isNotNull(run_type)) AS run_type, \
           ifNull(run_type IN ('llm', 'embedding'), 0) AS model, \
           argMaxIf(prompt_tokens, k, isNotNull(prompt_tokens)) AS prompt_tokens, \
           argMaxIf(completion_tokens, k, isNotNull(completion_tokens)) AS completion_tokens, \
           argMaxIf(total_tokens, k, isNotNull(total_tokens)) AS total_tokens, \
           argMaxIf(prompt_cost, k, isNotNull(prompt_cost)) AS prompt_cost, \
           argMaxIf(completion_cost, k, isNotNull(completion_cost)) AS completion_cost, \
           argMaxIf(total_cost, k, isNotNull(total_cost)) AS total_cost \
         FROM ( \
           SELECT *, (toUInt8(kind != 'heartbeat'), event_time, toUInt8(kind), seq, \
                      UUIDToNum(event_id)) AS k \
           FROM run_events \
           WHERE workspace_id = {{ws:UUID}} AND trace_id IN {traces}) \
         GROUP BY project_id, start_time, trace_id, run_id) \
         ORDER BY {SELECTION_ORDER} LIMIT 1 BY trace_id, run_id"
    )
}

/// The sums of a usage column over `alias`'s rows.
const SUMS: &str = concat!(
    token_sum!("sum(toUInt128(u.prompt_tokens))"),
    " AS prompt_tokens, ",
    token_sum!("sum(toUInt128(u.completion_tokens))"),
    " AS completion_tokens, ",
    token_sum!("sum(toUInt128(u.total_tokens))"),
    " AS total_tokens, \
    sum(u.prompt_cost) AS prompt_cost, sum(u.completion_cost) AS completion_cost, \
    sum(u.total_cost) AS total_cost"
);

/// A `WITH` clause defining `roots(trace_id, <usage>)`: the totals over
/// model runs of the traces `traces` names, which are the rollups of
/// their root runs.
pub(crate) fn roots_cte(traces: &str) -> String {
    let own = own_usage(traces);
    format!(
        "WITH own AS ({own}), \
         roots AS ( \
           SELECT u.trace_id AS trace_id, {SUMS} FROM own AS u WHERE u.model GROUP BY u.trace_id) "
    )
}

/// A `WITH RECURSIVE` clause defining `rolled(trace_id, run_id, <usage>)`:
/// the rollup of every run of the traces `traces` names.
pub(crate) fn rolled_cte(traces: &str) -> String {
    let own = own_usage(traces);
    format!(
        "WITH RECURSIVE \
         own AS ({own}), \
         chain AS ( \
           SELECT run_id AS m, trace_id, assumeNotNull(parent_run_id) AS anc, [run_id] AS path \
           FROM own WHERE model AND isNull(dotted_order) AND isNotNull(parent_run_id) \
           UNION ALL \
           SELECT c.m AS m, c.trace_id AS trace_id, assumeNotNull(s.parent_run_id) AS anc, \
                  arrayPushBack(c.path, c.anc) AS path \
           FROM chain AS c INNER JOIN own AS s ON s.trace_id = c.trace_id AND s.run_id = c.anc \
           WHERE isNotNull(s.parent_run_id) AND NOT has(c.path, assumeNotNull(s.parent_run_id)) \
             AND length(c.path) < {MAX_PARENT_CHAIN}), \
         pairs AS ( \
           SELECT m, trace_id, anc FROM chain \
           UNION ALL \
           SELECT run_id AS m, trace_id, \
                  arrayJoin(arrayPopBack(arrayMap(s -> toUUIDOrZero(substring(s, 23)), \
                    splitByChar('.', assumeNotNull(dotted_order))))) AS anc \
           FROM own WHERE model AND isNotNull(dotted_order) \
           UNION ALL \
           SELECT run_id AS m, trace_id, run_id AS anc FROM own WHERE model), \
         subtree AS ( \
           SELECT p.trace_id AS trace_id, p.anc AS run_id, {SUMS} \
           FROM pairs AS p INNER JOIN own AS u ON u.trace_id = p.trace_id AND u.run_id = p.m \
           GROUP BY p.trace_id, p.anc), \
         trace_total AS ( \
           SELECT u.trace_id AS trace_id, {SUMS} FROM own AS u WHERE u.model GROUP BY u.trace_id), \
         rolled AS ( \
           SELECT o.trace_id AS trace_id, o.run_id AS run_id, \
             t.prompt_tokens AS trace_prompt_tokens, t.completion_tokens AS trace_completion_tokens, \
             t.total_tokens AS trace_total_tokens, t.prompt_cost AS trace_prompt_cost, \
             t.completion_cost AS trace_completion_cost, t.total_cost AS trace_total_cost, \
             if(isNull(o.parent_run_id), t.prompt_tokens, s.prompt_tokens) AS prompt_tokens, \
             if(isNull(o.parent_run_id), t.completion_tokens, s.completion_tokens) AS completion_tokens, \
             if(isNull(o.parent_run_id), t.total_tokens, s.total_tokens) AS total_tokens, \
             if(isNull(o.parent_run_id), t.prompt_cost, s.prompt_cost) AS prompt_cost, \
             if(isNull(o.parent_run_id), t.completion_cost, s.completion_cost) AS completion_cost, \
             if(isNull(o.parent_run_id), t.total_cost, s.total_cost) AS total_cost \
           FROM own AS o \
           LEFT JOIN subtree AS s ON s.trace_id = o.trace_id AND s.run_id = o.run_id \
           LEFT JOIN trace_total AS t ON t.trace_id = o.trace_id) "
    )
}

/// The most runs of one trace whose own usage a page's rollups read (by
/// run id): the cap of trace trees. Runs past it do not contribute to the
/// rollups of the trace's other runs; a root run's rollup, its trace's
/// totals, is summed over every run.
pub(crate) const MAX_ROLLUP_RUNS_PER_TRACE: u64 = 50_000;

/// The rollups of the runs of some traces.
#[derive(Debug, Default)]
pub(crate) struct Rollups {
    /// Per run, over at most [`MAX_ROLLUP_RUNS_PER_TRACE`] runs of its
    /// trace.
    runs: HashMap<(TraceId, RunId), Rollup>,
    /// Per trace, over every model run: the rollup of its root runs.
    traces: HashMap<TraceId, Rollup>,
}

impl Rollups {
    /// The rollup of run `run` of `trace`: its trace's totals for a root
    /// run, else its subtree's.
    pub(crate) fn of(&self, trace: TraceId, run: RunId, is_root: bool) -> Rollup {
        if is_root {
            self.trace(trace)
        } else {
            self.runs.get(&(trace, run)).copied().unwrap_or_default()
        }
    }

    /// The totals of `trace` over every model run.
    pub(crate) fn trace(&self, trace: TraceId) -> Rollup {
        self.traces.get(&trace).copied().unwrap_or_default()
    }

    /// Adds the rollups of other traces.
    pub(crate) fn extend(&mut self, other: Self) {
        self.runs.extend(other.runs);
        self.traces.extend(other.traces);
    }
}

/// A trace's totals over its model runs, as [`roots_cte`] sums them.
#[derive(Debug, clickhouse::Row, Deserialize)]
struct TotalsRow {
    #[serde(with = "clickhouse::serde::uuid")]
    trace_id: Uuid,
    prompt_tokens: Option<u64>,
    completion_tokens: Option<u64>,
    total_tokens: Option<u64>,
    prompt_cost: Option<i128>,
    completion_cost: Option<i128>,
    total_cost: Option<i128>,
}

/// A summed amount of nano-dollars, saturating at the bounds of `Usd`.
fn usd(nanos: i128) -> Usd {
    Usd::from_nanos(i64::try_from(nanos).unwrap_or(if nanos < 0 { i64::MIN } else { i64::MAX }))
}

impl TotalsRow {
    fn into_rollup(self) -> (TraceId, Rollup) {
        (
            TraceId::from_uuid(self.trace_id),
            Rollup {
                tokens: TokenUsage {
                    prompt_tokens: self.prompt_tokens,
                    completion_tokens: self.completion_tokens,
                    total_tokens: self.total_tokens,
                },
                cost: CostUsage {
                    prompt_cost: self.prompt_cost.map(usd),
                    completion_cost: self.completion_cost.map(usd),
                    total_cost: self.total_cost.map(usd),
                },
            },
        )
    }
}

#[derive(Debug, clickhouse::Row, Deserialize)]
struct OwnRow {
    #[serde(with = "clickhouse::serde::uuid")]
    trace_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    run_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid::option")]
    parent_run_id: Option<Uuid>,
    dotted_order: Option<String>,
    run_type: Option<String>,
    prompt_tokens: Option<u64>,
    completion_tokens: Option<u64>,
    total_tokens: Option<u64>,
    prompt_cost: Option<i64>,
    completion_cost: Option<i64>,
    total_cost: Option<i64>,
}

impl OwnRow {
    fn into_node(self) -> (TraceId, UsageNode) {
        (
            TraceId::from_uuid(self.trace_id),
            UsageNode {
                run_id: RunId::from_uuid(self.run_id),
                parent_run_id: self.parent_run_id.map(RunId::from_uuid),
                dotted_order: self.dotted_order,
                run_type: self.run_type,
                tokens: TokenUsage {
                    prompt_tokens: self.prompt_tokens,
                    completion_tokens: self.completion_tokens,
                    total_tokens: self.total_tokens,
                },
                cost: CostUsage {
                    prompt_cost: self.prompt_cost.map(Usd::from_nanos),
                    completion_cost: self.completion_cost.map(Usd::from_nanos),
                    total_cost: self.total_cost.map(Usd::from_nanos),
                },
            },
        )
    }
}

impl ClickHouseStorage {
    /// Replaces the token counts and costs of `runs` (their own) by their
    /// rollups.
    pub(crate) async fn apply_rollups(
        &self,
        scope: &WorkspaceScope,
        runs: &mut [&mut RunSummary],
    ) -> Result<(), StorageError> {
        if runs.is_empty() {
            return Ok(());
        }
        let traces = unique(runs.iter().map(|r| r.trace_id.to_string()));
        let rolled = self.read_rollups(scope, &traces).await?;
        for run in runs.iter_mut() {
            let rollup = rolled.of(run.trace_id, run.id, run.is_root);
            run.tokens = rollup.tokens;
            run.cost = rollup.cost;
        }
        Ok(())
    }

    /// The rollups of the runs of the traces `traces`: their totals, and
    /// the subtree sums from one read of their runs' own usage.
    pub(crate) async fn read_rollups(
        &self,
        scope: &WorkspaceScope,
        traces: &[String],
    ) -> Result<Rollups, StorageError> {
        if traces.is_empty() {
            return Ok(Rollups::default());
        }
        let (runs, totals) = tokio::try_join!(
            self.subtree_rollups(scope, traces),
            self.trace_totals(scope, traces),
        )?;
        Ok(Rollups {
            runs,
            traces: totals,
        })
    }

    /// The totals of the traces `traces` over every model run.
    pub(crate) async fn trace_totals(
        &self,
        scope: &WorkspaceScope,
        traces: &[String],
    ) -> Result<HashMap<TraceId, Rollup>, StorageError> {
        let sql = format!(
            "{roots} SELECT trace_id, prompt_tokens, completion_tokens, total_tokens, \
               prompt_cost, completion_cost, total_cost FROM roots",
            roots = roots_cte("{traces:Array(UUID)}"),
        );
        let rows = self
            .client
            .query_raw(&sql)
            .param("ws", scope.workspace_id().as_uuid().to_string())
            .param("traces", traces)
            .fetch_all::<TotalsRow>()
            .await
            .map_err(|e| classify(&e))?;
        Ok(rows.into_iter().map(TotalsRow::into_rollup).collect())
    }

    /// The rollup of each run of the traces `traces` over its subtree, from
    /// at most [`MAX_ROLLUP_RUNS_PER_TRACE`] runs of each trace.
    async fn subtree_rollups(
        &self,
        scope: &WorkspaceScope,
        traces: &[String],
    ) -> Result<HashMap<(TraceId, RunId), Rollup>, StorageError> {
        let sql = format!(
            "SELECT trace_id, run_id, parent_run_id, dotted_order, run_type, prompt_tokens, \
               completion_tokens, total_tokens, prompt_cost, completion_cost, total_cost \
             FROM ({own}) \
             ORDER BY trace_id, {RUN_ID_KEY} \
             LIMIT {MAX_ROLLUP_RUNS_PER_TRACE} BY trace_id",
            own = own_usage("{traces:Array(UUID)}"),
        );
        let rows = self
            .client
            .query_raw(&sql)
            .param("ws", scope.workspace_id().as_uuid().to_string())
            .param("traces", traces)
            .fetch_all::<OwnRow>()
            .await
            .map_err(|e| classify(&e))?;
        let mut by_trace: HashMap<TraceId, Vec<UsageNode>> = HashMap::new();
        for row in rows {
            let (trace, node) = row.into_node();
            by_trace.entry(trace).or_default().push(node);
        }
        let mut rolled = HashMap::new();
        for (trace, nodes) in by_trace {
            for (run, rollup) in rollups(&nodes) {
                rolled.insert((trace, run), rollup);
            }
        }
        Ok(rolled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sum_past_the_bounds_of_usd_saturates_on_its_own_side() {
        assert_eq!(usd(1_500), Usd::from_nanos(1_500));
        assert_eq!(usd(i128::from(i64::MAX) + 1), Usd::from_nanos(i64::MAX));
        assert_eq!(usd(i128::from(i64::MIN) - 1), Usd::from_nanos(i64::MIN));
    }
}
