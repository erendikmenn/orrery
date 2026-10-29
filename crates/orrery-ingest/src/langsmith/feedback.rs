//! LangSmith feedback objects (`docs/contracts/langsmith-compat.md`
//! section 6): the `feedback.{id}` parts of `/runs/multipart`, and the body
//! of `POST /feedback`.
//!
//! The evaluator run that produced a score is
//! `feedback_source.metadata.__run.run_id`; `run_id` defaults to
//! `trace_id`; the `error` flag and `extra.error` both mark an evaluator
//! error. Client timestamps (`created_at`, `modified_at`) and retention
//! hints are ignored: orrery keeps its own times.

use orrery_core::feedback::{FeedbackSourceType, NewFeedback, Score};
use orrery_core::ids::{FeedbackId, ProjectId, RunId, TraceId};
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::langsmith::op::{OpError, timestamp};

fn take(object: &mut Map<String, Value>, field: &str) -> Option<Value> {
    object.remove(field).filter(|value| !value.is_null())
}

fn uuid(value: Option<Value>, field: &'static str) -> Result<Option<Uuid>, OpError> {
    match value {
        None => Ok(None),
        Some(Value::String(text)) => Uuid::try_parse(text.trim())
            .map(Some)
            .map_err(|_| OpError::new(field, "must be a UUID")),
        Some(_) => Err(OpError::new(field, "must be a UUID string")),
    }
}

fn string(value: Option<Value>, field: &'static str) -> Result<Option<String>, OpError> {
    match value {
        None => Ok(None),
        Some(Value::String(text)) => Ok(Some(text)),
        Some(_) => Err(OpError::new(field, "must be a string")),
    }
}

/// Both installed SDK spellings, with conflicts rejected canonically.
fn config_alias(object: &mut Map<String, Value>) -> Result<Option<Value>, OpError> {
    let snake = take(object, "feedback_config");
    let camel = take(object, "feedbackConfig");
    if let (Some(snake), Some(camel)) = (&snake, &camel) {
        let parse = |value| {
            orrery_core::feedback_config::FeedbackConfig::from_json(value)
                .map_err(|_| OpError::new("feedback_config", "must be a valid feedback config"))
        };
        if parse(snake)? != parse(camel)? {
            return Err(OpError::new(
                "feedback_config",
                "aliases must describe the same config",
            ));
        }
    }
    Ok(snake.or(camel))
}

/// Decodes a feedback object. `known_id` is the id the transport names
/// (the part name); a different body `id` is an error.
pub fn decode_feedback(
    mut object: Map<String, Value>,
    known_id: Option<FeedbackId>,
) -> Result<NewFeedback, OpError> {
    let body_id = uuid(take(&mut object, "id"), "id")?.map(FeedbackId::from_uuid);
    let id = match (known_id, body_id) {
        (Some(known), Some(body)) if known != body => {
            return Err(OpError::new("id", "does not match the part name"));
        }
        (Some(id), _) | (None, Some(id)) => id,
        (None, None) => return Err(OpError::new("id", "is required")),
    };
    let key = string(take(&mut object, "key"), "key")?.ok_or(OpError::new("key", "is required"))?;
    let mut entry = NewFeedback::new(id, key);

    let trace_id = uuid(take(&mut object, "trace_id"), "trace_id")?.map(TraceId::from_uuid);
    entry.trace_id = trace_id;
    entry.run_id = uuid(take(&mut object, "run_id"), "run_id")?
        .map(RunId::from_uuid)
        .or_else(|| trace_id.map(|trace| RunId::from_uuid(trace.as_uuid())));
    entry.project_id =
        uuid(take(&mut object, "session_id"), "session_id")?.map(ProjectId::from_uuid);
    entry.run_start_time = take(&mut object, "start_time")
        .map(|value| timestamp(&value).ok_or(OpError::new("start_time", "must be a timestamp")))
        .transpose()?;
    entry.score = take(&mut object, "score")
        .map(|value| {
            serde_json::from_value::<Score>(value)
                .map_err(|_| OpError::new("score", "must be a boolean or a finite number"))
        })
        .transpose()?;
    entry.value = take(&mut object, "value");
    entry.comment = string(take(&mut object, "comment"), "comment")?;
    entry.correction = take(&mut object, "correction");
    entry.feedback_config = config_alias(&mut object)?;
    entry.comparative_experiment_id = uuid(
        take(&mut object, "comparative_experiment_id"),
        "comparative_experiment_id",
    )?;
    entry.feedback_group_id = uuid(take(&mut object, "feedback_group_id"), "feedback_group_id")?;

    let extra = take(&mut object, "extra");
    let extra_error = extra
        .as_ref()
        .and_then(|e| e.get("error"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let error_flag = match take(&mut object, "error") {
        None => false,
        Some(Value::Bool(flag)) => flag,
        Some(_) => return Err(OpError::new("error", "must be a boolean")),
    };
    entry.is_error = error_flag || extra_error;
    entry.extra = extra;

    match take(&mut object, "feedback_source") {
        None => {}
        Some(Value::Object(mut source)) => {
            entry.source_type = match string(take(&mut source, "type"), "feedback_source.type")? {
                Some(name) => name.parse().unwrap_or(FeedbackSourceType::Api),
                None => FeedbackSourceType::Api,
            };
            entry.source_user_id = string(take(&mut source, "user_id"), "feedback_source.user_id")?;
            entry.source_user_name =
                string(take(&mut source, "user_name"), "feedback_source.user_name")?;
            let metadata = take(&mut source, "metadata");
            entry.source_run_id = metadata
                .as_ref()
                .and_then(|m| m.get("__run"))
                .and_then(|run| run.get("run_id"))
                .and_then(Value::as_str)
                .and_then(|text| Uuid::try_parse(text).ok())
                .map(RunId::from_uuid);
            entry.source_metadata = metadata;
        }
        Some(_) => return Err(OpError::new("feedback_source", "must be an object")),
    }
    entry.validate().map_err(|err| {
        if err.field == "key" {
            OpError::new("key", "must be 1 to 256 bytes")
        } else {
            OpError::new("run_id", "is required, or trace_id or session_id")
        }
    })?;
    Ok(entry)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn object(value: Value) -> Map<String, Value> {
        let Value::Object(map) = value else {
            panic!("a test object")
        };
        map
    }

    #[test]
    fn decodes_evaluator_feedback() {
        let id = FeedbackId::new_v7();
        let trace = TraceId::new_v7();
        let evaluator = RunId::new_v7();
        let entry = decode_feedback(
            object(json!({
                "id": id.to_string(),
                "trace_id": trace.to_string(),
                "session_id": ProjectId::new_v7().to_string(),
                "start_time": "2026-10-27T17:44:24Z",
                "key": "correctness",
                "score": 0.75,
                "value": {"label": "ok"},
                "comment": "fine",
                "feedback_source": {
                    "type": "model",
                    "metadata": {"__run": {"run_id": evaluator.to_string()}},
                },
                "extra": {"error": true},
                "extend_trace_retention": true,
                "created_at": "2026-10-27T17:44:24Z",
            })),
            Some(id),
        )
        .unwrap();
        assert_eq!(entry.id, id);
        assert_eq!(entry.run_id, Some(RunId::from_uuid(trace.as_uuid())));
        assert_eq!(entry.score, Some(Score::Number(0.75)));
        assert_eq!(entry.source_type, FeedbackSourceType::Model);
        assert_eq!(entry.source_run_id, Some(evaluator));
        assert!(entry.is_error);
        assert_eq!(entry.comment.as_deref(), Some("fine"));
    }

    #[test]
    fn feedback_config_aliases_must_agree() {
        let run = RunId::new_v7();
        let id = FeedbackId::new_v7();
        let config = json!({"type":"continuous","min":0,"max":1});
        for spelling in ["feedbackConfig", "feedback_config"] {
            let entry = decode_feedback(
                object(json!({"id":id,"run_id":run,"key":"q",spelling:config})),
                None,
            )
            .unwrap();
            assert_eq!(entry.feedback_config, Some(config.clone()));
        }
        let entry = decode_feedback(object(json!({"id":id,"run_id":run,"key":"q","feedbackConfig":config,"feedback_config":config})),None).unwrap();
        assert_eq!(entry.feedback_config, Some(config.clone()));
        let error = decode_feedback(object(json!({"id":id,"run_id":run,"key":"q","feedbackConfig":config,"feedback_config":{"type":"freeform"}})),None).unwrap_err();
        assert_eq!(error.field, "feedback_config");
    }

    #[test]
    fn invalid_feedback_names_the_field() {
        let id = FeedbackId::new_v7();
        let cases = [
            (json!({"key": "k"}), "run_id"),
            (
                json!({"key": "", "run_id": RunId::new_v7().to_string()}),
                "key",
            ),
            (
                json!({"key": "k", "run_id": RunId::new_v7().to_string(), "score": "high"}),
                "score",
            ),
            (json!({"run_id": RunId::new_v7().to_string()}), "key"),
            (
                json!({"key": 1, "run_id": RunId::new_v7().to_string()}),
                "key",
            ),
            (json!({"key": "k", "run_id": 5}), "run_id"),
            (
                json!({"key": "k", "run_id": RunId::new_v7().to_string(), "id": FeedbackId::new_v7().to_string()}),
                "id",
            ),
        ];
        for (body, field) in cases {
            assert_eq!(
                decode_feedback(object(body), Some(id)).unwrap_err().field,
                field
            );
        }
        // Booleans are scores too; project feedback needs no run.
        let entry = decode_feedback(
            object(
                json!({"key": "k", "score": true, "session_id": ProjectId::new_v7().to_string()}),
            ),
            Some(id),
        )
        .unwrap();
        assert_eq!(entry.score, Some(Score::Bool(true)));
        assert_eq!(entry.run_id, None);
    }
}
