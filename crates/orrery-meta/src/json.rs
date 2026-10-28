//! JSON values written to `jsonb` columns.
//!
//! `jsonb` rejects the NUL character (`\u0000`), which the SDKs send in
//! text extracted from PDFs and OCR. Values bound for `jsonb` columns
//! (project `extra`, dataset and example metadata) have NUL replaced by
//! U+FFFD, in strings and object keys alike
//! (`docs/contracts/data-model.md` section 12).

use serde_json::{Map, Value};

const REPLACEMENT: &str = "\u{FFFD}";

/// `value` with every NUL character replaced by U+FFFD.
pub(crate) fn without_nul(value: Value) -> Value {
    match value {
        Value::String(text) => Value::String(replace_nul(text)),
        Value::Array(items) => Value::Array(items.into_iter().map(without_nul).collect()),
        Value::Object(map) => Value::Object(object_without_nul(map)),
        other => other,
    }
}

/// `map` with every NUL character replaced by U+FFFD.
pub(crate) fn object_without_nul(map: Map<String, Value>) -> Map<String, Value> {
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
