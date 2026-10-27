//! Trace trees.

use orrery_core::ids::{ProjectId, RunId, TraceId, WorkspaceScope};
use orrery_core::run::RunType;
use orrery_core::time::Timestamp;
use orrery_core::trace::{SkeletonRow, TraceTree, build_trace_tree};
use orrery_core::usage::Usd;
use serde::Deserialize;
use uuid::Uuid;

use super::read_rows::parse_status;
use super::{ClickHouseStorage, classify};
use crate::error::StorageError;
use crate::storage::MAX_TRACE_RUNS;

/// The payload-free columns of a run in a trace, with the trace's run
/// count.
#[derive(Debug, clickhouse::Row, Deserialize)]
struct SkeletonReadRow {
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
            .query_raw(
                "SELECT run_id, parent_run_id, project_id, name, run_type, status, start_time, \
                        end_time, latency_ms, dotted_order, total_tokens, total_cost, model, \
                        count() OVER () AS run_count \
                 FROM trace_runs(workspace_id = {ws:UUID}, trace_id = {trace:UUID}) \
                 ORDER BY start_time, run_id \
                 LIMIT {limit:UInt64}",
            )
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
            .map(|row| {
                Ok(SkeletonRow {
                    id: RunId::from_uuid(row.run_id),
                    parent_run_id: row.parent_run_id.map(RunId::from_uuid),
                    project_id: ProjectId::from_uuid(row.project_id),
                    name: row.name,
                    run_type: row.run_type.map(RunType::new),
                    status: parse_status(&row.status)?,
                    start_time: Timestamp::from_micros(row.start_time),
                    end_time: row.end_time.map(Timestamp::from_micros),
                    latency_ms: row.latency_ms,
                    dotted_order: row.dotted_order,
                    total_tokens: row.total_tokens,
                    total_cost: row.total_cost.map(Usd::from_nanos),
                    model: row.model,
                })
            })
            .collect::<Result<Vec<_>, StorageError>>()?;
        Ok(Some(build_trace_tree(trace_id, skeletons, run_count)))
    }
}
