//! Run lookups: one run by id (with attachments and feedback stats) and
//! stored run identities.

use orrery_core::ids::{RunId, TraceId, WorkspaceScope};
use orrery_core::run::{Attachment, RunDetail, RunIdentity};
use orrery_core::time::Timestamp;
use serde::Deserialize;
use uuid::Uuid;

use super::read_rows::{AttachmentReadRow, DETAIL_COLUMNS, DetailRow};
use super::{ClickHouseStorage, classify};
use crate::error::StorageError;
use crate::storage::StoredIdentity;

/// The most run ids one identity lookup may name.
pub(crate) const MAX_IDENTITY_LOOKUP: usize = 10_000;

#[derive(Debug, clickhouse::Row, Deserialize)]
struct TraceIdRow {
    #[serde(with = "clickhouse::serde::uuid")]
    trace_id: Uuid,
}

#[derive(Debug, clickhouse::Row, Deserialize)]
struct IdentityRow {
    #[serde(with = "clickhouse::serde::uuid")]
    project_id: Uuid,
    start_time: i64,
    #[serde(with = "clickhouse::serde::uuid")]
    run_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    trace_id: Uuid,
    has_start: u8,
    dotted_order: Option<String>,
}

impl ClickHouseStorage {
    /// The merged state of a run, with attachments.
    pub(crate) async fn read_run(
        &self,
        scope: &WorkspaceScope,
        run_id: RunId,
        trace_hint: Option<TraceId>,
    ) -> Result<Option<RunDetail>, StorageError> {
        let workspace = scope.workspace_id().as_uuid().to_string();
        let traces = match trace_hint {
            Some(trace) => vec![trace],
            // The run's trace through the bloom filter on runs.run_id.
            None => self
                .client
                .query_raw(
                    "SELECT DISTINCT trace_id FROM runs \
                     WHERE workspace_id = {ws:UUID} AND run_id = {run:UUID}",
                )
                .param("ws", &workspace)
                .param("run", run_id.to_string())
                .fetch_all::<TraceIdRow>()
                .await
                .map_err(|e| classify(&e))?
                .into_iter()
                .map(|row| TraceId::from_uuid(row.trace_id))
                .collect(),
        };

        // A run id with conflicting identities (a producer error) has
        // several rows; the most recently changed one wins.
        let mut best: Option<DetailRow> = None;
        for trace in traces {
            let row = self
                .client
                .query_raw(&format!(
                    "SELECT {DETAIL_COLUMNS} \
                     FROM trace_runs(workspace_id = {{ws:UUID}}, trace_id = {{trace:UUID}}) \
                     WHERE run_id = {{run:UUID}} \
                     ORDER BY last_received_at DESC, start_time DESC, project_id \
                     LIMIT 1"
                ))
                .param("ws", &workspace)
                .param("trace", trace.to_string())
                .param("run", run_id.to_string())
                .fetch_optional::<DetailRow>()
                .await
                .map_err(|e| classify(&e))?;
            if let Some(row) = row
                && best
                    .as_ref()
                    .is_none_or(|b| row.last_received_at > b.last_received_at)
            {
                best = Some(row);
            }
        }
        let Some(row) = best else {
            return Ok(None);
        };
        let mut detail = row.into_detail()?;
        detail.attachments = self
            .attachments(scope, detail.summary.trace_id, run_id)
            .await?;
        detail.summary.feedback_stats = Some(
            self.run_feedback_stats(scope, &[run_id])
                .await?
                .remove(&run_id)
                .unwrap_or_default(),
        );
        Ok(Some(detail))
    }

    /// A run's attachments by name (the latest upload of each name).
    async fn attachments(
        &self,
        scope: &WorkspaceScope,
        trace_id: TraceId,
        run_id: RunId,
    ) -> Result<Vec<Attachment>, StorageError> {
        let rows = self
            .client
            .query_raw(
                "SELECT name, content_type, size_bytes, toString(blake3) AS blake3, blob_key \
                 FROM run_attachments FINAL \
                 WHERE workspace_id = {ws:UUID} AND trace_id = {trace:UUID} \
                   AND run_id = {run:UUID} \
                 ORDER BY name",
            )
            .param("ws", scope.workspace_id().as_uuid().to_string())
            .param("trace", trace_id.to_string())
            .param("run", run_id.to_string())
            .fetch_all::<AttachmentReadRow>()
            .await
            .map_err(|e| classify(&e))?;
        Ok(rows.into_iter().map(Attachment::from).collect())
    }

    /// The stored identities of the given runs.
    pub(crate) async fn read_identities(
        &self,
        scope: &WorkspaceScope,
        run_ids: &[RunId],
    ) -> Result<Vec<StoredIdentity>, StorageError> {
        if run_ids.is_empty() {
            return Ok(Vec::new());
        }
        if run_ids.len() > MAX_IDENTITY_LOOKUP {
            return Err(StorageError::Invalid(
                orrery_core::error::ValidationError::new(
                    "run_ids",
                    format!("at most {MAX_IDENTITY_LOOKUP} runs per lookup"),
                ),
            ));
        }
        let ids: Vec<String> = run_ids.iter().map(ToString::to_string).collect();
        let rows = self
            .client
            .query_raw(
                "SELECT project_id, start_time, run_id, any(trace_id) AS trace_id, \
                        max(has_start) AS has_start, \
                        argMaxIfMerge(dotted_order) AS dotted_order \
                 FROM runs \
                 WHERE workspace_id = {ws:UUID} AND run_id IN {ids:Array(UUID)} \
                 GROUP BY project_id, start_time, run_id",
            )
            .param("ws", scope.workspace_id().as_uuid().to_string())
            .param("ids", ids)
            .fetch_all::<IdentityRow>()
            .await
            .map_err(|e| classify(&e))?;
        Ok(rows
            .into_iter()
            .map(|row| StoredIdentity {
                identity: RunIdentity {
                    workspace_id: scope.workspace_id(),
                    project_id: orrery_core::ids::ProjectId::from_uuid(row.project_id),
                    trace_id: TraceId::from_uuid(row.trace_id),
                    run_id: RunId::from_uuid(row.run_id),
                    start_time: Timestamp::from_micros(row.start_time),
                },
                has_start: row.has_start == 1,
                dotted_order: row.dotted_order,
            })
            .collect())
    }
}
