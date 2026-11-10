//! OTLP attribute values as JSON, and lookups by attribute name.
//!
//! `AnyValue` maps to JSON as the data model's `attributes` column stores
//! it (`docs/contracts/data-model.md` section 4.1): strings, booleans and
//! integers as themselves, doubles as numbers (`"NaN"`, `"Infinity"` and
//! `"-Infinity"` as strings, like the proto3 JSON mapping), arrays as
//! arrays, key-value lists as objects (a repeated key keeps its last
//! value), bytes as standard base64 and an empty value as `null`. Text
//! that is not UTF-8 is decoded with U+FFFD.

use std::collections::HashMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Map, Value as Json};

use super::proto::{self, AnyValue, KeyValue, Value};

/// The JSON form of an attribute value.
pub fn to_json(value: Option<&AnyValue>) -> Json {
    let Some(value) = value.and_then(|v| v.value.as_ref()) else {
        return Json::Null;
    };
    match value {
        Value::StringValue(text) => Json::String(proto::text(text).into_owned()),
        Value::BoolValue(flag) => Json::Bool(*flag),
        Value::IntValue(int) => Json::from(*int),
        Value::DoubleValue(double) => double_json(*double),
        Value::ArrayValue(array) => {
            Json::Array(array.values.iter().map(|v| to_json(Some(v))).collect())
        }
        Value::KvlistValue(list) => Json::Object(to_object(&list.values)),
        Value::BytesValue(bytes) => Json::String(STANDARD.encode(bytes)),
    }
}

fn double_json(double: f64) -> Json {
    serde_json::Number::from_f64(double).map_or_else(
        || {
            Json::String(
                if double.is_nan() {
                    "NaN"
                } else if double > 0.0 {
                    "Infinity"
                } else {
                    "-Infinity"
                }
                .to_owned(),
            )
        },
        Json::Number,
    )
}

/// Key-value pairs as a JSON object; a repeated key keeps its last value.
pub fn to_object(pairs: &[KeyValue]) -> Map<String, Json> {
    pairs
        .iter()
        .map(|pair| {
            (
                proto::text(&pair.key).into_owned(),
                to_json(pair.value.as_ref()),
            )
        })
        .collect()
}

/// The attributes of a span (or event, resource, scope) as JSON, with a
/// lookup by name. A repeated name keeps its last value, as when an SDK
/// sets an attribute twice.
#[derive(Clone, Debug, Default)]
pub struct Attributes {
    /// Names and values in the order sent, repeated names removed.
    entries: Vec<(String, Json)>,
    index: HashMap<String, usize>,
}

impl Attributes {
    /// The attributes of `pairs`.
    pub fn new(pairs: &[KeyValue]) -> Self {
        let mut attributes = Self {
            entries: Vec::with_capacity(pairs.len()),
            index: HashMap::with_capacity(pairs.len()),
        };
        for pair in pairs {
            let key = proto::text(&pair.key).into_owned();
            let value = to_json(pair.value.as_ref());
            if let Some(entry) = attributes
                .index
                .get(&key)
                .and_then(|&position| attributes.entries.get_mut(position))
            {
                entry.1 = value;
            } else {
                attributes
                    .index
                    .insert(key.clone(), attributes.entries.len());
                attributes.entries.push((key, value));
            }
        }
        attributes
    }

    /// The value of `name`.
    pub fn get(&self, name: &str) -> Option<&Json> {
        self.index
            .get(name)
            .and_then(|&position| self.entries.get(position))
            .map(|(_, value)| value)
    }

    /// The value of `name` when it is a non-empty string.
    pub fn str(&self, name: &str) -> Option<&str> {
        self.get(name)
            .and_then(Json::as_str)
            .filter(|text| !text.is_empty())
    }

    /// The first of `names` that holds a non-empty string.
    pub fn first_str(&self, names: &[&str]) -> Option<&str> {
        names.iter().find_map(|name| self.str(name))
    }

    /// Every attribute, in the order sent.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Json)> {
        self.entries
            .iter()
            .map(|(key, value)| (key.as_str(), value))
    }

    /// The attributes whose name starts with `prefix`, with the prefix
    /// removed (and non-empty).
    pub fn with_prefix<'a>(&'a self, prefix: &'a str) -> impl Iterator<Item = (&'a str, &'a Json)> {
        self.iter().filter_map(move |(key, value)| {
            key.strip_prefix(prefix)
                .filter(|rest| !rest.is_empty())
                .map(|rest| (rest, value))
        })
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use serde_json::json;

    use super::*;
    use crate::otlp::proto::{ArrayValue, KeyValueList};

    fn kv(key: &str, value: Value) -> KeyValue {
        KeyValue {
            key: Bytes::from(key.to_owned()),
            value: Some(AnyValue { value: Some(value) }),
        }
    }

    fn text(value: &str) -> Value {
        Value::StringValue(Bytes::from(value.to_owned()))
    }

    #[test]
    fn values_map_to_json() {
        let pairs = vec![
            kv("s", text("été")),
            kv("bad", Value::StringValue(Bytes::from_static(b"a\xffb"))),
            kv("b", Value::BoolValue(true)),
            kv("i", Value::IntValue(i64::MIN)),
            kv("d", Value::DoubleValue(0.5)),
            kv("nan", Value::DoubleValue(f64::NAN)),
            kv("inf", Value::DoubleValue(f64::NEG_INFINITY)),
            kv(
                "a",
                Value::ArrayValue(ArrayValue {
                    values: vec![
                        AnyValue { value: None },
                        AnyValue {
                            value: Some(Value::IntValue(1)),
                        },
                    ],
                }),
            ),
            kv(
                "k",
                Value::KvlistValue(KeyValueList {
                    values: vec![kv("x", Value::IntValue(1)), kv("x", Value::IntValue(2))],
                }),
            ),
            kv("y", Value::BytesValue(Bytes::from_static(&[0xff, 0]))),
            KeyValue {
                key: Bytes::from_static(b"empty"),
                value: None,
            },
        ];
        assert_eq!(
            Json::Object(to_object(&pairs)),
            json!({
                "s": "été", "bad": "a\u{FFFD}b", "b": true, "i": i64::MIN, "d": 0.5,
                "nan": "NaN", "inf": "-Infinity", "a": [null, 1], "k": {"x": 2},
                "y": "/wA=", "empty": null,
            })
        );
    }

    #[test]
    fn lookups_keep_the_last_value_and_the_first_order() {
        let attributes = Attributes::new(&[
            kv("llm.input_messages.0.message.role", text("user")),
            kv("name", text("")),
            kv("model", text("a")),
            kv("model", text("b")),
        ]);
        assert_eq!(attributes.str("model"), Some("b"));
        assert_eq!(attributes.str("name"), None);
        assert_eq!(attributes.get("name"), Some(&json!("")));
        assert_eq!(attributes.first_str(&["name", "model"]), Some("b"));
        let keys: Vec<_> = attributes.iter().map(|(k, _)| k).collect();
        assert_eq!(keys, ["llm.input_messages.0.message.role", "name", "model"]);
        let prefixed: Vec<_> = attributes.with_prefix("llm.input_messages.").collect();
        assert_eq!(prefixed, [("0.message.role", &json!("user"))]);
        assert!(!attributes.is_empty());
        assert!(Attributes::default().is_empty());
    }

    #[test]
    fn infinities_keep_their_sign_as_text() {
        assert_eq!(double_json(f64::INFINITY), json!("Infinity"));
        assert_eq!(double_json(f64::NEG_INFINITY), json!("-Infinity"));
        assert_eq!(double_json(f64::NAN), json!("NaN"));
    }
}
