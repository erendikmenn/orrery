//! JSON values written to `jsonb` columns.
//!
//! `jsonb` rejects the NUL character (`\u0000`), which the SDKs send in
//! text extracted from PDFs and OCR. Values bound for `jsonb` columns
//! (project `extra`, dataset and example metadata) have NUL replaced by
//! U+FFFD, in strings and object keys alike
//! (`docs/contracts/data-model.md` section 12).
//!
//! `jsonb` numbers are Postgres `numeric`: exponents are expanded to digits,
//! so a token of a few bytes can become megabytes in every read, and it
//! rejects others outright. These columns hold structural JSON (ADR 0024),
//! so numbers bound for them are binary64, as they were before payloads kept
//! their tokens; [`jsonb_value`] and [`jsonb_object`] refuse the others.

use serde_json::{Map, Value};

use crate::MetaError;

const REPLACEMENT: &str = "\u{FFFD}";

/// `value` as `field` of a `jsonb` column stores it.
pub(crate) fn jsonb_value(field: &'static str, value: Value) -> Result<Value, MetaError> {
    orrery_core::json::binary64_numbers(without_nul(value))
        .ok_or(MetaError::NumberOutOfRange { field })
}

/// `map` as `field` of a `jsonb` column stores it.
pub(crate) fn jsonb_object(
    field: &'static str,
    map: Map<String, Value>,
) -> Result<Map<String, Value>, MetaError> {
    match jsonb_value(field, Value::Object(map))? {
        Value::Object(map) => Ok(map),
        _ => Err(MetaError::Corrupt("a JSON object changed its type")),
    }
}

/// `value` with every NUL character replaced by U+FFFD.
fn without_nul(value: Value) -> Value {
    match value {
        Value::String(text) => Value::String(replace_nul(text)),
        Value::Array(items) => Value::Array(items.into_iter().map(without_nul).collect()),
        Value::Object(map) => Value::Object(object_without_nul(map)),
        other => other,
    }
}

/// `map` with every NUL character replaced by U+FFFD.
fn object_without_nul(map: Map<String, Value>) -> Map<String, Value> {
    map.into_iter()
        .map(|(key, value)| (replace_nul(key), without_nul(value)))
        .collect()
}

/// `text` with every NUL character replaced by U+FFFD: Postgres `text`
/// rejects NUL too (descriptions).
pub(crate) fn replace_nul(text: String) -> String {
    if text.contains('\0') {
        text.replace('\0', REPLACEMENT)
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn nul_is_replaced_everywhere() {
        let value = json!({"a\u{0}": ["x\u{0}y", {"k": "\u{0}"}], "n": 1, "b": true});
        assert_eq!(
            without_nul(value),
            json!({"a\u{FFFD}": ["x\u{FFFD}y", {"k": "\u{FFFD}"}], "n": 1, "b": true})
        );
        assert_eq!(without_nul(json!("plain")), json!("plain"));
        assert_eq!(without_nul(Value::Null), Value::Null);
    }
}
