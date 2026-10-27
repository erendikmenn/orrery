//! Threads (`docs/contracts/data-model.md` section 7).
//!
//! A thread is the set of root runs of one project that share a
//! `thread_id`. The id is derived per event from well-known metadata keys
//! and OpenTelemetry attributes; it is a string (numbers in decimal).
//!
//! The metadata key `session_id` is unrelated to the LangSmith operation
//! field `session_id`, which names the project.

use serde_json::Value;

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
    fn values_must_be_short_strings_or_numbers() {
        assert_eq!(thread_id_from_value(&json!(true)), None);
        assert_eq!(thread_id_from_value(&json!(null)), None);
        assert_eq!(thread_id_from_value(&json!(-3)), Some("-3".to_owned()));
        assert_eq!(thread_id_from_value(&json!("x".repeat(1_025))), None);
        assert!(thread_id_from_value(&json!("x".repeat(1_024))).is_some());
    }
}
