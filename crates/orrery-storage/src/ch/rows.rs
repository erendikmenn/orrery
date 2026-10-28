//! `RowBinary` rows of the ClickHouse tables written by the writer.
//!
//! Field names are the column names; types follow the migrations: UUIDs
//! through `clickhouse::serde::uuid`, `DateTime64(6)` as microseconds
//! (`i64`), `Decimal(18, 9)` as nano-dollars (`i64`), `Enum8` as `i8`.
//! Event rows borrow from the event, so large payloads are not copied.

use std::collections::BTreeMap;

use orrery_core::feedback::{Feedback, FeedbackSourceType, FeedbackTarget, Score};
use orrery_core::ids::{FeedbackId, ProjectId, RunId, TraceId, WorkspaceId};
use orrery_core::run::{Payload, RunAttachment, RunEvent, RunType};
use orrery_core::time::Timestamp;
use orrery_core::usage::Usd;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::StorageError;

static NO_METADATA: BTreeMap<String, String> = BTreeMap::new();

/// One `run_events` row, borrowing from a [`RunEvent`].
#[derive(clickhouse::Row, Serialize)]
pub(crate) struct EventRow<'a> {
    #[serde(with = "clickhouse::serde::uuid")]
    workspace_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    project_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    trace_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    run_id: Uuid,
    start_time: i64,
    #[serde(with = "clickhouse::serde::uuid")]
    event_id: Uuid,
    seq: u64,
    kind: i8,
    event_time: i64,
    received_at: i64,
    source: i8,
    #[serde(with = "clickhouse::serde::uuid")]
    request_id: Uuid,
    name: Option<&'a str>,
    run_type: Option<&'a str>,
    #[serde(with = "clickhouse::serde::uuid::option")]
    parent_run_id: Option<Uuid>,
    dotted_order: Option<&'a str>,
    end_time: Option<i64>,
    first_token_time: Option<i64>,
    #[serde(with = "clickhouse::serde::uuid::option")]
    reference_example_id: Option<Uuid>,
    thread_id: Option<&'a str>,
    model: Option<&'a str>,
    provider: Option<&'a str>,
    tags: &'a [String],
    tags_set: u8,
    metadata: &'a BTreeMap<String, String>,
    metadata_set: u8,
    inputs: Option<&'a str>,
    inputs_ref: Option<String>,
    outputs: Option<&'a str>,
    outputs_ref: Option<String>,
    error: Option<&'a str>,
    error_ref: Option<String>,
    events: Option<&'a str>,
    events_ref: Option<String>,
    extra: Option<&'a str>,
    extra_ref: Option<String>,
    serialized: Option<&'a str>,
    serialized_ref: Option<String>,
    prompt_tokens: Option<u64>,
    completion_tokens: Option<u64>,
    total_tokens: Option<u64>,
    prompt_cost: Option<i64>,
    completion_cost: Option<i64>,
    total_cost: Option<i64>,
    usage_details: Option<&'a str>,
    attributes: Option<&'a str>,
    links: Option<&'a str>,
}

fn payload_text(payload: Option<&Payload>) -> Option<&str> {
    payload.map(|p| p.text.as_str())
}

fn payload_ref(payload: Option<&Payload>) -> Option<String> {
    payload
        .and_then(|p| p.pointer.as_ref())
        .map(ToString::to_string)
}

fn cost(usd: Option<Usd>) -> Option<i64> {
    usd.map(Usd::as_nanos)
}

impl<'a> From<&'a RunEvent> for EventRow<'a> {
    fn from(event: &'a RunEvent) -> Self {
        let id = &event.identity;
        let f = &event.fields;
        Self {
            workspace_id: id.workspace_id.as_uuid(),
            project_id: id.project_id.as_uuid(),
            trace_id: id.trace_id.as_uuid(),
            run_id: id.run_id.as_uuid(),
            start_time: id.start_time.as_micros(),
            event_id: event.event_id.as_uuid(),
            seq: event.seq,
            kind: event.kind.phase().cast_signed(),
            event_time: event.event_time.as_micros(),
            received_at: event.received_at.as_micros(),
            source: event.source.code().cast_signed(),
            request_id: event.request_id.as_uuid(),
            name: f.name.as_deref(),
            run_type: f.run_type.as_ref().map(RunType::as_str),
            parent_run_id: f.parent_run_id.map(|r| r.as_uuid()),
            dotted_order: f.dotted_order.as_deref(),
            end_time: f.end_time.map(Timestamp::as_micros),
            first_token_time: f.first_token_time.map(Timestamp::as_micros),
            reference_example_id: f.reference_example_id.map(|e| e.as_uuid()),
            thread_id: f.thread_id.as_deref(),
            model: f.model.as_deref(),
            provider: f.provider.as_deref(),
            tags: f.tags.as_deref().unwrap_or_default(),
            tags_set: u8::from(f.tags.is_some()),
            metadata: f.metadata.as_ref().unwrap_or(&NO_METADATA),
            metadata_set: u8::from(f.metadata.is_some()),
            inputs: payload_text(f.inputs.as_ref()),
            inputs_ref: payload_ref(f.inputs.as_ref()),
            outputs: payload_text(f.outputs.as_ref()),
            outputs_ref: payload_ref(f.outputs.as_ref()),
            error: payload_text(f.error.as_ref()),
            error_ref: payload_ref(f.error.as_ref()),
            events: payload_text(f.events.as_ref()),
            events_ref: payload_ref(f.events.as_ref()),
            extra: payload_text(f.extra.as_ref()),
            extra_ref: payload_ref(f.extra.as_ref()),
            serialized: payload_text(f.serialized.as_ref()),
            serialized_ref: payload_ref(f.serialized.as_ref()),
            prompt_tokens: f.tokens.prompt_tokens,
            completion_tokens: f.tokens.completion_tokens,
            total_tokens: f.tokens.total_tokens,
            prompt_cost: cost(f.cost.prompt_cost),
            completion_cost: cost(f.cost.completion_cost),
            total_cost: cost(f.cost.total_cost),
            usage_details: f.usage_details.as_deref(),
            attributes: f.attributes.as_deref(),
            links: f.links.as_deref(),
        }
    }
}

/// `FixedString(64)` written as 64 raw bytes (a serde tuple).
mod fixed64 {
    use serde::Serializer;
    use serde::ser::SerializeTuple as _;

    pub(crate) fn serialize<S: Serializer>(text: &str, serializer: S) -> Result<S::Ok, S::Error> {
        let bytes = text.as_bytes();
        let mut tuple = serializer.serialize_tuple(64)?;
        for index in 0..64 {
            tuple.serialize_element(&bytes.get(index).copied().unwrap_or(0))?;
        }
        tuple.end()
    }
}

/// One `run_attachments` row.
#[derive(clickhouse::Row, Serialize)]
pub(crate) struct AttachmentRow<'a> {
    #[serde(with = "clickhouse::serde::uuid")]
    workspace_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    project_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    trace_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    run_id: Uuid,
    start_time: i64,
    name: &'a str,
    content_type: &'a str,
    size_bytes: u64,
    #[serde(serialize_with = "fixed64::serialize")]
    blake3: &'a str,
    blob_key: &'a str,
    seq: u64,
    received_at: i64,
}

impl<'a> From<&'a RunAttachment> for AttachmentRow<'a> {
    fn from(row: &'a RunAttachment) -> Self {
        let id = &row.identity;
        Self {
            workspace_id: id.workspace_id.as_uuid(),
            project_id: id.project_id.as_uuid(),
            trace_id: id.trace_id.as_uuid(),
            run_id: id.run_id.as_uuid(),
            start_time: id.start_time.as_micros(),
            name: &row.attachment.name,
            content_type: &row.attachment.content_type,
            size_bytes: row.attachment.size_bytes,
            blake3: &row.attachment.blake3,
            blob_key: &row.attachment.blob_key,
            seq: row.seq,
            received_at: row.received_at.as_micros(),
        }
    }
}

/// One `feedback_v2` row (written and read). The project and start time
/// it is filed under are the nil UUID and the Unix epoch when not known.
#[derive(Clone, Debug, PartialEq, clickhouse::Row, Serialize, Deserialize)]
pub(crate) struct FeedbackRow {
    #[serde(with = "clickhouse::serde::uuid")]
    pub workspace_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    pub project_id: Uuid,
    pub run_start_time: i64,
    #[serde(with = "clickhouse::serde::uuid")]
    pub run_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    pub id: Uuid,
    pub target: i8,
    #[serde(with = "clickhouse::serde::uuid::option")]
    pub trace_id: Option<Uuid>,
    pub thread_id: Option<String>,
    pub key: String,
    pub score: Option<f64>,
    pub score_is_bool: u8,
    pub value: Option<String>,
    pub comment: Option<String>,
    pub correction: Option<String>,
    pub source_type: String,
    pub source_user_id: Option<String>,
    pub source_user_name: Option<String>,
    pub source_metadata: Option<String>,
    #[serde(with = "clickhouse::serde::uuid::option")]
    pub source_run_id: Option<Uuid>,
    #[serde(with = "clickhouse::serde::uuid::option")]
    pub comparative_experiment_id: Option<Uuid>,
    #[serde(with = "clickhouse::serde::uuid::option")]
    pub feedback_group_id: Option<Uuid>,
    pub feedback_config: Option<String>,
    pub extra: Option<String>,
    pub is_error: u8,
    pub created_at: i64,
    pub modified_at: i64,
    pub version: u64,
    pub is_deleted: u8,
}

fn json_text(value: Option<&serde_json::Value>) -> Option<String> {
    value.map(serde_json::Value::to_string)
}

/// A stored JSON text, parsed at any nesting a write accepts
/// ([`orrery_core::json::MAX_DEPTH`], not `serde_json`'s 128).
fn parse_json(text: Option<&str>, column: &str) -> Result<Option<serde_json::Value>, StorageError> {
    text.map(|t| {
        orrery_core::json::parse(t)
            .map_err(|_| StorageError::Corrupt(format!("feedback.{column} is not JSON")))
    })
    .transpose()
}

impl FeedbackRow {
    /// The row storing `feedback` in `workspace`.
    pub(crate) fn new(workspace: WorkspaceId, feedback: &Feedback, is_deleted: bool) -> Self {
        Self {
            workspace_id: workspace.as_uuid(),
            project_id: feedback.project_id.map_or(Uuid::nil(), |p| p.as_uuid()),
            run_start_time: feedback.run_start_time.map_or(0, Timestamp::as_micros),
            run_id: feedback.run_id.map_or(Uuid::nil(), |run| run.as_uuid()),
            id: feedback.id.as_uuid(),
            target: feedback.target.code().cast_signed(),
            trace_id: feedback.trace_id.map(|t| t.as_uuid()),
            thread_id: feedback.thread_id.clone(),
            key: feedback.key.clone(),
            score: feedback.score.map(Score::as_f64),
            score_is_bool: u8::from(feedback.score.is_some_and(Score::is_bool)),
            value: json_text(feedback.value.as_ref()),
            comment: feedback.comment.clone(),
            correction: json_text(feedback.correction.as_ref()),
            source_type: feedback.source_type.as_str().to_owned(),
            source_user_id: feedback.source_user_id.clone(),
            source_user_name: feedback.source_user_name.clone(),
            source_metadata: json_text(feedback.source_metadata.as_ref()),
            source_run_id: feedback.source_run_id.map(|r| r.as_uuid()),
            comparative_experiment_id: feedback.comparative_experiment_id,
            feedback_group_id: feedback.feedback_group_id,
            feedback_config: json_text(feedback.feedback_config.as_ref()),
            extra: json_text(feedback.extra.as_ref()),
            is_error: u8::from(feedback.is_error),
            created_at: feedback.created_at.as_micros(),
            modified_at: feedback.modified_at.as_micros(),
            version: feedback.version,
            is_deleted: u8::from(is_deleted),
        }
    }

    /// The feedback stored in this row.
    pub(crate) fn into_feedback(self) -> Result<Feedback, StorageError> {
        let target = u8::try_from(self.target)
            .ok()
            .and_then(FeedbackTarget::from_code)
            .ok_or_else(|| StorageError::Corrupt("feedback.target".to_owned()))?;
        let source_type: FeedbackSourceType = self
            .source_type
            .parse()
            .map_err(|_| StorageError::Corrupt("feedback.source_type".to_owned()))?;
        Ok(Feedback {
            id: FeedbackId::from_uuid(self.id),
            target,
            run_id: (!self.run_id.is_nil()).then(|| RunId::from_uuid(self.run_id)),
            trace_id: self.trace_id.map(TraceId::from_uuid),
            run_start_time: (self.run_start_time != 0)
                .then(|| Timestamp::from_micros(self.run_start_time)),
            project_id: (!self.project_id.is_nil()).then(|| ProjectId::from_uuid(self.project_id)),
            thread_id: self.thread_id,
            key: self.key,
            score: self
                .score
                .map(|score| Score::from_stored(score, self.score_is_bool == 1)),
            value: parse_json(self.value.as_deref(), "value")?,
            comment: self.comment,
            correction: parse_json(self.correction.as_deref(), "correction")?,
            source_type,
            source_user_id: self.source_user_id,
            source_user_name: self.source_user_name,
            source_metadata: parse_json(self.source_metadata.as_deref(), "source_metadata")?,
            source_run_id: self.source_run_id.map(RunId::from_uuid),
            comparative_experiment_id: self.comparative_experiment_id,
            feedback_group_id: self.feedback_group_id,
            feedback_config: parse_json(self.feedback_config.as_deref(), "feedback_config")?,
            extra: parse_json(self.extra.as_deref(), "extra")?,
            is_error: self.is_error == 1,
            created_at: Timestamp::from_micros(self.created_at),
            modified_at: Timestamp::from_micros(self.modified_at),
            version: self.version,
        })
    }

    /// Month partition of the row (`toYYYYMM(run_start_time)`).
    pub(crate) fn partition(&self) -> u32 {
        month_partition(Timestamp::from_micros(self.run_start_time))
    }
}

/// The `toYYYYMM` partition of a time.
pub(crate) fn month_partition(time: Timestamp) -> u32 {
    use chrono::Datelike as _;
    let date = time.to_datetime();
    let year = u32::try_from(date.year()).unwrap_or(0);
    year * 100 + date.month()
}

#[cfg(test)]
mod tests {
    use orrery_core::feedback::NewFeedback;
    use serde_json::json;

    use super::*;

    #[test]
    fn feedback_rows_store_every_field() {
        let mut new = NewFeedback::new(FeedbackId::from_uuid(Uuid::from_u128(1)), "quality");
        new.run_id = Some(RunId::from_uuid(Uuid::from_u128(2)));
        new.run_start_time = Some(Timestamp::from_micros(1_793_123_064_000_000));
        new.score = Some(Score::Bool(true));
        new.value = Some(json!({"label": "good"}));
        new.source_type = FeedbackSourceType::Model;
        new.is_error = true;
        let feedback = new
            .into_feedback(Timestamp::from_micros(1_793_123_064_000_000), 9)
            .unwrap();
        let workspace = WorkspaceId::from_uuid(Uuid::from_u128(3));
        let row = FeedbackRow::new(workspace, &feedback, false);
        assert_eq!(row.score, Some(1.0));
        assert_eq!(row.score_is_bool, 1);
        assert_eq!(row.value.as_deref(), Some(r#"{"label":"good"}"#));
        assert_eq!(row.partition(), 202_610);
        assert_eq!(row.run_id, Uuid::from_u128(2));
        assert_eq!(row.source_type, "model");
        assert_eq!(row.is_error, 1);
        assert_eq!(row.target, 1);
        assert_eq!(FeedbackRow::new(workspace, &feedback, true).is_deleted, 1);
        assert_eq!(row.into_feedback().unwrap(), feedback);

        // Feedback filed nowhere yet: the nil project, the epoch.
        let mut unfiled = feedback.clone();
        unfiled.run_start_time = None;
        unfiled.project_id = None;
        let unfiled_row = FeedbackRow::new(workspace, &unfiled, false);
        assert_eq!(
            (unfiled_row.project_id, unfiled_row.run_start_time),
            (Uuid::nil(), 0)
        );
        assert_eq!(unfiled_row.partition(), 197_001);
        assert_eq!(unfiled_row.into_feedback().unwrap(), unfiled);
        let mut filed = feedback.clone();
        filed.project_id = Some(ProjectId::from_uuid(Uuid::from_u128(4)));
        assert_eq!(
            FeedbackRow::new(workspace, &filed, false)
                .into_feedback()
                .unwrap(),
            filed
        );

        let mut project_level = FeedbackRow::new(workspace, &feedback, false);
        project_level.run_id = Uuid::nil();
        assert_eq!(project_level.clone().into_feedback().unwrap().run_id, None);
        project_level.target = 9;
        assert!(matches!(
            project_level.into_feedback(),
            Err(StorageError::Corrupt(_))
        ));
    }

    #[test]
    fn partitions_are_months() {
        assert_eq!(
            month_partition(Timestamp::parse("1999-12-31T23:59:59Z").unwrap()),
            199_912
        );
        assert_eq!(
            month_partition(Timestamp::parse("2026-01-01T00:00:00Z").unwrap()),
            202_601
        );
    }
}
