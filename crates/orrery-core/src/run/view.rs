//! Read models of merged runs: the list view ([`RunSummary`], payload
//! previews only) and the detail view ([`RunDetail`], full payloads).
//!
//! Field names follow `api/openapi.yaml` (`RunSummary`, `RunDetail`).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::feedback::FeedbackStats;
use crate::ids::{ExampleId, ProjectId, RunId, TraceId};
use crate::run::event::{RunFields, RunIdentity};
use crate::run::merge::{MergedRun, RunStatus};
use crate::run::payload::{LIST_PREVIEW_CHARS, Payload, truncate_chars};
use crate::run::run_type::RunType;
use crate::time::Timestamp;
use crate::usage::{CostUsage, TokenUsage};

/// The merged state of a run for lists: payloads as previews of their
/// first 2,048 characters.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunSummary {
    /// The run id.
    pub id: RunId,
    /// The trace.
    pub trace_id: TraceId,
    /// The project.
    pub project_id: ProjectId,
    /// The parent run.
    pub parent_run_id: Option<RunId>,
    /// Whether the run has no parent.
    pub is_root: bool,
    /// Whether a root-only listing lists the run because its parent was
    /// never stored: its trace has no root and has been quiet for the
    /// settle window (`docs/contracts/data-model.md` section 5.7, ADR 0041).
    /// Derived at read time and set only by those listings; omitted when
    /// false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub parent_missing: bool,
    /// `None` until an event naming the run arrives.
    pub name: Option<String>,
    /// The run type.
    pub run_type: Option<RunType>,
    /// The derived status.
    pub status: RunStatus,
    /// The identity start time.
    pub start_time: Timestamp,
    /// The end time.
    pub end_time: Option<Timestamp>,
    /// Milliseconds from start to end.
    pub latency_ms: Option<f64>,
    /// Time of the first streamed token.
    pub first_token_time: Option<Timestamp>,
    /// Stored `dotted_order` (LangSmith runs).
    pub dotted_order: Option<String>,
    /// The thread.
    pub thread_id: Option<String>,
    /// The dataset example of an experiment run.
    pub reference_example_id: Option<ExampleId>,
    /// Model name.
    pub model: Option<String>,
    /// Model provider.
    pub provider: Option<String>,
    /// Tags (empty when none were sent).
    pub tags: Vec<String>,
    /// The flattened metadata index.
    pub metadata: BTreeMap<String, String>,
    /// The first 2,048 characters of the inputs JSON.
    pub inputs_preview: Option<String>,
    /// The first 2,048 characters of the outputs JSON.
    pub outputs_preview: Option<String>,
    /// The first 2,048 characters of the error JSON.
    pub error_preview: Option<String>,
    /// Token counts.
    #[serde(flatten)]
    pub tokens: TokenUsage,
    /// Costs.
    #[serde(flatten)]
    pub cost: CostUsage,
    /// Number of events received.
    pub event_count: u64,
    /// Latest event time.
    pub last_event_time: Option<Timestamp>,
    /// Latest receive time.
    pub last_received_at: Option<Timestamp>,
    /// Latest heartbeat time.
    pub last_heartbeat_at: Option<Timestamp>,
    /// Feedback statistics per key, when requested.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feedback_stats: Option<FeedbackStats>,
}

/// One attachment of a run (the bytes are in the blob store).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    /// Attachment name, unique per run.
    pub name: String,
    /// Content type as uploaded.
    pub content_type: String,
    /// Size in bytes.
    pub size_bytes: u64,
    /// BLAKE3 hash of the bytes (64 lowercase hex digits).
    pub blake3: String,
    /// The blob key of the bytes (internal; never returned by the API).
    #[serde(skip)]
    pub blob_key: String,
}

/// An attachment written for a run by an ingest request. A later upload
/// of the same name replaces an earlier one (greater `seq` wins).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunAttachment {
    /// The run the attachment belongs to.
    pub identity: RunIdentity,
    /// The attachment.
    pub attachment: Attachment,
    /// The `seq` of the event that carried it.
    pub seq: u64,
    /// When it was received.
    pub received_at: Timestamp,
}

/// The full merged state of a run.
#[derive(Clone, Debug, PartialEq)]
pub struct RunDetail {
    /// The list fields.
    pub summary: RunSummary,
    /// Inputs.
    pub inputs: Option<Payload>,
    /// Outputs.
    pub outputs: Option<Payload>,
    /// Error.
    pub error: Option<Payload>,
    /// Events.
    pub events: Option<Payload>,
    /// LangSmith `extra`.
    pub extra: Option<Payload>,
    /// LangSmith `serialized`.
    pub serialized: Option<Payload>,
    /// Token and cost details (JSON object text).
    pub usage_details: Option<String>,
    /// Raw OpenTelemetry attributes (JSON object text).
    pub attributes: Option<String>,
    /// OpenTelemetry span links (JSON array text).
    pub links: Option<String>,
    /// Attachments, by name.
    pub attachments: Vec<Attachment>,
    /// A start (LangSmith create) was received.
    pub has_start: bool,
    /// Earliest event time.
    pub first_event_time: Timestamp,
    /// Earliest receive time.
    pub first_received_at: Timestamp,
    /// Latest heartbeat receive time.
    pub last_heartbeat_received_at: Option<Timestamp>,
}

/// The list preview of a payload.
pub fn list_preview(payload: Option<&Payload>) -> Option<String> {
    payload.map(|p| truncate_chars(&p.text, LIST_PREVIEW_CHARS).to_owned())
}

fn summary_of(identity: &RunIdentity, fields: &RunFields, run: &MergedRun) -> RunSummary {
    RunSummary {
        id: identity.run_id,
        trace_id: identity.trace_id,
        project_id: identity.project_id,
        parent_run_id: fields.parent_run_id,
        is_root: run.is_root(),
        parent_missing: false,
        name: fields.name.clone(),
        run_type: fields.run_type.clone(),
        status: run.status(),
        start_time: identity.start_time,
        end_time: fields.end_time,
        latency_ms: run.latency_ms(),
        first_token_time: fields.first_token_time,
        dotted_order: fields.dotted_order.clone(),
        thread_id: fields.thread_id.clone(),
        reference_example_id: fields.reference_example_id,
        model: fields.model.clone(),
        provider: fields.provider.clone(),
        tags: fields.tags.clone().unwrap_or_default(),
        metadata: fields.metadata.clone().unwrap_or_default(),
        inputs_preview: list_preview(fields.inputs.as_ref()),
        outputs_preview: list_preview(fields.outputs.as_ref()),
        error_preview: list_preview(fields.error.as_ref()),
        tokens: fields.tokens,
        cost: fields.cost,
        event_count: run.stats.event_count,
        last_event_time: Some(run.stats.last_event_time),
        last_received_at: Some(run.stats.last_received_at),
        last_heartbeat_at: run.stats.last_heartbeat_at,
        feedback_stats: None,
    }
}

impl MergedRun {
    /// The list view of this run (without feedback stats).
    pub fn summary(&self) -> RunSummary {
        summary_of(&self.identity, &self.fields, self)
    }

    /// The detail view of this run (without attachments and feedback
    /// stats).
    pub fn detail(&self) -> RunDetail {
        RunDetail {
            summary: self.summary(),
            inputs: self.fields.inputs.clone(),
            outputs: self.fields.outputs.clone(),
            error: self.fields.error.clone(),
            events: self.fields.events.clone(),
            extra: self.fields.extra.clone(),
            serialized: self.fields.serialized.clone(),
            usage_details: self.fields.usage_details.clone(),
            attributes: self.fields.attributes.clone(),
            links: self.fields.links.clone(),
            attachments: Vec::new(),
            has_start: self.stats.has_start,
            first_event_time: self.stats.first_event_time,
            first_received_at: self.stats.first_received_at,
            last_heartbeat_received_at: self.stats.last_heartbeat_received_at,
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use uuid::Uuid;

    use super::*;
    use crate::ids::{EventId, RequestId, WorkspaceId};
    use crate::run::event::{EventKind, EventSource, RunEvent};

    fn run_with(fields: RunFields) -> MergedRun {
        let identity = RunIdentity {
            workspace_id: WorkspaceId::from_uuid(Uuid::from_u128(1)),
            project_id: ProjectId::from_uuid(Uuid::from_u128(2)),
            trace_id: TraceId::from_uuid(Uuid::from_u128(3)),
            run_id: RunId::from_uuid(Uuid::from_u128(4)),
            start_time: Timestamp::from_micros(1_793_123_064_000_000),
        };
        let event = RunEvent {
            identity,
            event_id: EventId::from_uuid(Uuid::from_u128(5)),
            seq: 1,
            kind: EventKind::End,
            event_time: Timestamp::from_micros(1_793_123_065_000_000),
            received_at: Timestamp::from_micros(1_793_123_065_000_000),
            source: EventSource::Otlp,
            request_id: RequestId::from_uuid(Uuid::from_u128(6)),
            fields,
        };
        MergedRun::merge(&[event]).remove(0)
    }

    #[test]
    fn summaries_carry_previews_and_serialize_like_the_api() {
        let long_inputs = format!("{{\"q\":\"{}\"}}", "ü".repeat(3_000));
        let run = run_with(RunFields {
            name: Some("llm call".to_owned()),
            run_type: Some(RunType::new("llm")),
            parent_run_id: Some(RunId::from_uuid(Uuid::from_u128(3))),
            end_time: Some(Timestamp::from_micros(1_793_123_065_500_000)),
            inputs: Some(Payload::inline(long_inputs.clone())),
            tokens: TokenUsage {
                total_tokens: Some(7),
                ..TokenUsage::default()
            },
            ..RunFields::default()
        });
        let summary = run.summary();
        assert!(!summary.is_root);
        assert_eq!(
            summary.inputs_preview.as_ref().unwrap().chars().count(),
            2_048
        );
        assert!(long_inputs.starts_with(summary.inputs_preview.as_deref().unwrap()));
        assert_eq!(summary.latency_ms, Some(1_500.0));
        assert!(summary.tags.is_empty());

        let value = serde_json::to_value(&summary).unwrap();
        assert_eq!(value["id"], json!("00000000-0000-0000-0000-000000000004"));
        assert_eq!(value["status"], json!("success"));
        assert_eq!(value["total_tokens"], json!(7));
        assert_eq!(value["prompt_tokens"], json!(null));
        assert_eq!(value["start_time"], json!("2026-10-27T17:44:24.000000Z"));
        assert!(value.get("feedback_stats").is_none());
        let back: RunSummary = serde_json::from_value(value).unwrap();
        assert_eq!(back, summary);
    }

    #[test]
    fn details_carry_full_payloads() {
        let run = run_with(RunFields {
            outputs: Some(Payload::inline(r#"{"a":1}"#)),
            attributes: Some(r#"{"span":{}}"#.to_owned()),
            ..RunFields::default()
        });
        let detail = run.detail();
        assert_eq!(detail.outputs.unwrap().text, r#"{"a":1}"#);
        assert_eq!(
            detail.summary.outputs_preview.as_deref(),
            Some(r#"{"a":1}"#)
        );
        assert_eq!(detail.attributes.as_deref(), Some(r#"{"span":{}}"#));
        assert!(!detail.has_start);
        assert!(detail.attachments.is_empty());
    }
}
