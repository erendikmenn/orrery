//! The LangSmith run operation as it arrives on the wire
//! (`docs/contracts/langsmith-compat.md` section 4.2).
//!
//! An operation is a JSON object. `null` means "not provided" for every
//! field, unknown fields are ignored, and a field of the wrong JSON type
//! makes the whole operation invalid ([`OpError`], which names the field
//! but never repeats its value). Timestamps are accepted as ISO 8601
//! strings or as epoch milliseconds (the JS SDK sends `end_time` as a
//! number).

use std::fmt;

use orrery_core::ids::{ExampleId, ProjectId, RunId, TraceId};
use orrery_core::time::Timestamp;
use serde_json::{Map, Value};
use uuid::Uuid;

/// The longest project name an operation may name. Longer names are
/// refused: they cannot be indexed and no SDK produces them.
pub const MAX_PROJECT_NAME_BYTES: usize = 1_024;

/// A create (`post`) or an update (`patch`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OpKind {
    /// `POST /runs`, a `post` of a batch, a `post.{id}` part.
    Post,
    /// `PATCH /runs/{id}`, a `patch` of a batch, a `patch.{id}` part.
    Patch,
}

impl OpKind {
    /// The wire name (`post` or `patch`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Post => "post",
            Self::Patch => "patch",
        }
    }
}

impl fmt::Display for OpKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A run operation with every field typed. `None` means "not provided".
#[derive(Clone, Debug, PartialEq)]
pub struct RunOp {
    /// Create or update.
    pub kind: OpKind,
    /// The run.
    pub id: RunId,
    /// The trace (the root run's id).
    pub trace_id: Option<TraceId>,
    /// `dotted_order` as sent (not yet validated).
    pub dotted_order: Option<String>,
    /// The parent run.
    pub parent_run_id: Option<RunId>,
    /// Display name.
    pub name: Option<String>,
    /// Run type.
    pub run_type: Option<String>,
    /// Start time.
    pub start_time: Option<Timestamp>,
    /// End time.
    pub end_time: Option<Timestamp>,
    /// The project by id (wins over `session_name`).
    pub session_id: Option<ProjectId>,
    /// The project by name (non-empty).
    pub session_name: Option<String>,
    /// The dataset example of an experiment run.
    pub reference_example_id: Option<ExampleId>,
    /// Tags.
    pub tags: Option<Vec<String>>,
    /// Inputs.
    pub inputs: Option<Map<String, Value>>,
    /// Outputs.
    pub outputs: Option<Map<String, Value>>,
    /// Error message or traceback.
    pub error: Option<String>,
    /// `extra` (`metadata`, `runtime`, `invocation_params`, ...).
    pub extra: Option<Map<String, Value>>,
    /// Events (`[{name, time, kwargs?}]`).
    pub events: Option<Vec<Value>>,
    /// The serialized runnable (llm and prompt runs).
    pub serialized: Option<Map<String, Value>>,
}

/// Why an operation is invalid: a field and what is wrong with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("`{field}` {problem}")]
pub struct OpError {
    /// The field.
    pub field: &'static str,
    /// What is wrong, without the value.
    pub problem: &'static str,
}

impl OpError {
    pub(crate) const fn new(field: &'static str, problem: &'static str) -> Self {
        Self { field, problem }
    }
}

/// Takes `field` out of `object`; `null` is absent.
fn take(object: &mut Map<String, Value>, field: &str) -> Option<Value> {
    object.remove(field).filter(|value| !value.is_null())
}

fn take_string(
    object: &mut Map<String, Value>,
    field: &'static str,
) -> Result<Option<String>, OpError> {
    match take(object, field) {
        None => Ok(None),
        Some(Value::String(text)) => Ok(Some(text)),
        Some(_) => Err(OpError::new(field, "must be a string")),
    }
}

fn take_uuid(
    object: &mut Map<String, Value>,
    field: &'static str,
) -> Result<Option<Uuid>, OpError> {
    match take(object, field) {
        None => Ok(None),
        Some(Value::String(text)) => Uuid::try_parse(text.trim())
            .map(Some)
            .map_err(|_| OpError::new(field, "must be a UUID")),
        Some(_) => Err(OpError::new(field, "must be a UUID string")),
    }
}

fn take_object(
    object: &mut Map<String, Value>,
    field: &'static str,
) -> Result<Option<Map<String, Value>>, OpError> {
    match take(object, field) {
        None => Ok(None),
        Some(Value::Object(map)) => Ok(Some(map)),
        Some(_) => Err(OpError::new(field, "must be an object")),
    }
}

fn take_array(
    object: &mut Map<String, Value>,
    field: &'static str,
) -> Result<Option<Vec<Value>>, OpError> {
    match take(object, field) {
        None => Ok(None),
        Some(Value::Array(items)) => Ok(Some(items)),
        Some(_) => Err(OpError::new(field, "must be an array")),
    }
}

fn take_strings(
    object: &mut Map<String, Value>,
    field: &'static str,
) -> Result<Option<Vec<String>>, OpError> {
    let Some(items) = take_array(object, field)? else {
        return Ok(None);
    };
    items
        .into_iter()
        .map(|item| match item {
            Value::String(text) => Ok(text),
            _ => Err(OpError::new(field, "must be an array of strings")),
        })
        .collect::<Result<Vec<_>, _>>()
        .map(Some)
}

fn take_time(
    object: &mut Map<String, Value>,
    field: &'static str,
) -> Result<Option<Timestamp>, OpError> {
    take(object, field)
        .map(|value| {
            timestamp(&value).ok_or(OpError::new(
                field,
                "must be an ISO 8601 timestamp or epoch milliseconds",
            ))
        })
        .transpose()
}

/// A timestamp from an ISO 8601 string or a number of epoch milliseconds,
/// if it is storable.
pub fn timestamp(value: &Value) -> Option<Timestamp> {
    let time = match value {
        Value::String(text) => Timestamp::parse(text).ok()?,
        Value::Number(number) => {
            if let Some(millis) = number.as_i64() {
                Timestamp::from_millis(millis)?
            } else {
                let millis = number.as_f64()?;
                let micros = (millis * 1_000.0).round();
                // Beyond ±2^62 the value is far outside the storable range.
                if !micros.is_finite() || micros.abs() > 4.0e18 {
                    return None;
                }
                #[allow(clippy::cast_possible_truncation)]
                Timestamp::from_micros(micros as i64)
            }
        }
        _ => return None,
    };
    time.is_storable().then_some(time)
}

impl RunOp {
    /// Decodes an operation of `kind` from `object`.
    ///
    /// `known_id` is the run id the transport names (the path of
    /// `PATCH /runs/{id}`, the name of a `post.{id}` part); with
    /// `id_wins`, it wins over a different body `id` (the PATCH path),
    /// otherwise a different body `id` is an error (a multipart part
    /// whose body names another run).
    pub fn decode(
        kind: OpKind,
        mut object: Map<String, Value>,
        known_id: Option<RunId>,
        id_wins: bool,
    ) -> Result<Self, OpError> {
        let body_id = take_uuid(&mut object, "id")?.map(RunId::from_uuid);
        let id = match (known_id, body_id) {
            (Some(known), Some(body)) if known != body && !id_wins => {
                return Err(OpError::new(
                    "id",
                    "does not match the run the request names",
                ));
            }
            (Some(known), _) => known,
            (None, Some(body)) => body,
            (None, None) => return Err(OpError::new("id", "is required")),
        };
        let session_name =
            take_string(&mut object, "session_name")?.filter(|name| !name.is_empty());
        if let Some(name) = &session_name {
            if name.len() > MAX_PROJECT_NAME_BYTES {
                return Err(OpError::new("session_name", "is longer than 1024 bytes"));
            }
            if name.contains('\0') {
                return Err(OpError::new("session_name", "contains a NUL character"));
            }
        }
        Ok(Self {
            kind,
            id,
            trace_id: take_uuid(&mut object, "trace_id")?.map(TraceId::from_uuid),
            dotted_order: take_string(&mut object, "dotted_order")?,
            parent_run_id: take_uuid(&mut object, "parent_run_id")?.map(RunId::from_uuid),
            name: take_string(&mut object, "name")?,
            run_type: take_string(&mut object, "run_type")?,
            start_time: take_time(&mut object, "start_time")?,
            end_time: take_time(&mut object, "end_time")?,
            session_id: take_uuid(&mut object, "session_id")?.map(ProjectId::from_uuid),
            session_name,
            reference_example_id: take_uuid(&mut object, "reference_example_id")?
                .map(ExampleId::from_uuid),
            tags: take_strings(&mut object, "tags")?,
            inputs: take_object(&mut object, "inputs")?,
            outputs: take_object(&mut object, "outputs")?,
            error: take_string(&mut object, "error")?,
            extra: take_object(&mut object, "extra")?,
            events: take_array(&mut object, "events")?,
            serialized: take_object(&mut object, "serialized")?,
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn object(value: Value) -> Map<String, Value> {
        match value {
            Value::Object(map) => map,
            _ => panic!("a test object"),
        }
    }

    const RUN: &str = "01a17e76-9c64-738e-9cc4-e33934b7a2de";

    #[test]
    fn decodes_every_field_the_sdks_send() {
        let op = RunOp::decode(
            OpKind::Post,
            object(json!({
                "id": RUN,
                "trace_id": RUN,
                "dotted_order": "20261027T174424932410Z01a17e76-9c64-738e-9cc4-e33934b7a2de",
                "parent_run_id": null,
                "name": "chain",
                "run_type": "chain",
                "start_time": "2026-10-27T17:44:24.932410+00:00",
                "end_time": 1_793_123_065_000_i64,
                "session_name": "proj",
                "session_id": null,
                "inputs": {"q": 1},
                "outputs": {},
                "extra": {"metadata": {"a": 1}},
                "events": [{"name": "start", "time": "2026-10-27T17:44:24Z"}],
                "tags": ["x", "y"],
                "child_runs": [],
                "unknown_future_field": {"x": 1},
            })),
            None,
            false,
        )
        .unwrap();
        assert_eq!(op.id.to_string(), RUN);
        assert_eq!(op.trace_id.unwrap().to_string(), RUN);
        assert_eq!(op.parent_run_id, None);
        assert_eq!(op.name.as_deref(), Some("chain"));
        assert_eq!(
            op.start_time.unwrap().to_string(),
            "2026-10-27T17:44:24.932410Z"
        );
        assert_eq!(
            op.end_time.unwrap().to_string(),
            "2026-10-27T17:44:25.000000Z"
        );
        assert_eq!(op.session_name.as_deref(), Some("proj"));
        assert_eq!(op.session_id, None);
        assert_eq!(op.tags.unwrap(), ["x", "y"]);
        assert_eq!(op.inputs.unwrap()["q"], 1);
        assert!(op.outputs.unwrap().is_empty());
        assert_eq!(op.events.unwrap().len(), 1);
        assert_eq!(op.serialized, None);
    }

    #[test]
    fn null_is_not_provided() {
        let op = RunOp::decode(
            OpKind::Patch,
            object(
                json!({"id": RUN, "name": null, "tags": null, "outputs": null, "session_name": ""}),
            ),
            None,
            false,
        )
        .unwrap();
        assert_eq!(
            (op.name, op.tags, op.outputs, op.session_name),
            (None, None, None, None)
        );
    }

    #[test]
    fn wrong_types_name_the_field_without_the_value() {
        let cases = [
            (json!({"id": RUN, "name": 5}), "name"),
            (json!({"id": RUN, "tags": ["a", 1]}), "tags"),
            (json!({"id": RUN, "inputs": "secret text"}), "inputs"),
            (json!({"id": RUN, "events": {}}), "events"),
            (json!({"id": RUN, "start_time": "yesterday"}), "start_time"),
            (json!({"id": RUN, "start_time": true}), "start_time"),
            (json!({"id": RUN, "end_time": 1e300}), "end_time"),
            (json!({"id": "not-a-uuid"}), "id"),
            (json!({"id": RUN, "trace_id": 7}), "trace_id"),
            (
                json!({"id": RUN, "session_name": "a\u{0}b"}),
                "session_name",
            ),
            (
                json!({"id": RUN, "session_name": "x".repeat(1_025)}),
                "session_name",
            ),
            (json!({}), "id"),
        ];
        for (body, field) in cases {
            let err = RunOp::decode(OpKind::Post, object(body), None, false).unwrap_err();
            assert_eq!(err.field, field);
            assert!(!err.to_string().contains("secret"));
        }
    }

    #[test]
    fn the_transport_id_is_checked_or_wins() {
        let other = RunId::new_v7();
        let body = || object(json!({"id": RUN}));
        assert!(RunOp::decode(OpKind::Post, body(), Some(other), false).is_err());
        let op = RunOp::decode(OpKind::Patch, body(), Some(other), true).unwrap();
        assert_eq!(op.id, other);
        let op = RunOp::decode(OpKind::Patch, object(json!({})), Some(other), true).unwrap();
        assert_eq!(op.id, other);
    }

    #[test]
    fn timestamps_accept_strings_and_epoch_milliseconds() {
        let expected = Timestamp::parse("2026-10-27T17:44:24.932Z").unwrap();
        assert_eq!(timestamp(&json!(1_793_123_064_932_i64)), Some(expected));
        assert_eq!(timestamp(&json!(1_793_123_064_932.0)), Some(expected));
        assert_eq!(
            timestamp(&json!(1_793_123_064_932.5)),
            Some(expected.saturating_add_micros(500))
        );
        assert_eq!(
            timestamp(&json!("2026-10-27T17:44:24.932Z")),
            Some(expected)
        );
        assert_eq!(timestamp(&json!(i64::MAX)), None);
        assert_eq!(timestamp(&json!(-1e18)), None);
        assert_eq!(timestamp(&json!("3000-01-01T00:00:00Z")), None);
        assert_eq!(timestamp(&json!([])), None);
    }

    #[test]
    fn kinds_name_themselves_as_on_the_wire() {
        assert_eq!(OpKind::Post.as_str(), "post");
        assert_eq!(OpKind::Patch.as_str(), "patch");
        assert_eq!(format!("{} {}", OpKind::Post, OpKind::Patch), "post patch");
    }

    #[test]
    fn a_project_name_may_fill_its_limit_exactly() {
        let named = |len: usize| {
            RunOp::decode(
                OpKind::Post,
                object(json!({"id": RUN, "session_name": "p".repeat(len)})),
                None,
                false,
            )
        };
        assert_eq!(
            named(MAX_PROJECT_NAME_BYTES).unwrap().session_name,
            Some("p".repeat(1_024))
        );
        assert_eq!(
            named(MAX_PROJECT_NAME_BYTES + 1).unwrap_err().field,
            "session_name"
        );
    }
}
