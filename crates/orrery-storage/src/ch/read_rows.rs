//! `RowBinary` rows read from the merged views, and their conversion into
//! the read models of `orrery-core`.

use std::collections::BTreeMap;

use orrery_core::ids::{ExampleId, ProjectId, RunId, TraceId};
use orrery_core::run::{
    Attachment, BlobPointer, Payload, RunDetail, RunStatus, RunSummary, RunType, list_preview,
};
use orrery_core::time::Timestamp;
use orrery_core::usage::{CostUsage, TokenUsage, Usd};
use serde::Deserialize;
use uuid::Uuid;

use crate::error::StorageError;

/// The columns of [`SummaryRow`], selected from `runs_merged` or
/// `runs_changed_in`.
pub(crate) const SUMMARY_COLUMNS: &str = "run_id, trace_id, project_id, parent_run_id, \
    is_root, name, run_type, status, start_time, end_time, latency_ms, first_token_time, \
    dotted_order, thread_id, reference_example_id, model, provider, tags, metadata, \
    inputs_preview, outputs_preview, error_preview, prompt_tokens, completion_tokens, \
    total_tokens, prompt_cost, completion_cost, total_cost, event_count, last_event_time, \
    last_received_at, last_heartbeat_at";

/// The merged list state of one run.
#[derive(Debug, clickhouse::Row, Deserialize)]
pub(crate) struct SummaryRow {
    #[serde(with = "clickhouse::serde::uuid")]
    pub run_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    pub trace_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    pub project_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid::option")]
    pub parent_run_id: Option<Uuid>,
    pub is_root: u8,
    pub name: Option<String>,
    pub run_type: Option<String>,
    pub status: String,
    pub start_time: i64,
    pub end_time: Option<i64>,
    pub latency_ms: Option<f64>,
    pub first_token_time: Option<i64>,
    pub dotted_order: Option<String>,
    pub thread_id: Option<String>,
    #[serde(with = "clickhouse::serde::uuid::option")]
    pub reference_example_id: Option<Uuid>,
    pub model: Option<String>,
    pub provider: Option<String>,
    pub tags: Vec<String>,
    pub metadata: BTreeMap<String, String>,
    pub inputs_preview: Option<String>,
    pub outputs_preview: Option<String>,
    pub error_preview: Option<String>,
    pub prompt_tokens: Option<u64>,
    pub completion_tokens: Option<u64>,
    pub total_tokens: Option<u64>,
    pub prompt_cost: Option<i64>,
    pub completion_cost: Option<i64>,
    pub total_cost: Option<i64>,
    pub event_count: u64,
    pub last_event_time: i64,
    pub last_received_at: i64,
    pub last_heartbeat_at: Option<i64>,
}

pub(crate) fn parse_status(status: &str) -> Result<RunStatus, StorageError> {
    RunStatus::ALL
        .into_iter()
        .find(|s| s.as_str() == status)
        .ok_or_else(|| StorageError::Corrupt("unknown run status".to_owned()))
}

fn time(micros: Option<i64>) -> Option<Timestamp> {
    micros.map(Timestamp::from_micros)
}

fn usd(nanos: Option<i64>) -> Option<Usd> {
    nanos.map(Usd::from_nanos)
}

impl SummaryRow {
    pub(crate) fn into_summary(self) -> Result<RunSummary, StorageError> {
        Ok(RunSummary {
            id: RunId::from_uuid(self.run_id),
            trace_id: TraceId::from_uuid(self.trace_id),
            project_id: ProjectId::from_uuid(self.project_id),
            parent_run_id: self.parent_run_id.map(RunId::from_uuid),
            is_root: self.is_root == 1,
            parent_missing: false,
            name: self.name,
            run_type: self.run_type.map(RunType::new),
            status: parse_status(&self.status)?,
            start_time: Timestamp::from_micros(self.start_time),
            end_time: time(self.end_time),
            latency_ms: self.latency_ms,
            first_token_time: time(self.first_token_time),
            dotted_order: self.dotted_order,
            thread_id: self.thread_id,
            reference_example_id: self.reference_example_id.map(ExampleId::from_uuid),
            model: self.model,
            provider: self.provider,
            tags: self.tags,
            metadata: self.metadata,
            inputs_preview: self.inputs_preview,
            outputs_preview: self.outputs_preview,
            error_preview: self.error_preview,
            tokens: TokenUsage {
                prompt_tokens: self.prompt_tokens,
                completion_tokens: self.completion_tokens,
                total_tokens: self.total_tokens,
            },
            cost: CostUsage {
                prompt_cost: usd(self.prompt_cost),
                completion_cost: usd(self.completion_cost),
                total_cost: usd(self.total_cost),
            },
            event_count: self.event_count,
            last_event_time: Some(Timestamp::from_micros(self.last_event_time)),
            last_received_at: Some(Timestamp::from_micros(self.last_received_at)),
            last_heartbeat_at: time(self.last_heartbeat_at),
            feedback_stats: None,
        })
    }
}

/// The columns of [`DetailRow`], selected from `trace_runs`.
pub(crate) const DETAIL_COLUMNS: &str = "run_id, trace_id, project_id, parent_run_id, \
    is_root, name, run_type, status, start_time, end_time, latency_ms, first_token_time, \
    dotted_order, thread_id, reference_example_id, model, provider, tags, metadata, \
    inputs, inputs_ref, outputs, outputs_ref, error, error_ref, events, events_ref, extra, \
    extra_ref, serialized, serialized_ref, prompt_tokens, completion_tokens, total_tokens, \
    prompt_cost, completion_cost, total_cost, usage_details, attributes, links, has_start, \
    event_count, first_event_time, last_event_time, first_received_at, last_received_at, \
    last_heartbeat_at, last_heartbeat_received_at";

/// The full merged state of one run.
#[derive(Debug, clickhouse::Row, Deserialize)]
pub(crate) struct DetailRow {
    #[serde(with = "clickhouse::serde::uuid")]
    pub run_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    pub trace_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    pub project_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid::option")]
    pub parent_run_id: Option<Uuid>,
    pub is_root: u8,
    pub name: Option<String>,
    pub run_type: Option<String>,
    pub status: String,
    pub start_time: i64,
    pub end_time: Option<i64>,
    pub latency_ms: Option<f64>,
    pub first_token_time: Option<i64>,
    pub dotted_order: Option<String>,
    pub thread_id: Option<String>,
    #[serde(with = "clickhouse::serde::uuid::option")]
    pub reference_example_id: Option<Uuid>,
    pub model: Option<String>,
    pub provider: Option<String>,
    pub tags: Vec<String>,
    pub metadata: BTreeMap<String, String>,
    pub inputs: Option<String>,
    pub inputs_ref: Option<String>,
    pub outputs: Option<String>,
    pub outputs_ref: Option<String>,
    pub error: Option<String>,
    pub error_ref: Option<String>,
    pub events: Option<String>,
    pub events_ref: Option<String>,
    pub extra: Option<String>,
    pub extra_ref: Option<String>,
    pub serialized: Option<String>,
    pub serialized_ref: Option<String>,
    pub prompt_tokens: Option<u64>,
    pub completion_tokens: Option<u64>,
    pub total_tokens: Option<u64>,
    pub prompt_cost: Option<i64>,
    pub completion_cost: Option<i64>,
    pub total_cost: Option<i64>,
    pub usage_details: Option<String>,
    pub attributes: Option<String>,
    pub links: Option<String>,
    pub has_start: u8,
    pub event_count: u64,
    pub first_event_time: i64,
    pub last_event_time: i64,
    pub first_received_at: i64,
    pub last_received_at: i64,
    pub last_heartbeat_at: Option<i64>,
    pub last_heartbeat_received_at: Option<i64>,
}

fn payload(text: Option<String>, pointer: Option<String>) -> Result<Option<Payload>, StorageError> {
    let Some(text) = text else {
        return Ok(None);
    };
    let pointer = pointer
        .map(|p| {
            p.parse::<BlobPointer>()
                .map_err(|_| StorageError::Corrupt("invalid blob pointer".to_owned()))
        })
        .transpose()?;
    Ok(Some(Payload { text, pointer }))
}

impl DetailRow {
    pub(crate) fn into_detail(self) -> Result<RunDetail, StorageError> {
        let inputs = payload(self.inputs, self.inputs_ref)?;
        let outputs = payload(self.outputs, self.outputs_ref)?;
        let error = payload(self.error, self.error_ref)?;
        let summary = RunSummary {
            id: RunId::from_uuid(self.run_id),
            trace_id: TraceId::from_uuid(self.trace_id),
            project_id: ProjectId::from_uuid(self.project_id),
            parent_run_id: self.parent_run_id.map(RunId::from_uuid),
            is_root: self.is_root == 1,
            parent_missing: false,
            name: self.name,
            run_type: self.run_type.map(RunType::new),
            status: parse_status(&self.status)?,
            start_time: Timestamp::from_micros(self.start_time),
            end_time: time(self.end_time),
            latency_ms: self.latency_ms,
            first_token_time: time(self.first_token_time),
            dotted_order: self.dotted_order,
            thread_id: self.thread_id,
            reference_example_id: self.reference_example_id.map(ExampleId::from_uuid),
            model: self.model,
            provider: self.provider,
            tags: self.tags,
            metadata: self.metadata,
            inputs_preview: list_preview(inputs.as_ref()),
            outputs_preview: list_preview(outputs.as_ref()),
            error_preview: list_preview(error.as_ref()),
            tokens: TokenUsage {
                prompt_tokens: self.prompt_tokens,
                completion_tokens: self.completion_tokens,
                total_tokens: self.total_tokens,
            },
            cost: CostUsage {
                prompt_cost: usd(self.prompt_cost),
                completion_cost: usd(self.completion_cost),
                total_cost: usd(self.total_cost),
            },
            event_count: self.event_count,
            last_event_time: Some(Timestamp::from_micros(self.last_event_time)),
            last_received_at: Some(Timestamp::from_micros(self.last_received_at)),
            last_heartbeat_at: time(self.last_heartbeat_at),
            feedback_stats: None,
        };
        Ok(RunDetail {
            summary,
            inputs,
            outputs,
            error,
            events: payload(self.events, self.events_ref)?,
            extra: payload(self.extra, self.extra_ref)?,
            serialized: payload(self.serialized, self.serialized_ref)?,
            usage_details: self.usage_details,
            attributes: self.attributes,
            links: self.links,
            attachments: Vec::new(),
            has_start: self.has_start == 1,
            first_event_time: Timestamp::from_micros(self.first_event_time),
            first_received_at: Timestamp::from_micros(self.first_received_at),
            last_heartbeat_received_at: time(self.last_heartbeat_received_at),
        })
    }
}

/// One attachment of a run.
#[derive(Debug, clickhouse::Row, Deserialize)]
pub(crate) struct AttachmentReadRow {
    pub name: String,
    pub content_type: String,
    pub size_bytes: u64,
    pub blake3: String,
    pub blob_key: String,
}

impl From<AttachmentReadRow> for Attachment {
    fn from(row: AttachmentReadRow) -> Self {
        Self {
            name: row.name,
            content_type: row.content_type,
            size_bytes: row.size_bytes,
            blake3: row.blake3,
            blob_key: row.blob_key,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_stored_values_are_reported_as_corrupt() {
        assert!(matches!(
            parse_status("done"),
            Err(StorageError::Corrupt(_))
        ));
        assert_eq!(parse_status("success").unwrap(), RunStatus::Success);
        assert!(payload(Some("x".into()), Some("s3://nope".into())).is_err());
        assert_eq!(payload(None, Some("ignored".into())).unwrap(), None);
    }
}
