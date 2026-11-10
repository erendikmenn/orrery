//! Parsing the JSON that producers send and orrery stores, at any nesting
//! a producer can create (`docs/contracts/langsmith-compat.md` section
//! 2.5).
//!
//! `serde_json` refuses values nested deeper than 128 levels, but the
//! SDKs produce deeper ones (Python's `orjson` writes up to 254 levels, the
//! JS SDK's `JSON.stringify` has no limit; agent and graph state, ASTs and
//! nested JSON schemas get there). Values nested up to [`MAX_DEPTH`]
//! levels are parsed; deeper ones are refused with
//! [`ParseError::TooDeep`] before anything is built, so the recursion of
//! parsing, walking, serializing and dropping a value is bounded and fits
//! a thread's stack. LangSmith's own server parses with `orjson`, which
//! refuses 1,024 levels.

mod parser;
use serde_json::Value;

/// The deepest nesting parsed: arrays and objects inside each other.
pub const MAX_DEPTH: usize = 1_000;

/// A JSON text that cannot be parsed.
#[derive(Debug, thiserror::Error)]
pub enum ParseError {
    /// Not JSON; the position only, never the text.
    #[error("invalid JSON at line {line}, column {column}")]
    Invalid {
        /// The line of the error (1-based).
        line: usize,
        /// The column of the error (1-based).
        column: usize,
    },
    /// Arrays and objects nested deeper than [`MAX_DEPTH`].
    #[error("JSON nested deeper than {MAX_DEPTH} levels")]
    TooDeep,
}

impl From<serde_json::Error> for ParseError {
    fn from(err: serde_json::Error) -> Self {
        Self::Invalid {
            line: err.line(),
            column: err.column(),
        }
    }
}

/// The deepest nesting of arrays and objects in `text`, found without
/// parsing (brackets inside strings do not count). Exact for valid JSON;
/// for other text it is what a parse would meet before failing, at most.
pub fn nesting_depth(text: &[u8]) -> usize {
    let mut depth: usize = 0;
    let mut deepest = 0;
    let mut in_string = false;
    let mut escaped = false;
    for &byte in text {
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'[' | b'{' => {
                depth += 1;
                deepest = deepest.max(depth);
            }
            b']' | b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    deepest
}

/// Numeric representation selected by a versioned ingest mapping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NumberPolicy {
    /// Preserve validated source tokens exactly (mapping version 2).
    Exact,
    /// Historical integer/binary64 conversion (mapping version 1 replay).
    Legacy,
}

/// Parses one JSON value nested at most [`MAX_DEPTH`] levels deep, preserving
/// number tokens and ordinary object keys, including serde's internal names.
pub fn parse(text: &str) -> Result<Value, ParseError> {
    parse_with(text, NumberPolicy::Exact)
}

/// Parses with the numeric policy recorded in the archive mapping version.
pub fn parse_with(text: &str, policy: NumberPolicy) -> Result<Value, ParseError> {
    if nesting_depth(text.as_bytes()) > MAX_DEPTH {
        return Err(ParseError::TooDeep);
    }
    parser::Parser::new(text, policy).document()
}

/// `value` with every number as an integer or binary64 float, the way a
/// parse with [`NumberPolicy::Legacy`] reads it: for stores that hold
/// structural JSON, not lexical payloads (ADR 0024). `None` when a number
/// does not fit binary64 (`1e400`). What comes back is short whatever the
/// source token: `1e-200000` becomes `0.0`, so a store that expands exponents
/// (Postgres `numeric`) cannot turn a few bytes into megabytes.
pub fn binary64_numbers(value: Value) -> Option<Value> {
    Some(match value {
        Value::Number(number) => parse_with(number.as_str(), NumberPolicy::Legacy).ok()?,
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(binary64_numbers)
                .collect::<Option<_>>()?,
        ),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(key, value)| Some((key, binary64_numbers(value)?)))
                .collect::<Option<_>>()?,
        ),
        other => other,
    })
}

/// A schema-typed object payload, decoded from its original token stream.
/// Using `RawValue` here also avoids interpreting customer keys as serde's
/// private number representation during a second Value deserialization.
pub fn deserialize_object<'de, D: serde::Deserializer<'de>>(
    decoder: D,
) -> Result<serde_json::Map<String, Value>, D::Error> {
    use serde::Deserialize as _;
    let raw = Box::<serde_json::value::RawValue>::deserialize(decoder)?;
    object(raw.get()).map_err(serde::de::Error::custom)
}

fn object(text: &str) -> Result<serde_json::Map<String, Value>, &'static str> {
    match parse(text) {
        Ok(Value::Object(map)) => Ok(map),
        _ => Err("must be a valid JSON object"),
    }
}

/// An omitted/null or exact object payload.
pub fn deserialize_optional_object<'de, D: serde::Deserializer<'de>>(
    decoder: D,
) -> Result<Option<serde_json::Map<String, Value>>, D::Error> {
    use serde::Deserialize as _;
    Option::<Box<serde_json::value::RawValue>>::deserialize(decoder)?
        .map(|raw| object(raw.get()).map_err(serde::de::Error::custom))
        .transpose()
}

/// An omitted/null or exact JSON value of any type; combine with
/// serde(default). Plain `Value` decoding changes exponent spellings, also
/// when `serde_json::from_value` moves a `Value` into a typed field.
pub fn deserialize_optional_value<'de, D: serde::Deserializer<'de>>(
    decoder: D,
) -> Result<Option<Value>, D::Error> {
    use serde::Deserialize as _;
    Option::<Box<serde_json::value::RawValue>>::deserialize(decoder)?
        .map(|raw| parse(raw.get()).map_err(serde::de::Error::custom))
        .transpose()
}

/// A merge-patch JSON value of any type, kept exact; combine with
/// serde(default) for Unchanged.
pub fn deserialize_patch_value<'de, D: serde::Deserializer<'de>>(
    decoder: D,
) -> Result<crate::patch::Patch<Value>, D::Error> {
    deserialize_optional_value(decoder)
        .map(|value| value.map_or(crate::patch::Patch::Clear, crate::patch::Patch::Set))
}

/// Sets field `key` of the object `target` to `value` (`null` when `None`).
/// `json!` and `to_value` read numbers again and change exponent spellings,
/// so response builders put exact values in afterwards with this.
pub fn set_exact(target: &mut Value, key: &str, value: Option<&Value>) {
    if let Value::Object(fields) = target {
        fields.insert(key.to_owned(), value.cloned().unwrap_or(Value::Null));
    }
}

/// A non-nullable merge-patch payload; combine with serde(default) so an
/// omitted field stays `None`. A `null` is an error.
pub fn deserialize_present_object<'de, D: serde::Deserializer<'de>>(
    decoder: D,
) -> Result<Option<serde_json::Map<String, Value>>, D::Error> {
    deserialize_optional_object(decoder)?
        .map(Some)
        .ok_or_else(|| serde::de::Error::custom("must not be null"))
}

/// A merge-patch payload; combine with serde(default) for Unchanged.
pub fn deserialize_patch_object<'de, D: serde::Deserializer<'de>>(
    decoder: D,
) -> Result<crate::patch::Patch<serde_json::Map<String, Value>>, D::Error> {
    deserialize_optional_object(decoder)
        .map(|value| value.map_or(crate::patch::Patch::Clear, crate::patch::Patch::Set))
}

/// Schema-typed finite floats nested in tagged serde enums need to recognize
/// the arbitrary-precision number representation before converting to f64.
pub fn deserialize_optional_f64<'de, D: serde::Deserializer<'de>>(
    decoder: D,
) -> Result<Option<f64>, D::Error> {
    use serde::Deserialize as _;
    Option::<serde_json::Number>::deserialize(decoder)?
        .map(|value| {
            value
                .as_f64()
                .filter(|n| n.is_finite())
                .ok_or_else(|| serde::de::Error::custom("number must be finite"))
        })
        .transpose()
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn nested(depth: usize) -> String {
        format!(
            "{}1{}",
            "{\"k\":[".repeat(depth / 2),
            "]}".repeat(depth / 2)
        )
    }

    #[test]
    fn depth_counts_arrays_and_objects_outside_strings() {
        assert_eq!(nesting_depth(b"1"), 0);
        assert_eq!(nesting_depth(br#"{"a": [1, {"b": []}]}"#), 4);
        assert_eq!(nesting_depth(br#"{"a": "[[[{{{", "b": "\"[["}"#), 1);
        assert_eq!(nesting_depth(br#"["\\", [[]]]"#), 3);
        assert_eq!(nesting_depth(nested(MAX_DEPTH).as_bytes()), MAX_DEPTH);
        // Unbalanced text never underflows.
        assert_eq!(nesting_depth(b"]]]["), 1);
    }

    #[test]
    fn values_parse_up_to_the_limit_and_round_trip() {
        // Deeper than serde_json's own limit of 128.
        let text = nested(MAX_DEPTH);
        let value = parse(&text).unwrap();
        assert_eq!(serde_json::to_string(&value).unwrap(), text);
        let clone = value.clone();
        assert_eq!(clone, value);
        drop(value);
        assert!(matches!(
            parse(&nested(MAX_DEPTH + 2)),
            Err(ParseError::TooDeep)
        ));
        let arrays = format!("{}{}", "[".repeat(MAX_DEPTH), "]".repeat(MAX_DEPTH));
        assert!(parse(&arrays).unwrap().is_array());
        assert!(matches!(
            parse(&format!("[{arrays}]")),
            Err(ParseError::TooDeep)
        ));
    }

    #[test]
    fn numeric_tokens_and_customer_keys_survive_structural_canonicalization() {
        let text = r#"{ "z": 1E+003, "n": -0, "big": 18446744073709551617, "tiny": 1e-9999, "huge": 1e400, "fraction": 1.00, "z": 2E003 }"#;
        assert_eq!(
            parse(text).unwrap().to_string(),
            r#"{"big":18446744073709551617,"fraction":1.00,"huge":1e400,"n":-0,"tiny":1e-9999,"z":2E003}"#
        );
        let private = r#"{"$serde_json::private::Number":"customer data"}"#;
        assert_eq!(parse(private).unwrap().to_string(), private);
        for invalid in [
            "NaN",
            "Infinity",
            "-Infinity",
            "01",
            "1.",
            ".1",
            "+1",
            "1e",
            "[1,]",
            "{\"a\":1,}",
        ] {
            assert!(parse(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn legacy_numbers_reproduce_mapping_one_without_changing_exact_parsing() {
        let input = "[-0,1e0,18446744073709551617,1E+003]";
        assert_eq!(
            parse_with(input, NumberPolicy::Legacy).unwrap().to_string(),
            "[-0.0,1.0,1.8446744073709552e+19,1000.0]"
        );
        assert!(parse_with("1e400", NumberPolicy::Legacy).is_err());
        assert_eq!(parse(input).unwrap().to_string(), input);
    }

    #[test]
    fn typed_fields_keep_number_spellings_through_text_and_values() {
        #[derive(serde::Deserialize)]
        struct Fields {
            #[serde(default, deserialize_with = "deserialize_optional_value")]
            exact: Option<Value>,
            #[serde(default, deserialize_with = "deserialize_patch_value")]
            patch: crate::patch::Patch<Value>,
        }
        let text = r#"{"exact":{"x":1E+003},"patch":[1e999999]}"#;
        for fields in [
            serde_json::from_str::<Fields>(text).unwrap(),
            serde_json::from_value::<Fields>(parse(text).unwrap()).unwrap(),
        ] {
            assert_eq!(fields.exact.unwrap().to_string(), r#"{"x":1E+003}"#);
            let crate::patch::Patch::Set(patch) = fields.patch else {
                panic!("the patch was set");
            };
            assert_eq!(patch.to_string(), "[1e999999]");
        }
        let empty: Fields = serde_json::from_str(r#"{"exact":null,"patch":null}"#).unwrap();
        assert_eq!(empty.exact, None);
        assert_eq!(empty.patch, crate::patch::Patch::Clear);
        let omitted: Fields = serde_json::from_str("{}").unwrap();
        assert_eq!(omitted.patch, crate::patch::Patch::Unchanged);

        let mut built = serde_json::json!({"a": 1});
        set_exact(&mut built, "b", Some(&parse("1E+003").unwrap()));
        set_exact(&mut built, "c", None);
        assert_eq!(built.to_string(), r#"{"a":1,"b":1E+003,"c":null}"#);
    }

    #[test]
    fn binary64_numbers_bound_what_a_structural_store_receives() {
        let value = parse(r#"{"a":[1E+003,1e-200000],"b":-0,"c":18446744073709551617,"d":7}"#);
        assert_eq!(
            binary64_numbers(value.unwrap()).unwrap().to_string(),
            r#"{"a":[1000.0,0.0],"b":-0.0,"c":1.8446744073709552e+19,"d":7}"#
        );
        for out_of_range in ["1e400", "-1e400", "1e999999", r#"[{"x":[1e309]}]"#] {
            assert_eq!(binary64_numbers(parse(out_of_range).unwrap()), None);
        }
    }

    #[test]
    fn strings_refuse_what_json_does() {
        for invalid in [
            "\"a\nb\"",
            "\"a\tb\"",
            "\"\u{1}\"",
            r#""\x""#,
            r#""\ud83d""#,
            r#""a"#,
        ] {
            assert!(parse(invalid).is_err(), "{invalid}");
        }
        assert_eq!(parse(r#""\u00e9\n""#).unwrap(), Value::from("\u{e9}\n"));
        assert_eq!(
            parse("\"\u{e9}\u{1F600}\"").unwrap(),
            Value::from("\u{e9}\u{1F600}")
        );
    }

    #[test]
    fn errors_name_the_position_only() {
        let message = parse("{\"secret\": nope}").unwrap_err().to_string();
        assert!(message.starts_with("invalid JSON at line 1"), "{message}");
        assert!(!message.contains("secret"));
        assert!(parse("").is_err());
        assert!(parse("[1] [2]").is_err());
        assert!(parse("[1").is_err());
    }

    proptest! {
        #[test]
        fn the_number_grammar_is_the_one_serde_json_accepts(text in "[-+.eE0-9]{1,12}") {
            let accepted = serde_json::from_str::<serde_json::Number>(&text).is_ok();
            prop_assert_eq!(parser::is_json_number(text.as_bytes()), accepted, "{}", text);
        }

        #[test]
        fn strings_decode_like_serde_json(text in "\\PC{0,24}") {
            let token = serde_json::to_string(&text).unwrap();
            prop_assert_eq!(parse(&token).unwrap(), Value::String(text));
        }

        #[test]
        fn depth_never_undercounts_what_parses(text in "[\\[\\]{}\":a1, \\\\]{0,64}") {
            if let Ok(value) = serde_json::from_str::<Value>(&text) {
                prop_assert!(depth_of(&value) <= nesting_depth(text.as_bytes()));
            }
        }
    }

    fn depth_of(value: &Value) -> usize {
        match value {
            Value::Array(items) => 1 + items.iter().map(depth_of).max().unwrap_or(0),
            Value::Object(map) => 1 + map.values().map(depth_of).max().unwrap_or(0),
            _ => 0,
        }
    }

    #[derive(serde::Deserialize)]
    struct Required {
        #[serde(deserialize_with = "deserialize_object")]
        o: serde_json::Map<String, Value>,
    }

    #[derive(serde::Deserialize)]
    struct Optional {
        #[serde(default, deserialize_with = "deserialize_optional_object")]
        o: Option<serde_json::Map<String, Value>>,
    }

    #[derive(serde::Deserialize)]
    struct Present {
        #[serde(default, deserialize_with = "deserialize_present_object")]
        o: Option<serde_json::Map<String, Value>>,
    }

    #[test]
    fn object_fields_keep_their_content() {
        let required: Required = serde_json::from_str(r#"{"o":{"a":1}}"#).unwrap();
        assert_eq!(required.o["a"], serde_json::json!(1));
        assert!(serde_json::from_str::<Required>(r#"{"o":[1]}"#).is_err());
        let optional: Optional = serde_json::from_str(r#"{"o":{"a":1}}"#).unwrap();
        assert_eq!(optional.o.unwrap()["a"], serde_json::json!(1));
        let optional: Optional = serde_json::from_str(r#"{"o":null}"#).unwrap();
        assert!(optional.o.is_none());
        let present: Present = serde_json::from_str(r#"{"o":{"a":1}}"#).unwrap();
        assert_eq!(present.o.unwrap()["a"], serde_json::json!(1));
        assert!(serde_json::from_str::<Present>(r#"{"o":null}"#).is_err());
    }

    #[test]
    fn nesting_depth_counts_open_levels_not_brackets_seen() {
        assert_eq!(nesting_depth(br"[[],[],[]]"), 2);
    }

    #[test]
    fn parse_errors_name_their_line_and_column() {
        assert!(matches!(
            parse("\n  x"),
            Err(ParseError::Invalid { line: 2, column: 3 })
        ));
    }

    #[test]
    fn false_and_legacy_negative_integers_parse() {
        assert_eq!(parse("false").unwrap(), serde_json::json!(false));
        assert_eq!(
            parse_with("-5", NumberPolicy::Legacy).unwrap(),
            serde_json::json!(-5)
        );
    }
}
