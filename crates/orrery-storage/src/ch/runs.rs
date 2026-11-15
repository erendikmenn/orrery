//! Run lookups: one run by id or many by trace and id (with attachments
//! and feedback stats), and stored run identities.

use std::collections::{HashMap, HashSet};

use orrery_core::ids::{ProjectId, RunId, TraceId, WorkspaceScope};
use orrery_core::run::{
    Attachment, IdentityPreference, RunDetail, RunIdentity, identity_preference,
};
use orrery_core::time::Timestamp;
use serde::Deserialize;
use uuid::Uuid;

use super::read_rows::{AttachmentReadRow, DETAIL_COLUMNS, DetailRow};
use super::{ClickHouseStorage, classify};
use crate::error::StorageError;
use crate::storage::{MAX_RUN_LOOKUP, RunKey, RunLocation, StoredIdentity};

/// The most run ids one identity lookup may name.
pub(crate) const MAX_IDENTITY_LOOKUP: usize = 10_000;

#[derive(Debug, clickhouse::Row, Deserialize)]
struct TraceIdRow {
    #[serde(with = "clickhouse::serde::uuid")]
    trace_id: Uuid,
}

/// An attachment with the run it belongs to.
#[derive(Debug, clickhouse::Row, Deserialize)]
struct KeyedAttachmentRow {
    #[serde(with = "clickhouse::serde::uuid")]
    trace_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    run_id: Uuid,
    name: String,
    content_type: String,
    size_bytes: u64,
    blake3: String,
    blob_key: String,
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
    last_received_at: i64,
    dotted_order: Option<String>,
}

/// SQL equivalent of core `identity_preference` within one workspace. UUID
/// text ordering is network-byte ordering, independent of ClickHouse UUID sorting.
pub(super) const IDENTITY_ORDER: &str = "has_start DESC, last_received_at DESC, toString(project_id), toString(trace_id), toString(run_id), start_time";

fn preference(row: &DetailRow) -> IdentityPreference {
    identity_preference(
        ProjectId::from_uuid(row.project_id),
        TraceId::from_uuid(row.trace_id),
        RunId::from_uuid(row.run_id),
        Timestamp::from_micros(row.start_time),
        row.has_start == 1,
        Timestamp::from_micros(row.last_received_at),
    )
}

impl ClickHouseStorage {
    /// Original metadata for the exact blob named by a legacy signed URL.
    /// Do not use FINAL: an older retained upload can still have a URL.
    pub(crate) async fn read_attachment_by_blob_key(
        &self,
        scope: &WorkspaceScope,
        run_id: RunId,
        key: &str,
    ) -> Result<Option<Attachment>, StorageError> {
        let row = self
            .client
            .query_raw(
                "SELECT name, content_type, size_bytes, toString(blake3) AS blake3, blob_key \
             FROM run_attachments WHERE workspace_id = {ws:UUID} \
               AND run_id = {run:UUID} AND blob_key = {key:String} LIMIT 1",
            )
            .param("ws", scope.workspace_id().as_uuid().to_string())
            .param("run", run_id.to_string())
            .param("key", key)
            .fetch_optional::<AttachmentReadRow>()
            .await
            .map_err(|e| classify(&e))?;
        Ok(row.map(Attachment::from))
    }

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
                    "SELECT DISTINCT trace_id FROM run_events \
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

        // A run id with conflicting identities (a producer error, or an
        // update without project written to `default` while its create
        // went to its project) has several rows: the one that holds the
        // run's start wins, then the most recently changed one, the same
        // choice the trace reads make.
        let mut best: Option<DetailRow> = None;
        for trace in traces {
            let row = self
                .client
                .query_raw(&format!(
                    "SELECT {DETAIL_COLUMNS} \
                     FROM trace_runs(workspace_id = {{ws:UUID}}, trace_id = {{trace:UUID}}) \
                     WHERE run_id = {{run:UUID}} \
                     ORDER BY {IDENTITY_ORDER} \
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
                    .is_none_or(|b| preference(&row) > preference(b))
            {
                best = Some(row);
            }
        }
        let Some(row) = best else {
            return Ok(None);
        };
        let mut detail = row.into_detail()?;
        self.apply_rollups(scope, &mut [&mut detail.summary])
            .await?;
        detail.attachments = self
            .attachments(scope, detail.summary.trace_id, run_id)
            .await?;
        detail.summary.feedback_stats = Some(
            self.run_feedback_stats(scope, &[RunLocation::of(&detail.summary)])
                .await?
                .remove(&run_id)
                .unwrap_or_default(),
        );
        Ok(Some(detail))
    }

    /// The merged state of several runs named with their traces, with
    /// attachments and feedback stats.
    pub(crate) async fn read_runs(
        &self,
        scope: &WorkspaceScope,
        keys: &[RunKey],
    ) -> Result<Vec<RunDetail>, StorageError> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        if keys.len() > MAX_RUN_LOOKUP {
            return Err(StorageError::Invalid(
                orrery_core::error::ValidationError::new(
                    "runs",
                    format!("at most {MAX_RUN_LOOKUP} runs per lookup"),
                ),
            ));
        }
        let wanted: HashSet<RunKey> = keys.iter().copied().collect();
        let traces: Vec<String> = unique(keys.iter().map(|k| k.trace_id.to_string()));
        let runs: Vec<String> = unique(keys.iter().map(|k| k.run_id.to_string()));
        let workspace = scope.workspace_id().as_uuid().to_string();
        let rows = self
            .client
            .query_raw(&format!(
                "SELECT {DETAIL_COLUMNS} \
                 FROM traces_runs(workspace_id = {{ws:UUID}}, trace_ids = {{traces:Array(UUID)}}) \
                 WHERE run_id IN {{runs:Array(UUID)}}"
            ))
            .param("ws", &workspace)
            .param("traces", traces.clone())
            .param("runs", runs.clone())
            .fetch_all::<DetailRow>()
            .await
            .map_err(|e| classify(&e))?;
        // The IN lists pair every trace with every run; keep the asked
        // pairs, and of a run id stored under conflicting identities (a
        // producer error) the most recently changed row, as `read_run`
        // does.
        let mut best: HashMap<RunKey, DetailRow> = HashMap::new();
        for row in rows {
            let key = RunKey {
                trace_id: TraceId::from_uuid(row.trace_id),
                run_id: RunId::from_uuid(row.run_id),
            };
            if !wanted.contains(&key) {
                continue;
            }
            match best.get(&key) {
                Some(kept) if preference(kept) >= preference(&row) => {}
                _ => {
                    best.insert(key, row);
                }
            }
        }
        let mut details = best
            .into_values()
            .map(DetailRow::into_detail)
            .collect::<Result<Vec<_>, _>>()?;
        if details.is_empty() {
            return Ok(details);
        }

        self.apply_rollups(
            scope,
            &mut details
                .iter_mut()
                .map(|d| &mut d.summary)
                .collect::<Vec<_>>(),
        )
        .await?;
        let mut attachments = self.attachments_of(&workspace, &traces, &runs).await?;
        let locations: Vec<RunLocation> = details
            .iter()
            .map(|d| RunLocation::of(&d.summary))
            .collect();
        let mut stats = self.run_feedback_stats(scope, &locations).await?;
        for detail in &mut details {
            let key = RunKey {
                trace_id: detail.summary.trace_id,
                run_id: detail.summary.id,
            };
            detail.attachments = attachments.remove(&key).unwrap_or_default();
            detail.summary.feedback_stats =
                Some(stats.remove(&detail.summary.id).unwrap_or_default());
        }
        Ok(details)
    }

    /// The attachments of the runs among `traces` x `runs`, by run.
    async fn attachments_of(
        &self,
        workspace: &str,
        traces: &[String],
        runs: &[String],
    ) -> Result<HashMap<RunKey, Vec<Attachment>>, StorageError> {
        let rows = self
            .client
            .query_raw(
                "SELECT trace_id, run_id, name, content_type, size_bytes, \
                        toString(blake3) AS blake3, blob_key \
                 FROM run_attachments FINAL \
                 WHERE workspace_id = {ws:UUID} AND trace_id IN {traces:Array(UUID)} \
                   AND run_id IN {runs:Array(UUID)} \
                 ORDER BY trace_id, run_id, name",
            )
            .param("ws", workspace)
            .param("traces", traces.to_vec())
            .param("runs", runs.to_vec())
            .fetch_all::<KeyedAttachmentRow>()
            .await
            .map_err(|e| classify(&e))?;
        let mut by_run: HashMap<RunKey, Vec<Attachment>> = HashMap::new();
        for row in rows {
            let key = RunKey {
                trace_id: TraceId::from_uuid(row.trace_id),
                run_id: RunId::from_uuid(row.run_id),
            };
            by_run.entry(key).or_default().push(Attachment {
                name: row.name,
                content_type: row.content_type,
                size_bytes: row.size_bytes,
                blake3: row.blake3,
                blob_key: row.blob_key,
            });
        }
        Ok(by_run)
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

    /// Which of `keys` an attachment row of `run_ids` points to (any
    /// version: without `FINAL`, so a key is kept until its row is merged
    /// away).
    pub(crate) async fn read_attachment_keys(
        &self,
        scope: &WorkspaceScope,
        run_ids: &[RunId],
        keys: &[String],
    ) -> Result<std::collections::HashSet<String>, StorageError> {
        if run_ids.is_empty() || keys.is_empty() {
            return Ok(std::collections::HashSet::new());
        }
        if run_ids.len() > 10_000 || keys.len() > 10_000 {
            return Err(StorageError::Invalid(
                orrery_core::error::ValidationError::new("keys", "at most 10,000 runs and keys"),
            ));
        }
        let found: Vec<String> = self
            .client
            .query_raw(
                "SELECT DISTINCT blob_key FROM run_attachments \
                 WHERE workspace_id = {ws:UUID} AND run_id IN {runs:Array(UUID)} \
                   AND blob_key IN {keys:Array(String)}",
            )
            .param("ws", scope.workspace_id().as_uuid().to_string())
            .param(
                "runs",
                run_ids.iter().map(ToString::to_string).collect::<Vec<_>>(),
            )
            .param("keys", keys.to_vec())
            .fetch_all::<String>()
            .await
            .map_err(|e| classify(&e))?;
        Ok(found.into_iter().collect())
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
                &format!("SELECT project_id, start_time, run_id, trace_id, \
                        max(kind = 'start') AS has_start, max(received_at) AS last_received_at, \
                        argMaxIf(dotted_order, (toUInt8(kind != 'heartbeat'), event_time, toUInt8(kind), seq, UUIDToNum(event_id)), isNotNull(dotted_order)) AS dotted_order \
                 FROM run_events \
                 WHERE workspace_id = {{ws:UUID}} AND run_id IN {{ids:Array(UUID)}} \
                 GROUP BY project_id, start_time, trace_id, run_id ORDER BY {IDENTITY_ORDER}"),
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
                last_received_at: Timestamp::from_micros(row.last_received_at),
                dotted_order: row.dotted_order,
            })
            .collect())
    }
}

/// The distinct values of `items`, in first-seen order.
pub(crate) fn unique(items: impl Iterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    items.filter(|item| seen.insert(item.clone())).collect()
}
