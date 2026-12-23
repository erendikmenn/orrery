//! Lenient JSON decoding and canonical JSON text
//! (`docs/contracts/langsmith-compat.md` section 2.5,
//! `docs/contracts/data-model.md` section 4.1).
//!
//! The SDKs produce JSON that strict decoders refuse:
//!
//! - **Lone surrogates.** JavaScript's `JSON.stringify` writes an unpaired
//!   UTF-16 surrogate as an escape (`"\ud83d"`) whenever a string was cut
//!   by UTF-16 index. Such an escape is decoded as U+FFFD and the rest of
//!   the value is kept.
//! - **Invalid UTF-8** in a body is decoded as U+FFFD.
//!
//! `\u0000` (NUL) is valid JSON and is kept. Values are re-serialized as
//! canonical text: compact UTF-8 JSON without `\uXXXX` escapes for
//! non-ASCII characters (so full-text search sees the characters), object
//! keys sorted.

use std::borrow::Cow;

use serde_json::Value;

use crate::shape::repaired_bytes;

/// The escape that replaces an unpaired surrogate escape (same length).
const REPLACEMENT_ESCAPE: &[u8; 6] = b"\\uFFFD";

/// A JSON text that cannot be decoded even leniently, or that nests
/// deeper than [`orrery_core::json::MAX_DEPTH`] levels.
pub use orrery_core::json::ParseError as JsonError;

/// `bytes` as text: invalid UTF-8 sequences become U+FFFD, a leading
/// byte-order mark is dropped, and unpaired surrogate escapes become
/// `\uFFFD`. Borrows when nothing needs repair.
pub fn repair(bytes: &[u8]) -> Cow<'_, str> {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    match lossy(bytes) {
        Cow::Borrowed(text) => fix_lone_surrogates(text),
        Cow::Owned(text) => match fix_lone_surrogates(&text) {
            Cow::Borrowed(_) => Cow::Owned(text),
            Cow::Owned(fixed) => Cow::Owned(fixed),
        },
    }
}

/// The object key `serde_json` keeps for its own `RawValue`.
const RAW_VALUE_KEY: &[u8] = b"$serde_json::private::RawValue";

/// `text` with every object key that spells [`RAW_VALUE_KEY`] renamed, at the
/// same length: `serde_json` refuses a `RawValue` holding such a key, however
/// deep, although a customer may send one. Byte ranges found in the result are
/// those of `text`; its content is not. Borrows when no key spells it.
pub(crate) fn rename_raw_value_keys(text: &str) -> Cow<'_, str> {
    let bytes = text.as_bytes();
    let mut renamed: Option<Vec<u8>> = None;
    let mut at = 0_usize;
    while let Some(quote) = memchr::memchr(b'"', bytes.get(at..).unwrap_or_default()) {
        at += quote + 1;
        if let Some(first) = raw_value_key_at(bytes, at) {
            let out = renamed.get_or_insert_with(|| bytes.to_vec());
            // `$` becomes `_`, spelled as the text spelled it.
            let digits: &[u8] = if first == 1 { b"_" } else { b"5f" };
            let end = at + first;
            if let Some(slot) = out.get_mut(end - digits.len()..end) {
                slot.copy_from_slice(digits);
            }
        }
    }
    renamed
        .and_then(|out| String::from_utf8(out).ok())
        .map_or(Cow::Borrowed(text), Cow::Owned)
}

/// The length of the first character's spelling when the string that starts at
/// `at` is [`RAW_VALUE_KEY`] and names a member of an object.
fn raw_value_key_at(bytes: &[u8], at: usize) -> Option<usize> {
    let mut cursor = at;
    let mut first = 0_usize;
    for &expected in RAW_VALUE_KEY {
        let rest = bytes.get(cursor..)?;
        let width = if rest.first() == Some(&expected) {
            1
        } else {
            let digits = rest.strip_prefix(b"\\u")?.get(..4)?;
            let code = u32::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()?;
            if code != u32::from(expected) {
                return None;
            }
            6
        };
        if first == 0 {
            first = width;
        }
        cursor += width;
    }
    let rest = bytes.get(cursor..)?.strip_prefix(b"\"")?;
    (rest.trim_ascii_start().first() == Some(&b':')).then_some(first)
}

/// `bytes` as text, with invalid sequences replaced by U+FFFD: what
/// `String::from_utf8_lossy` returns, in a buffer of exactly its length.
/// That one starts at the length of `bytes` and doubles when a replacement
/// outgrows it, so two stray bytes in a large body would cost another copy
/// of its text, beyond what a request reserves ([`crate::shape`]).
pub fn lossy(bytes: &[u8]) -> Cow<'_, str> {
    if let Ok(text) = std::str::from_utf8(bytes) {
        return Cow::Borrowed(text);
    }
    let mut text = String::with_capacity(repaired_bytes(bytes));
    for chunk in bytes.utf8_chunks() {
        text.push_str(chunk.valid());
        if !chunk.invalid().is_empty() {
            text.push(char::REPLACEMENT_CHARACTER);
        }
    }
    Cow::Owned(text)
}

/// Parses one JSON value leniently: [`repair`], then a strict parse of
/// values nested up to [`orrery_core::json::MAX_DEPTH`] levels.
pub fn parse(bytes: &[u8]) -> Result<Value, JsonError> {
    orrery_core::json::parse_with(&repair(bytes), number_policy())
}

thread_local! {
    /// The rules a decoder on this thread follows: the newest of any
    /// protocol, unless [`with_mapping_rules`] scopes a recorded version.
    static MAPPING: std::cell::Cell<u32> = const {
        std::cell::Cell::new(NEWEST_RULES)
    };
}

/// The newest rules of any protocol family: each counts its own versions.
const NEWEST_RULES: u32 = if crate::otlp::MAPPING_RULES > crate::pipeline::MAPPING_RULES {
    crate::otlp::MAPPING_RULES
} else {
    crate::pipeline::MAPPING_RULES
};

/// The mapping rules in force on this thread.
pub(crate) fn mapping_rules() -> u32 {
    MAPPING.with(std::cell::Cell::get)
}

fn number_policy() -> orrery_core::json::NumberPolicy {
    if MAPPING.with(std::cell::Cell::get) == 1 {
        orrery_core::json::NumberPolicy::Legacy
    } else {
        orrery_core::json::NumberPolicy::Exact
    }
}

pub(crate) fn count_policy() -> orrery_core::usage::CountPolicy {
    counts_for_mapping(MAPPING.with(std::cell::Cell::get))
}

pub(crate) const fn counts_for_mapping(rules: u32) -> orrery_core::usage::CountPolicy {
    if rules < 3 {
        orrery_core::usage::CountPolicy::Legacy
    } else {
        orrery_core::usage::CountPolicy::Exact
    }
}

pub(crate) fn cost_policy() -> orrery_core::usage::CostPolicy {
    if MAPPING.with(std::cell::Cell::get) < crate::otlp::SOURCE_COST_RULES {
        orrery_core::usage::CostPolicy::Rounded
    } else {
        orrery_core::usage::CostPolicy::Source
    }
}

/// Scope recorded rules to a synchronous decoder. Never hold across await:
/// each blocking decoder restores its thread's mapping on return or unwind.
pub(crate) fn with_mapping_rules<T>(rules: u32, decode: impl FnOnce() -> T) -> T {
    struct Restore(u32);
    impl Drop for Restore {
        fn drop(&mut self) {
            MAPPING.with(|p| p.set(self.0));
        }
    }
    let _restore = Restore(MAPPING.with(|p| p.replace(rules)));
    decode()
}

/// Multipart main parts were parsed during asynchronous streaming. Reapply
/// historical numeric conversion synchronously before field normalization.
pub(crate) fn recorded_object(
    object: serde_json::Map<String, Value>,
) -> Result<serde_json::Map<String, Value>, JsonError> {
    if number_policy() == orrery_core::json::NumberPolicy::Exact {
        return Ok(object);
    }
    let text = canonical(&Value::Object(object));
    match parse(text.as_bytes())? {
        Value::Object(object) => Ok(object),
        _ => Err(JsonError::Invalid { line: 1, column: 1 }),
    }
}

/// The canonical text of a value: compact, UTF-8, keys sorted.
pub fn canonical(value: &Value) -> String {
    // Serializing a `Value` into a String cannot fail: its map keys are
    // strings and it holds no non-finite numbers.
    serde_json::to_string(value).unwrap_or_default()
}

/// The value of four hex digits.
fn hex4(digits: &[u8]) -> Option<u16> {
    let text = std::str::from_utf8(digits).ok()?;
    if text.len() != 4 {
        return None;
    }
    u16::from_str_radix(text, 16).ok()
}

const fn is_high_surrogate(unit: u16) -> bool {
    matches!(unit, 0xD800..=0xDBFF)
}

const fn is_low_surrogate(unit: u16) -> bool {
    matches!(unit, 0xDC00..=0xDFFF)
}

/// Replaces every `\uXXXX` escape of an unpaired UTF-16 surrogate in `text`
/// with `\uFFFD`; a high surrogate escape directly followed by a low one is
/// a valid pair and kept. Backslashes only occur inside strings in valid
/// JSON, so escapes are found by scanning backslashes, skipping the
/// escaped character of every other escape (`\\u` is a backslash and a
/// `u`, not an escape).
fn fix_lone_surrogates(text: &str) -> Cow<'_, str> {
    let bytes = text.as_bytes();
    let mut repaired: Option<Vec<u8>> = None;
    let mut copied = 0;
    let mut i = 0;
    while let Some(offset) = bytes.get(i..).and_then(|rest| memchr::memchr(b'\\', rest)) {
        let at = i + offset;
        match bytes.get(at + 1) {
            Some(b'u') => {}
            Some(_) => {
                i = at + 2;
                continue;
            }
            None => break,
        }
        let Some(unit) = bytes.get(at + 2..at + 6).and_then(hex4) else {
            // A malformed escape: the strict parse reports it.
            i = at + 2;
            continue;
        };
        if is_high_surrogate(unit) {
            let paired = bytes.get(at + 6..at + 8) == Some(b"\\u")
                && bytes
                    .get(at + 8..at + 12)
                    .and_then(hex4)
                    .is_some_and(is_low_surrogate);
            if paired {
                i = at + 12;
                continue;
            }
        } else if !is_low_surrogate(unit) {
            i = at + 6;
            continue;
        }
        let out = repaired.get_or_insert_with(|| Vec::with_capacity(bytes.len()));
        out.extend_from_slice(bytes.get(copied..at).unwrap_or_default());
        out.extend_from_slice(REPLACEMENT_ESCAPE);
        copied = at + 6;
        i = at + 6;
    }
    match repaired {
        None => Cow::Borrowed(text),
        Some(mut out) => {
            out.extend_from_slice(bytes.get(copied..).unwrap_or_default());
            // Only ASCII escapes were replaced by ASCII escapes, at
            // positions that start with an ASCII backslash.
            Cow::Owned(
                String::from_utf8(out)
                    .unwrap_or_else(|err| String::from_utf8_lossy(err.as_bytes()).into_owned()),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use proptest::prelude::*;
    use serde_json::json;

    use super::*;

    #[test]
    fn a_decoder_without_recorded_rules_follows_the_newest_of_any_family() {
        let newest = crate::otlp::MAPPING_RULES.max(crate::pipeline::MAPPING_RULES);
        assert_eq!(mapping_rules(), newest);
    }

    #[test]
    fn lone_surrogates_become_replacement_characters() {
        // JSON.stringify({t: "😀".slice(0, 1)}) and friends.
        assert_eq!(
            parse(br#"{"t":"\ud83d"}"#).unwrap(),
            json!({"t": "\u{FFFD}"})
        );
        assert_eq!(
            parse(br#"{"t":"a\uDE00b"}"#).unwrap(),
            json!({"t": "a\u{FFFD}b"})
        );
        assert_eq!(
            parse(br#"["\ud83d\ud83d", "\ud83d"]"#).unwrap(),
            json!(["\u{FFFD}\u{FFFD}", "\u{FFFD}"])
        );
        // A high surrogate followed by something else than a low one.
        assert_eq!(parse(br#""\ud83dA""#).unwrap(), json!("\u{FFFD}A"));
        // A trailing high surrogate at the very end of the string.
        assert_eq!(parse(br#""x\ud83d""#).unwrap(), json!("x\u{FFFD}"));
    }

    #[test]
    fn valid_pairs_and_escaped_backslashes_are_kept() {
        assert_eq!(parse(br#""\ud83d\ude00""#).unwrap(), json!("\u{1F600}"));
        // `\\ud83d` is a backslash followed by text, not an escape.
        assert_eq!(
            parse(br#""\\ud83d""#).unwrap(),
            Value::String("\\ud83d".to_owned())
        );
        assert_eq!(
            parse(br#""\\\ud83d""#).unwrap(),
            Value::String("\\\u{FFFD}".to_owned())
        );
        assert!(matches!(repair(br#"{"a":"\\u0041"}"#), Cow::Borrowed(_)));
    }

    #[test]
    fn nul_is_kept_and_written_as_an_escape() {
        let value = parse(br#"{"t":"x\u0000y"}"#).unwrap();
        assert_eq!(value["t"], "x\u{0}y");
        assert_eq!(canonical(&value), r#"{"t":"x\u0000y"}"#);
    }

    #[test]
    fn lossy_text_is_the_standard_one_in_a_buffer_of_its_length() {
        let large = [b"\xA9", "é".repeat(1_000).as_bytes(), b"\xC3"].concat();
        for bytes in [
            &b""[..],
            b"plain",
            "é€😀".as_bytes(),
            b"\xFF",
            b"\xFF\xFF\xFF",
            b"a\xF0\x9F\x98b",
            b"\xE2\x82",
            &large,
        ] {
            assert_eq!(lossy(bytes), String::from_utf8_lossy(bytes), "{bytes:?}");
        }
        assert!(matches!(lossy(b"plain"), Cow::Borrowed("plain")));
        let Cow::Owned(text) = lossy(&large) else {
            panic!("this input needs a repair");
        };
        assert_eq!(text.capacity(), text.len());
    }

    #[test]
    fn invalid_utf8_and_byte_order_marks_are_repaired() {
        let value = parse(b"\xEF\xBB\xBF{\"t\":\"a\xFFb\"}").unwrap();
        assert_eq!(value, json!({"t": "a\u{FFFD}b"}));
        let value = parse(b"{\"t\":\"\xC3\"}").unwrap();
        assert_eq!(value, json!({"t": "\u{FFFD}"}));
    }

    #[test]
    fn canonical_text_is_compact_sorted_utf8() {
        let value = parse(br#"{ "b": "\u00e9t\u00e9", "a": [1, 2.5, null] }"#).unwrap();
        assert_eq!(canonical(&value), r#"{"a":[1,2.5,null],"b":"été"}"#);
    }

    #[test]
    fn replay_number_policy_is_nested_and_thread_local() {
        let raw = b"[-0,1E003]";
        assert_eq!(canonical(&parse(raw).unwrap()), "[-0,1E003]");
        with_mapping_rules(1, || {
            assert_eq!(canonical(&parse(raw).unwrap()), "[-0.0,1000.0]");
            with_mapping_rules(2, || {
                assert_eq!(canonical(&parse(raw).unwrap()), "[-0,1E003]");
            });
            assert_eq!(canonical(&parse(raw).unwrap()), "[-0.0,1000.0]");
            assert_eq!(
                std::thread::spawn(|| canonical(&parse(b"1E003").unwrap()))
                    .join()
                    .unwrap(),
                "1E003"
            );
        });
        assert_eq!(canonical(&parse(raw).unwrap()), "[-0,1E003]");
    }

    #[test]
    fn errors_name_the_position_only() {
        let err = parse(b"{\"secret\": nope}").unwrap_err();
        let message = err.to_string();
        assert!(message.starts_with("invalid JSON at line 1"), "{message}");
        assert!(!message.contains("secret"));
        assert!(parse(b"").is_err());
        assert!(parse(br#""\u12""#).is_err());
        assert!(parse(br#""\"#).is_err());
    }

    #[test]
    fn nesting_is_bounded_far_above_serde_jsons_limit() {
        let nested = |depth: usize| format!("{}{}", "[".repeat(depth), "]".repeat(depth));
        assert!(parse(nested(500).as_bytes()).is_ok());
        assert!(matches!(
            parse(nested(10_000).as_bytes()),
            Err(JsonError::TooDeep)
        ));
    }

    proptest! {
        #[test]
        fn repair_never_panics_and_valid_json_round_trips(text in "\\PC{0,64}") {
            let _ = parse(text.as_bytes());
            let encoded = serde_json::to_string(&text).unwrap();
            prop_assert_eq!(parse(encoded.as_bytes()).unwrap(), Value::String(text));
        }

        #[test]
        fn arbitrary_bytes_never_panic(bytes in proptest::collection::vec(any::<u8>(), 0..128)) {
            let _ = parse(&bytes);
        }

        #[test]
        fn utf16_cut_strings_decode(units in proptest::collection::vec(any::<u16>(), 0..16)) {
            // What JSON.stringify writes for any UTF-16 string: every unit
            // outside printable ASCII as an escape.
            let mut json = String::from("\"");
            for unit in &units {
                write!(json, "\\u{unit:04x}").unwrap();
            }
            json.push('"');
            let expected: String = char::decode_utf16(units.iter().copied())
                .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
                .collect();
            prop_assert_eq!(parse(json.as_bytes()).unwrap(), Value::String(expected));
        }
    }

    #[test]
    fn a_malformed_escape_does_not_hide_the_next_lone_surrogate() {
        assert_eq!(repair(br#"[1,"\uZ\ud800"]"#), r#"[1,"\uZ\uFFFD"]"#);
        assert_eq!(
            repair(br#"["\u12\udc00\uZZZZ\ud83d"]"#),
            r#"["\u12\uFFFD\uZZZZ\uFFFD"]"#
        );
    }

    #[test]
    fn recorded_main_parts_take_the_number_rules_of_their_version() {
        // Parsed under the current rules, as streaming reads a main part.
        let object = || {
            let parsed = parse(br#"{"a":1E003}"#).unwrap();
            parsed.as_object().unwrap().clone()
        };
        let text = |rules| {
            let exact = object();
            canonical(&Value::Object(
                with_mapping_rules(rules, || recorded_object(exact)).unwrap(),
            ))
        };
        assert_eq!(text(1), r#"{"a":1000.0}"#);
        assert_eq!(text(crate::otlp::MAPPING_RULES), r#"{"a":1E003}"#);
    }

    #[test]
    fn a_key_spelling_the_raw_value_marker_is_renamed_in_place() {
        let marker = "$serde_json::private::RawValue";
        for (text, expected) in [
            (
                format!(r#"{{"a":[{{"{marker}" : "1"}}]}}"#),
                r#"{"a":[{"_serde_json::private::RawValue" : "1"}]}"#,
            ),
            (
                r#"{"\u0024serde_json::private::Raw\u0056alue":1}"#.to_owned(),
                r#"{"\u005fserde_json::private::Raw\u0056alue":1}"#,
            ),
        ] {
            let renamed = rename_raw_value_keys(&text);
            assert_eq!(renamed, expected);
            assert_eq!(renamed.len(), text.len());
            assert!(serde_json::from_str::<Box<serde_json::value::RawValue>>(&renamed).is_ok());
        }
        // Only a key: as a value, as part of a longer key or cut short, it stays.
        for text in [
            format!(r#"{{"a":"{marker}"}}"#),
            format!(r#"["{marker}", ":"]"#),
            format!(r#"{{"{marker}s":1}}"#),
            format!(r#"{{"{marker}"#),
            r#"{"$":1,"\u00":2}"#.to_owned(),
        ] {
            assert!(
                matches!(rename_raw_value_keys(&text), Cow::Borrowed(_)),
                "{text}"
            );
        }
    }
}
