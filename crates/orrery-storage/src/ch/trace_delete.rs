//! Trace deletion in ClickHouse (`docs/contracts/data-model.md` section
//! 4.4, ADR 0034). Reading what a trace occupies before removing it, then
//! removing its rows with synchronous mutations (`ALTER TABLE ... DELETE`
//! with `mutations_sync`), so that the rows and their bytes are gone once
//! the call returns.

use std::collections::{BTreeSet, HashMap};

use orrery_core::ids::{FeedbackId, RunId, TraceId, WorkspaceScope};
use orrery_core::run::BlobPointer;

use super::{ClickHouseStorage, classify};
use crate::error::StorageError;
use crate::storage::{FeedbackFootprint, MAX_TRACE_DELETE, TraceFootprint};

/// One row of a trace's events, as text.
#[derive(clickhouse::Row, serde::Deserialize)]
struct EventRow {
    trace: String,
    project: String,
    run: String,
    hour: i64,
    inputs_ref: Option<String>,
    outputs_ref: Option<String>,
    error_ref: Option<String>,
    events_ref: Option<String>,
    extra_ref: Option<String>,
    serialized_ref: Option<String>,
}

#[derive(clickhouse::Row, serde::Deserialize)]
struct FeedbackRow {
    id: String,
    source: String,
    created: i64,
    modified: i64,
}

#[derive(clickhouse::Row, serde::Deserialize)]
struct AttachmentRow {
    trace: String,
    blob_key: String,
}

/// The most ids one query parameter carries: the client posts each
/// parameter as a form field and ClickHouse refuses a field over 128 KiB,
/// about 3,300 UUIDs.
const MAX_IDS_PER_QUERY: usize = 2_000;

fn check_size(traces: &[TraceId]) -> Result<(), StorageError> {
    if traces.len() > MAX_TRACE_DELETE {
        return Err(StorageError::Invalid(
            orrery_core::error::ValidationError::new("trace_ids", "at most 1,000 traces"),
        ));
    }
    Ok(())
}

fn uuids(ids: impl Iterator<Item = uuid::Uuid>) -> Vec<String> {
    ids.map(|id| id.to_string()).collect()
}

impl ClickHouseStorage {
    pub(crate) async fn read_trace_footprints(
        &self,
        scope: &WorkspaceScope,
        trace_ids: &[TraceId],
    ) -> Result<Vec<TraceFootprint>, StorageError> {
        check_size(trace_ids)?;
        if trace_ids.is_empty() {
            return Ok(Vec::new());
        }
        let ws = scope.workspace_id().as_uuid().to_string();
        let traces = uuids(trace_ids.iter().map(TraceId::as_uuid));
        let rows: Vec<EventRow> = self
            .client
            .query_raw(
                "SELECT toString(trace_id) AS trace, toString(project_id) AS project, \
                        toString(run_id) AS run, \
                        intDiv(toUnixTimestamp64Micro(received_at), 3600000000) AS hour, \
                        inputs_ref, outputs_ref, error_ref, events_ref, extra_ref, serialized_ref \
                 FROM run_events \
                 WHERE workspace_id = {ws:UUID} AND trace_id IN {traces:Array(UUID)}",
            )
            .param("ws", ws.clone())
            .param("traces", traces.clone())
            .fetch_all()
            .await
            .map_err(|e| classify(&e))?;
        let mut footprints: HashMap<TraceId, TraceFootprint> = HashMap::new();
        for row in rows {
            let parse = |text: &str| -> Result<uuid::Uuid, StorageError> {
                text.parse().map_err(|_| {
                    StorageError::Invalid(orrery_core::error::ValidationError::new(
                        "id",
                        "not a UUID",
                    ))
                })
            };
            let trace = TraceId::from_uuid(parse(&row.trace)?);
            let entry = footprints.entry(trace).or_insert_with(|| TraceFootprint {
                trace_id: trace,
                project_ids: BTreeSet::new(),
                run_ids: BTreeSet::new(),
                received_hours: BTreeSet::new(),
                payload_keys: BTreeSet::new(),
                attachment_keys: BTreeSet::new(),
            });
            entry
                .project_ids
                .insert(orrery_core::ids::ProjectId::from_uuid(parse(&row.project)?));
            entry.run_ids.insert(RunId::from_uuid(parse(&row.run)?));
            entry.received_hours.insert(row.hour);
            for pointer in [
                row.inputs_ref,
                row.outputs_ref,
                row.error_ref,
                row.events_ref,
                row.extra_ref,
                row.serialized_ref,
            ]
            .into_iter()
            .flatten()
            {
                if let Ok(pointer) = pointer.parse::<BlobPointer>() {
                    entry.payload_keys.insert(pointer.key().to_owned());
                }
            }
        }
        let attachments: Vec<AttachmentRow> = self
            .client
            .query_raw(
                "SELECT DISTINCT toString(trace_id) AS trace, blob_key FROM run_attachments \
                 WHERE workspace_id = {ws:UUID} AND trace_id IN {traces:Array(UUID)}",
            )
            .param("ws", ws)
            .param("traces", traces)
            .fetch_all()
            .await
            .map_err(|e| classify(&e))?;
        for row in attachments {
            let Ok(uuid) = row.trace.parse() else {
                continue;
            };
            if let Some(entry) = footprints.get_mut(&TraceId::from_uuid(uuid)) {
                entry.attachment_keys.insert(row.blob_key);
            }
        }
        Ok(footprints.into_values().collect())
    }

    pub(crate) async fn read_feedback_footprint(
        &self,
        scope: &WorkspaceScope,
        trace_ids: &[TraceId],
        run_ids: &[RunId],
    ) -> Result<FeedbackFootprint, StorageError> {
        let ws = scope.workspace_id().as_uuid().to_string();
        let mut footprint = FeedbackFootprint::default();
        let lists = trace_ids
            .chunks(MAX_IDS_PER_QUERY)
            .map(|chunk| ("trace_id", uuids(chunk.iter().map(TraceId::as_uuid))))
            .chain(
                run_ids
                    .chunks(MAX_IDS_PER_QUERY)
                    .map(|chunk| ("run_id", uuids(chunk.iter().map(RunId::as_uuid)))),
            );
        for (column, ids) in lists {
            let rows: Vec<FeedbackRow> = self
                .client
                .query_raw(&format!(
                    "SELECT DISTINCT toString(id) AS id, \
                            ifNull(toString(source_run_id), '') AS source, \
                            intDiv(toUnixTimestamp64Micro(created_at), 3600000000) AS created, \
                            intDiv(toUnixTimestamp64Micro(modified_at), 3600000000) AS modified \
                     FROM feedback_v2 \
                     WHERE workspace_id = {{ws:UUID}} AND {column} IN {{ids:Array(UUID)}}"
                ))
                .param("ws", ws.clone())
                .param("ids", ids)
                .fetch_all()
                .await
                .map_err(|e| classify(&e))?;
            for row in rows {
                if let Ok(id) = row.id.parse() {
                    footprint.ids.insert(FeedbackId::from_uuid(id));
                }
                if let Ok(source) = row.source.parse() {
                    footprint.source_runs.insert(RunId::from_uuid(source));
                }
                footprint.hours.extend(row.created..=row.modified);
            }
        }
        Ok(footprint)
    }

    pub(crate) async fn read_workspace_has_rows(
        &self,
        scope: &WorkspaceScope,
    ) -> Result<bool, StorageError> {
        let ws = scope.workspace_id().as_uuid().to_string();
        for table in ["run_events", "runs", "run_attachments", "feedback_v2"] {
            let found: Vec<u8> = self
                .client
                .query_raw(&format!(
                    "SELECT 1 FROM {table} WHERE workspace_id = {{ws:UUID}} LIMIT 1"
                ))
                .param("ws", ws.clone())
                .fetch_all()
                .await
                .map_err(|e| classify(&e))?;
            if !found.is_empty() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(crate) async fn erase_workspace_rows(
        &self,
        scope: &WorkspaceScope,
    ) -> Result<(), StorageError> {
        let ws = scope.workspace_id().as_uuid().to_string();
        for table in ["run_events", "runs", "run_attachments", "feedback_v2"] {
            self.writes
                .query_raw(&format!(
                    "ALTER TABLE {table} DELETE WHERE workspace_id = {{ws:UUID}} \
                     SETTINGS mutations_sync = 1"
                ))
                .param("ws", ws.clone())
                .execute()
                .await
                .map_err(|e| classify(&e))?;
        }
        Ok(())
    }

    pub(crate) async fn delete_trace_rows(
        &self,
        scope: &WorkspaceScope,
        trace_ids: &[TraceId],
        run_ids: &[RunId],
    ) -> Result<(), StorageError> {
        check_size(trace_ids)?;
        let ws = scope.workspace_id().as_uuid().to_string();
        let traces = uuids(trace_ids.iter().map(TraceId::as_uuid));
        if !traces.is_empty() {
            // Feedback by trace too: a row can name a trace whose run was
            // never stored.
            for table in ["run_events", "runs", "run_attachments", "feedback_v2"] {
                self.writes
                    .query_raw(&format!(
                        "ALTER TABLE {table} DELETE \
                         WHERE workspace_id = {{ws:UUID}} AND trace_id IN {{traces:Array(UUID)}} \
                         SETTINGS mutations_sync = 1"
                    ))
                    .param("ws", ws.clone())
                    .param("traces", traces.clone())
                    .execute()
                    .await
                    .map_err(|e| classify(&e))?;
            }
        }
        for chunk in run_ids.chunks(MAX_IDS_PER_QUERY) {
            self.writes
                .query_raw(
                    "ALTER TABLE feedback_v2 DELETE \
                     WHERE workspace_id = {ws:UUID} AND run_id IN {runs:Array(UUID)} \
                     SETTINGS mutations_sync = 1",
                )
                .param("ws", ws.clone())
                .param("runs", uuids(chunk.iter().map(RunId::as_uuid)))
                .execute()
                .await
                .map_err(|e| classify(&e))?;
        }
        Ok(())
    }
}
