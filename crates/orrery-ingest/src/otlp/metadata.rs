//! A span's metadata and tags (`docs/contracts/data-model.md` section
//! 4.1).
//!
//! Metadata is assembled from every source that has some, in the order of
//! [`METADATA_PREFIXES`] and [`METADATA_OBJECTS`]; for a key two sources
//! set, the earlier one wins. Langfuse encodes every metadata value as
//! JSON text (strings included), so its values are parsed; the other
//! sources' values are kept as sent. Tags come from the first source that
//! has them.

use serde_json::{Map, Value as Json};

use super::messages::parse_text;
use super::value::Attributes;

/// How a source's values are read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Values {
    /// As sent.
    Raw,
    /// JSON text parsed, other text kept as is (Langfuse).
    JsonText,
}

/// Metadata flattened into attributes under a prefix, in order.
const METADATA_PREFIXES: &[(&str, Values)] = &[
    ("langsmith.metadata.", Values::Raw),
    ("langfuse.observation.metadata.", Values::JsonText),
    ("langfuse.trace.metadata.", Values::JsonText),
    ("traceloop.association.properties.", Values::Raw),
    ("ai.telemetry.metadata.", Values::Raw),
];

/// Metadata sent as one JSON object (as text or as a key-value list), in
/// order; they rank after [`METADATA_PREFIXES`].
const METADATA_OBJECTS: &[&str] = &[
    // OpenInference.
    "metadata",
    // Older Langfuse SDKs.
    "langfuse.observation.metadata",
    "langfuse.trace.metadata",
];

/// The sources of tags, in order: an array of strings, or one string of
/// comma-separated tags (what the LangSmith exporter sends).
const TAG_ATTRIBUTES: &[&str] = &["langsmith.span.tags", "tag.tags", "langfuse.trace.tags"];

/// The span's assembled metadata.
pub fn metadata(attributes: &Attributes) -> Map<String, Json> {
    let mut metadata = Map::new();
    for (prefix, values) in METADATA_PREFIXES {
        if *prefix == "ai.telemetry.metadata." && !super::messages::ai_sdk_rules() {
            continue;
        }
        for (key, value) in attributes.with_prefix(prefix) {
            if metadata.contains_key(key) {
                continue;
            }
            let value = match (values, value) {
                (Values::JsonText, Json::String(text)) => parse_text(text),
                (_, value) => value.clone(),
            };
            metadata.insert(key.to_owned(), value);
        }
    }
    for name in METADATA_OBJECTS {
        let object = match attributes.get(name) {
            Some(Json::Object(object)) => object.clone(),
            Some(Json::String(text)) => match parse_text(text) {
                Json::Object(object) => object,
                _ => continue,
            },
            _ => continue,
        };
        for (key, value) in object {
            metadata.entry(key).or_insert(value);
        }
    }
    metadata
}

/// The span's tags, if a source has them.
pub fn tags(attributes: &Attributes) -> Option<Vec<String>> {
    TAG_ATTRIBUTES.iter().find_map(|name| {
        let tags: Vec<String> = match attributes.get(name)? {
            Json::Array(items) => items
                .iter()
                .filter_map(Json::as_str)
                .map(str::to_owned)
                .collect(),
            Json::String(text) => match parse_text(text) {
                Json::Array(items) => items
                    .iter()
                    .filter_map(Json::as_str)
                    .map(str::to_owned)
                    .collect(),
                _ => text
                    .split(',')
                    .map(str::trim)
                    .filter(|tag| !tag.is_empty())
                    .map(str::to_owned)
                    .collect(),
            },
            _ => return None,
        };
        Some(tags)
    })
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use serde_json::json;

    use super::*;
    use crate::otlp::proto::{AnyValue, ArrayValue, KeyValue, Value};

    fn string(key: &str, value: &str) -> KeyValue {
        KeyValue {
            key: Bytes::from(key.to_owned()),
            value: Some(AnyValue {
                value: Some(Value::StringValue(Bytes::from(value.to_owned()))),
            }),
        }
    }

    fn strings(key: &str, values: &[&str]) -> KeyValue {
        KeyValue {
            key: Bytes::from(key.to_owned()),
            value: Some(AnyValue {
                value: Some(Value::ArrayValue(ArrayValue {
                    values: values
                        .iter()
                        .map(|v| AnyValue {
                            value: Some(Value::StringValue(Bytes::from((*v).to_owned()))),
                        })
                        .collect(),
                })),
            }),
        }
    }

    #[test]
    fn metadata_is_assembled_with_earlier_sources_winning() {
        let attributes = Attributes::new(&[
            string("langfuse.trace.metadata.team", r#""evals""#),
            string("langfuse.trace.metadata.n", "3"),
            string("langsmith.metadata.team", "core"),
            string("langsmith.metadata.raw", r#"{"kept":"as text"}"#),
            string("metadata", r#"{"team": "x", "attempt": 2}"#),
            string("traceloop.association.properties.user_id", "u7"),
            string("langfuse.observation.metadata", "not an object"),
        ]);
        assert_eq!(
            Json::Object(metadata(&attributes)),
            json!({
                "team": "core",
                "raw": r#"{"kept":"as text"}"#,
                "n": 3,
                "attempt": 2,
                "user_id": "u7",
            })
        );
        assert!(metadata(&Attributes::default()).is_empty());
    }

    #[test]
    fn tags_come_from_the_first_source() {
        let attributes = Attributes::new(&[
            string("langsmith.span.tags", "fixture, otel,, "),
            strings("tag.tags", &["ignored"]),
        ]);
        assert_eq!(
            tags(&attributes),
            Some(vec!["fixture".into(), "otel".into()])
        );
        let attributes = Attributes::new(&[strings("langfuse.trace.tags", &["a", "b"])]);
        assert_eq!(tags(&attributes), Some(vec!["a".into(), "b".into()]));
        let attributes = Attributes::new(&[string("tag.tags", r#"["x", 1]"#)]);
        assert_eq!(tags(&attributes), Some(vec!["x".into()]));
        assert_eq!(tags(&Attributes::default()), None);
    }
}
