//! Trace trees.

use orrery_core::ids::{ProjectId, RunId, TraceId, WorkspaceScope};
use orrery_core::run::RunType;
use orrery_core::time::Timestamp;
use orrery_core::trace::{SkeletonRow, TraceTree, build_trace_tree};
use orrery_core::usage::Usd;
use serde::Deserialize;
use uuid::Uuid;

use super::read_rows::parse_status;
use super::runs::{IDENTITY_ORDER, unique};
use super::sql::{RUN_ID_KEY, TRACE_ID_KEY};
use super::{ClickHouseStorage, classify};
use crate::error::StorageError;
use crate::storage::{MAX_TRACE_LOOKUP, MAX_TRACE_RUNS};

/// The payload-free columns of a run in a trace, with the trace's run
/// count.
#[derive(Debug, clickhouse::Row, Deserialize)]
struct SkeletonReadRow {
    #[serde(with = "clickhouse::serde::uuid")]
    trace_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    run_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid::option")]
    parent_run_id: Option<Uuid>,
    #[serde(with = "clickhouse::serde::uuid")]
    project_id: Uuid,
    name: Option<String>,
    run_type: Option<String>,
    status: String,
    start_time: i64,
    end_time: Option<i64>,
    latency_ms: Option<f64>,
    dotted_order: Option<String>,
    total_tokens: Option<u64>,
    total_cost: Option<i64>,
    model: Option<String>,
    run_count: u64,
    has_start: u8,
    last_received_at: i64,
    identity_conflict: u8,
}

/// The skeleton columns of `trace_runs` and `traces_runs`, with the
/// trace's run count.
const SKELETON_COLUMNS: &str = "trace_id, run_id, parent_run_id, project_id, name, run_type, \
    status, start_time, end_time, latency_ms, dotted_order, total_tokens, total_cost, model, \
    count() OVER (PARTITION BY trace_id) AS run_count, has_start, last_received_at, identity_conflict";

impl SkeletonReadRow {
    fn into_skeleton(self) -> Result<SkeletonRow, StorageError> {
        Ok(SkeletonRow {
            id: RunId::from_uuid(self.run_id),
            parent_run_id: self.parent_run_id.map(RunId::from_uuid),
            project_id: ProjectId::from_uuid(self.project_id),
            name: self.name,
            run_type: self.run_type.map(RunType::new),
            status: parse_status(&self.status)?,
            start_time: Timestamp::from_micros(self.start_time),
            end_time: self.end_time.map(Timestamp::from_micros),
            latency_ms: self.latency_ms,
            dotted_order: self.dotted_order,
            total_tokens: self.total_tokens,
            total_cost: self.total_cost.map(Usd::from_nanos),
            model: self.model,
            has_start: self.has_start == 1,
            last_received_at: Timestamp::from_micros(self.last_received_at),
            identity_conflict: self.identity_conflict == 1,
        })
    }
}

impl ClickHouseStorage {
    /// The tree of a trace: its runs as skeletons (at most
    /// [`MAX_TRACE_RUNS`], earliest first), merged on read from one key
    /// range of `run_events`.
    pub(crate) async fn read_trace(
        &self,
        scope: &WorkspaceScope,
        trace_id: TraceId,
    ) -> Result<Option<TraceTree>, StorageError> {
        let rows = self
            .client
            .query_raw(&format!(
                "SELECT {SKELETON_COLUMNS} \
                 FROM (SELECT *, count() OVER (PARTITION BY run_id) > 1 AS identity_conflict \
                   FROM trace_runs(workspace_id = {{ws:UUID}}, trace_id = {{trace:UUID}}) \
                   ORDER BY {IDENTITY_ORDER} LIMIT 1 BY run_id) \
                 ORDER BY start_time, {RUN_ID_KEY} \
                 LIMIT {{limit:UInt64}}"
            ))
            .param("ws", scope.workspace_id().as_uuid().to_string())
            .param("trace", trace_id.to_string())
            .param("limit", MAX_TRACE_RUNS)
            .fetch_all::<SkeletonReadRow>()
            .await
            .map_err(|e| classify(&e))?;
        let Some(run_count) = rows.first().map(|row| row.run_count) else {
            return Ok(None);
        };
        let skeletons = rows
            .into_iter()
            .map(SkeletonReadRow::into_skeleton)
            .collect::<Result<Vec<_>, StorageError>>()?;
        let mut tree = build_trace_tree(trace_id, skeletons, run_count);
        self.whole_totals(scope, std::slice::from_mut(&mut tree))
            .await?;
        Ok(Some(tree))
    }

    /// Sets the totals of the trees that hold fewer runs than their traces
    /// (over [`MAX_TRACE_RUNS`]) to their traces' totals over every model
    /// run, as their root runs' rollups and filters have them.
    async fn whole_totals(
        &self,
        scope: &WorkspaceScope,
        trees: &mut [TraceTree],
    ) -> Result<(), StorageError> {
        let truncated = |tree: &TraceTree| {
            u64::try_from(tree.runs.iter().filter(|r| !r.placeholder).count()).unwrap_or(u64::MAX)
                < tree.run_count
        };
        let traces: Vec<String> = trees
            .iter()
            .filter(|tree| truncated(tree))
            .map(|tree| tree.trace_id.to_string())
            .collect();
        if traces.is_empty() {
            return Ok(());
        }
        let totals = self.trace_totals(scope, &traces).await?;
        for tree in trees.iter_mut().filter(|tree| truncated(tree)) {
            let total = totals.get(&tree.trace_id).copied().unwrap_or_default();
            tree.total_tokens = total.tokens.total_tokens;
            tree.total_cost = total.cost.total_cost;
            let roots = tree
                .runs
                .iter_mut()
                .filter(|r| r.parent_run_id.is_none() && !r.placeholder);
            for root in roots {
                root.total_tokens = total.tokens.total_tokens;
                root.total_cost = total.cost.total_cost;
            }
        }
        Ok(())
    }

    /// The trees of several traces, at most [`MAX_TRACE_RUNS`] runs over
    /// all of them (earliest first within each trace).
    pub(crate) async fn read_traces(
        &self,
        scope: &WorkspaceScope,
        trace_ids: &[TraceId],
    ) -> Result<Vec<TraceTree>, StorageError> {
        if trace_ids.is_empty() {
            return Ok(Vec::new());
        }
        if trace_ids.len() > MAX_TRACE_LOOKUP {
            return Err(StorageError::Invalid(
                orrery_core::error::ValidationError::new(
                    "trace_ids",
                    format!("at most {MAX_TRACE_LOOKUP} traces per lookup"),
                ),
            ));
        }
        let traces = unique(trace_ids.iter().map(ToString::to_string));
        let rows = self
            .client
            .query_raw(&format!(
                "SELECT {SKELETON_COLUMNS} \
                 FROM (SELECT *, count() OVER (PARTITION BY trace_id, run_id) > 1 AS identity_conflict \
                   FROM traces_runs(workspace_id = {{ws:UUID}}, trace_ids = {{traces:Array(UUID)}}) \
                   ORDER BY {IDENTITY_ORDER} LIMIT 1 BY trace_id, run_id) \
                 ORDER BY {TRACE_ID_KEY}, start_time, {RUN_ID_KEY} \
                 LIMIT {{limit:UInt64}}"
            ))
            .param("ws", scope.workspace_id().as_uuid().to_string())
            .param("traces", traces)
            .param("limit", MAX_TRACE_RUNS)
            .fetch_all::<SkeletonReadRow>()
            .await
            .map_err(|e| classify(&e))?;
        let mut trees = Vec::new();
        let mut current: Option<(Uuid, u64, Vec<SkeletonRow>)> = None;
        for row in rows {
            let trace = row.trace_id;
            if current.as_ref().is_none_or(|(id, _, _)| *id != trace) {
                if let Some((id, count, skeletons)) = current.take() {
                    trees.push(build_trace_tree(TraceId::from_uuid(id), skeletons, count));
                }
                current = Some((trace, row.run_count, Vec::new()));
            }
            if let Some((_, _, skeletons)) = current.as_mut() {
                skeletons.push(row.into_skeleton()?);
            }
        }
        if let Some((id, count, skeletons)) = current {
            trees.push(build_trace_tree(TraceId::from_uuid(id), skeletons, count));
        }
        self.whole_totals(scope, &mut trees).await?;
        Ok(trees)
    }
}
