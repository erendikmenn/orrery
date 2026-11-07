//! Threads (`docs/contracts/data-model.md` section 7).
//!
//! A thread is the set of turns of one project that share a `thread_id`.
//! A turn is a root run, or the head of a rootless trace. The id is derived
//! per event from well-known metadata keys and OpenTelemetry attributes;
//! it is a string (numbers in decimal).
//!
//! The metadata key `session_id` is unrelated to the LangSmith operation
//! field `session_id`, which names the project.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::ValidationError;
use crate::feedback::FeedbackStats;
use crate::filter::validate_search;
use crate::ids::ProjectId;
use crate::page::{Page, default_page_size, validate_cursor, validate_limit};
use crate::query::TimeRange;
use crate::run::RunSummary;
use crate::time::Timestamp;
use crate::trace::TraceSummary;
use crate::usage::Usd;

/// The longest thread id kept; longer values are not thread ids.
pub const MAX_THREAD_ID_LEN: usize = 1_024;

/// The keys of LangSmith `extra.metadata` that name a thread, in order.
pub const LANGSMITH_THREAD_KEYS: [&str; 3] = ["thread_id", "session_id", "conversation_id"];

/// The OpenTelemetry attributes that name a thread, in order.
pub const OTEL_THREAD_ATTRIBUTES: [&str; 6] = [
    "session.id",
    "gen_ai.conversation.id",
    "langfuse.session.id",
    "langsmith.metadata.thread_id",
    "langsmith.metadata.session_id",
    "langsmith.metadata.conversation_id",
];

/// A thread id from a JSON value: a non-empty string as is, a number in
/// decimal; anything else (and over-long strings) is not a thread id.
pub fn thread_id_from_value(value: &Value) -> Option<String> {
    let id = match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        _ => return None,
    };
    (!id.is_empty() && id.len() <= MAX_THREAD_ID_LEN).then_some(id)
}

/// The thread id of a LangSmith run: the first of `extra.metadata`
/// `thread_id`, `session_id`, `conversation_id` that holds one.
pub fn thread_id_from_metadata(metadata: &serde_json::Map<String, Value>) -> Option<String> {
    LANGSMITH_THREAD_KEYS
        .iter()
        .find_map(|key| metadata.get(*key).and_then(thread_id_from_value))
}

/// The thread id of an OTLP span: the first of [`OTEL_THREAD_ATTRIBUTES`]
/// that holds one (`attribute(name)` returns the attribute's value as
/// JSON).
pub fn thread_id_from_otel<'a>(attribute: impl Fn(&str) -> Option<&'a Value>) -> Option<String> {
    OTEL_THREAD_ATTRIBUTES
        .iter()
        .find_map(|name| attribute(name).and_then(thread_id_from_value))
}

/// A threads query (`POST /api/v1/projects/{project_id}/threads/query`):
/// threads with a turn that started in the time range.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ThreadQuery {
    /// The range of turn start times.
    pub time_range: TimeRange,
    /// Full-text search over the turns' inputs, outputs and errors.
    #[serde(default)]
    pub search: Option<String>,
    /// The previous page's `next_cursor`.
    #[serde(default)]
    pub cursor: Option<String>,
    /// Page size.
    #[serde(default = "default_page_size")]
    pub limit: u32,
}

impl ThreadQuery {
    /// A query over `time_range` with defaults otherwise.
    pub fn new(time_range: TimeRange) -> Self {
        Self {
            time_range,
            search: None,
            cursor: None,
            limit: default_page_size(),
        }
    }

    /// Checks the query.
    pub fn validate(&self) -> Result<(), ValidationError> {
        self.time_range.validate()?;
        if let Some(search) = &self.search {
            validate_search("search", search)?;
        }
        validate_limit(self.limit)?;
        validate_cursor(self.cursor.as_deref())
    }
}

/// A page of a thread's turns (`GET /api/v1/projects/{project_id}/threads/{thread_id}`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ThreadTurnsQuery {
    /// The previous page's `next_cursor`.
    #[serde(default)]
    pub cursor: Option<String>,
    /// Page size.
    #[serde(default = "default_page_size")]
    pub limit: u32,
}

impl Default for ThreadTurnsQuery {
    fn default() -> Self {
        Self {
            cursor: None,
            limit: default_page_size(),
        }
    }
}

impl ThreadTurnsQuery {
    /// Checks the query.
    pub fn validate(&self) -> Result<(), ValidationError> {
        validate_limit(self.limit)?;
        validate_cursor(self.cursor.as_deref())
    }
}

/// The summary of one thread.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ThreadSummary {
    /// The thread id.
    pub thread_id: String,
    /// The project.
    pub project_id: ProjectId,
    /// Number of turns, rootless turns included.
    pub turn_count: u64,
    /// Turns that are the heads of rootless traces.
    #[serde(default)]
    pub rootless_turn_count: u64,
    /// Root turns with status `error`.
    pub error_count: u64,
    /// Rootless turns whose trace holds an error run.
    #[serde(default)]
    pub rootless_error_turn_count: u64,
    /// Start time of the first turn.
    pub first_start_time: Timestamp,
    /// Start time of the latest turn.
    pub last_start_time: Timestamp,
    /// Latest end time of a root turn.
    pub last_end_time: Option<Timestamp>,
    /// Tokens of the model runs in the thread's traces.
    pub total_tokens: Option<u64>,
    /// Cost of the model runs in the thread's traces.
    pub total_cost: Option<Usd>,
    /// Inputs preview of the first root turn.
    pub first_inputs_preview: Option<String>,
    /// Outputs preview of the latest root turn.
    pub last_outputs_preview: Option<String>,
    /// Feedback on the thread and on its turns, per key.
    #[serde(default)]
    pub feedback_stats: FeedbackStats,
}

/// A page of threads, most recently active first.
pub type ThreadPage = Page<ThreadSummary>;

/// One thread with a page of its turns in start order.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ThreadDetail {
    /// The summary over every turn.
    pub thread: ThreadSummary,
    /// The turns of the page in start order; a rootless turn is its head
    /// run, with `is_root` false.
    pub turns: Vec<RunSummary>,
    /// The trace of each rootless turn of the page.
    #[serde(default)]
    pub rootless_traces: Vec<TraceSummary>,
    /// The cursor of the next page of turns.
    pub next_cursor: Option<String>,
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use serde_json::json;

    use super::*;

    #[test]
    fn langsmith_keys_are_tried_in_order() {
        let metadata = json!({"conversation_id": "c", "session_id": "s"});
        assert_eq!(
            thread_id_from_metadata(metadata.as_object().unwrap()),
            Some("s".to_owned())
        );
        let metadata = json!({"thread_id": "", "session_id": 42, "conversation_id": "c"});
        assert_eq!(
            thread_id_from_metadata(metadata.as_object().unwrap()),
            Some("42".to_owned())
        );
        let metadata = json!({"thread_id": {"nested": 1}, "other": "x"});
        assert_eq!(thread_id_from_metadata(metadata.as_object().unwrap()), None);
    }

    #[test]
    fn otel_attributes_are_tried_in_order() {
        let attributes: HashMap<&str, Value> = HashMap::from([
            ("langsmith.metadata.thread_id", json!("ls")),
            ("gen_ai.conversation.id", json!("conv")),
        ]);
        assert_eq!(
            thread_id_from_otel(|name| attributes.get(name)),
            Some("conv".to_owned())
        );
        let attributes: HashMap<&str, Value> =
            HashMap::from([("langsmith.metadata.thread_id", json!(7.5))]);
        assert_eq!(
            thread_id_from_otel(|name| attributes.get(name)),
            Some("7.5".to_owned())
        );
        assert_eq!(thread_id_from_otel(|_| None), None);
    }

    #[test]
    fn thread_queries_are_validated() {
        let range = TimeRange {
            from: Timestamp::from_micros(0),
            to: Timestamp::from_micros(1),
        };
        let mut query = ThreadQuery::new(range);
        assert!(query.validate().is_ok());
        query.search = Some("...".to_owned());
        assert_eq!(query.validate().unwrap_err().field, "search");
        let parsed: ThreadQuery = serde_json::from_value(json!({
            "time_range": {"from": "2026-10-27T00:00:00Z", "to": "2026-10-28T00:00:00Z"}
        }))
        .unwrap();
        assert_eq!(parsed.limit, 50);
        assert!(ThreadTurnsQuery::default().validate().is_ok());
        let bad = ThreadTurnsQuery {
            limit: 0,
            ..ThreadTurnsQuery::default()
        };
        assert!(bad.validate().is_err());
    }

    #[test]
    fn values_must_be_short_strings_or_numbers() {
        assert_eq!(thread_id_from_value(&json!(true)), None);
        assert_eq!(thread_id_from_value(&json!(null)), None);
        assert_eq!(thread_id_from_value(&json!(-3)), Some("-3".to_owned()));
        assert_eq!(thread_id_from_value(&json!("x".repeat(1_025))), None);
        assert!(thread_id_from_value(&json!("x".repeat(1_024))).is_some());
    }
}
