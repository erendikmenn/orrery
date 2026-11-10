//! What a request's body decodes into, counted before it is decoded
//! (`docs/architecture.md` section 5.1, bounded memory).
//!
//! The memory budget ([`crate::budget`]) holds a request's bytes: its raw
//! body and its decoded body. What decoding builds is not proportional to
//! those bytes: a 3-byte `{}` operation or a 2-byte empty OTLP span
//! becomes a candidate, a placement and a run event of about a kilobyte
//! each, a 2-byte `0,` becomes a 32-byte JSON value, and an 8-byte
//! `{"a":0},` becomes a map of about 640 bytes. So before a body is decoded,
//! its [`Shape`] is counted without building anything: its operations
//! (LangSmith runs, OTLP spans), its other values (JSON values, protobuf
//! messages) and its JSON objects. A request may hold at most
//! `ORRERY_INGEST_MAX_OPERATIONS` operations (413 beyond), and it
//! reserves [`OPERATION_BYTES`] per operation and a fixed amount per
//! value and object on top of its bytes before decoding, so the budget
//! bounds what it builds, not only what it read.

use std::borrow::Cow;
use std::fmt;

use serde::de::{self, DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor};

/// Memory one operation occupies while its request is decoded, placed
/// and committed, besides its payload bytes: at most two of its decoded
/// operation, its placement and its run event exist at once (the
/// structures are about a kilobyte each), plus its entries in the
/// request's lookup maps. Tests next to those structures check that the
/// charge covers them.
pub const OPERATION_BYTES: usize = 3 * 1024;

/// Memory a JSON value occupies once parsed, besides its text: its
/// `serde_json::Value` (32 bytes) in an array, or an entry of an object's
/// map with its key, with the slack of growing collections.
pub const JSON_VALUE_BYTES: usize = 128;

/// Memory a JSON object occupies once parsed, besides its entries: the node
/// of its `serde_json::Map`, a `BTreeMap` that allocates room for eleven
/// entries at its first one (632 bytes), so an object of one entry takes
/// the same as one of eleven. An object with more entries splits into more
/// nodes, which [`JSON_VALUE_BYTES`] of its entries cover.
pub const JSON_OBJECT_BYTES: usize = 640;

/// Memory an OTLP/JSON value may take once parsed and converted: the JSON
/// value, and its share of the protobuf message and normalized attribute
/// it becomes.
pub const OTLP_JSON_VALUE_BYTES: usize = 256;

/// Memory an OTLP protobuf message other than a span takes once decoded
/// and normalized (a key-value pair, a value, an event, a link: its
/// struct, and the entry it becomes in the normalized attributes).
pub const OTLP_MESSAGE_BYTES: usize = 256;

/// Copies of its text that decoding a LangSmith JSON body takes at once: the
/// decoded text, then the JSON tree's strings and the canonical text of the
/// payloads, two copies each, because a buffer that grows doubles. Measured
/// with a counting allocator, on a text just past a power of two.
pub const LANGSMITH_JSON_TEXT_COPIES: usize = 5;

/// Copies of its text that decoding an OTLP/JSON body takes at once: the
/// decoded text, its JSON tree, the messages made from it and the normalized
/// events (measured like [`LANGSMITH_JSON_TEXT_COPIES`]).
pub const OTLP_JSON_TEXT_COPIES: usize = 8;

/// Copies of its text that decoding a protobuf OTLP body takes at once: the
/// messages slice the text, but the normalized events hold payloads and raw
/// attributes (measured like [`LANGSMITH_JSON_TEXT_COPIES`]).
pub const PROTOBUF_TEXT_COPIES: usize = 8;

/// What a stored attachment holds until its request ends, besides its name
/// and content type: its [`orrery_core::run::Attachment`] (four strings and a
/// size, 104 bytes), the 64 digits of its hash, its blob key and its entry
/// among the attachments, with the slack of a growing collection, plus the
/// framing of its part that the multipart parser's buffer keeps while it
/// reads on.
pub const ATTACHMENT_BYTES: usize = 768;

/// Copies of an attachment's name held at once: the name kept in its
/// [`orrery_core::run::Attachment`], and the two that a part's header takes
/// in the parser's buffer, which grows by doubling while it holds the headers
/// of the parts already read. Measured with a counting allocator.
pub const ATTACHMENT_NAME_COPIES: usize = 3;

/// What one stored attachment holds until its request ends. Its bytes are
/// not held, they stream to the blob store, but its name is, and a body of
/// many parts with long names holds more than its parts' fixed cost.
pub const fn attachment_bytes(name: usize, content_type: usize) -> usize {
    ATTACHMENT_BYTES
        .saturating_add(name.saturating_mul(ATTACHMENT_NAME_COPIES))
        .saturating_add(content_type)
}

/// What a body decodes into.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Shape {
    /// Operations: LangSmith runs (and feedback entries), OTLP spans.
    pub operations: usize,
    /// Other values: JSON values, or protobuf messages other than spans.
    pub values: usize,
    /// JSON objects, which are also values: each takes
    /// [`JSON_OBJECT_BYTES`] on top of what a value takes.
    pub objects: usize,
}

impl Shape {
    /// The memory the decoded body takes besides its bytes, when a value
    /// takes `value_bytes`.
    pub const fn memory(self, value_bytes: usize) -> usize {
        self.operations
            .saturating_mul(OPERATION_BYTES)
            .saturating_add(self.values.saturating_mul(value_bytes))
            .saturating_add(self.objects.saturating_mul(JSON_OBJECT_BYTES))
    }
}

/// The length of `bytes` as text ([`crate::json::repair`],
/// [`crate::otlp::proto::text`]), counted without building it: every invalid
/// UTF-8 sequence becomes a three-byte U+FFFD, so a body of invalid bytes is
/// three times its size before anything else is built.
pub fn repaired_bytes(bytes: &[u8]) -> usize {
    bytes
        .utf8_chunks()
        .map(|chunk| {
            let replacement = if chunk.invalid().is_empty() { 0 } else { 3 };
            chunk.valid().len().saturating_add(replacement)
        })
        .fold(0, usize::saturating_add)
}

/// Bytes a decoded body of `text` bytes takes while it is decoded and
/// normalized, on top of the raw body, when that takes `copies` of its text.
/// Capped at twice the decoded limit, which the memory budget always holds
/// on top of the largest body (configuration invariant), so a request within
/// the limits is never refused for its estimate; at least the two copies
/// already reserved while decoding.
pub const fn decoding_bytes(text: usize, copies: usize, max_decoded: usize) -> usize {
    let estimate = text.saturating_mul(copies);
    let cap = max_decoded.saturating_mul(2);
    let capped = if estimate < cap { estimate } else { cap };
    let floor = text.saturating_mul(2);
    if capped > floor { capped } else { floor }
}

/// The JSON text a multipart request's parts held so far: each part's share
/// of [`decoding_bytes`] is what is left of the request's copies once the
/// parts before it are counted, so the cap applies to the request and not to
/// each part.
#[derive(Clone, Copy, Debug)]
pub struct JsonText {
    /// Its bytes, as lenient JSON reads them.
    bytes: usize,
    /// The most bytes the body may decode to, which caps the copies.
    max_decoded: usize,
}

impl JsonText {
    /// No text yet, for a body of at most `max_decoded` bytes.
    pub const fn new(max_decoded: usize) -> Self {
        Self {
            bytes: 0,
            max_decoded,
        }
    }

    const fn decoding(self) -> usize {
        decoding_bytes(self.bytes, LANGSMITH_JSON_TEXT_COPIES, self.max_decoded)
    }

    /// Counts a part read in full, of which twice its bytes are already
    /// charged: the rest of what decoding it takes, and its values.
    pub fn add(&mut self, part: &[u8]) -> usize {
        let before = self.decoding();
        self.bytes = self.bytes.saturating_add(repaired_bytes(part));
        let share = self.decoding().saturating_sub(before);
        share
            .saturating_sub(part.len().saturating_mul(2))
            .saturating_add(json_shape(part).memory(JSON_VALUE_BYTES))
    }
}

/// An upper bound on the JSON values and objects in `text`, with no
/// operations: every value but the first of an array or object follows a
/// comma, every array or object starts with a bracket. Brackets and commas
/// inside strings do not count. Linear, without allocating.
pub fn json_shape(text: &[u8]) -> Shape {
    let mut values: usize = 0;
    let mut objects: usize = 0;
    let mut in_string = false;
    let mut escaped = false;
    let mut any = false;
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
            b'"' => {
                in_string = true;
                any = true;
            }
            b'{' => {
                values = values.saturating_add(1);
                objects = objects.saturating_add(1);
            }
            b'[' | b',' => values = values.saturating_add(1),
            b' ' | b'\t' | b'\n' | b'\r' | b']' | b'}' | b':' => {}
            _ => any = true,
        }
    }
    Shape {
        operations: 0,
        values: values.saturating_add(usize::from(any || values > 0)),
        objects,
    }
}

/// The number of elements of the arrays found along `path` in the JSON
/// text: `path[0]` names the keys of the top-level object whose values
/// are arrays; with more levels, each element of those arrays is an
/// object whose `path[1]` keys name the next arrays, and so on; the
/// elements of the last arrays are counted (`[["post", "patch"]]` counts
/// a batch's operations). Values of other keys and types are skipped
/// without being built, and so are the elements counted. Text that is not
/// JSON counts what was found before the error.
pub fn json_array_elements(text: &str, path: &[&[&str]]) -> usize {
    let mut count = 0;
    let mut deserializer = serde_json::Deserializer::from_str(text);
    // Skipping values needs no recursion (serde_json skips iteratively);
    // the path itself is a few levels deep.
    let _ = Level {
        path,
        count: &mut count,
    }
    .deserialize(&mut deserializer);
    count
}

/// The top-level object of a [`json_array_elements`] path.
struct Level<'p, 'c> {
    path: &'p [&'p [&'p str]],
    count: &'c mut usize,
}

impl<'de> DeserializeSeed<'de> for Level<'_, '_> {
    type Value = ();

    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_any(self)
    }
}

/// Scalars and arrays where an object was expected are skipped.
macro_rules! skip_scalars {
    () => {
        fn visit_bool<E: de::Error>(self, _: bool) -> Result<(), E> {
            Ok(())
        }
        fn visit_i64<E: de::Error>(self, _: i64) -> Result<(), E> {
            Ok(())
        }
        fn visit_u64<E: de::Error>(self, _: u64) -> Result<(), E> {
            Ok(())
        }
        fn visit_f64<E: de::Error>(self, _: f64) -> Result<(), E> {
            Ok(())
        }
        fn visit_str<E: de::Error>(self, _: &str) -> Result<(), E> {
            Ok(())
        }
        fn visit_unit<E: de::Error>(self) -> Result<(), E> {
            Ok(())
        }
        fn visit_none<E: de::Error>(self) -> Result<(), E> {
            Ok(())
        }
    };
}

impl<'de> Visitor<'de> for Level<'_, '_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON object")
    }

    skip_scalars!();

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(())
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let Some((keys, rest)) = self.path.split_first() else {
            while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
            return Ok(());
        };
        while let Some(key) = map.next_key::<Cow<'de, str>>()? {
            if keys.contains(&key.as_ref()) {
                map.next_value_seed(Elements {
                    rest,
                    count: self.count,
                })?;
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(())
    }
}

/// An array along a [`json_array_elements`] path: its elements are
/// counted (last level) or are the objects of the next level.
struct Elements<'p, 'c> {
    rest: &'p [&'p [&'p str]],
    count: &'c mut usize,
}

impl<'de> DeserializeSeed<'de> for Elements<'_, '_> {
    type Value = ();

    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Elements<'_, '_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON array")
    }

    skip_scalars!();

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
        Ok(())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        match self.rest.split_first() {
            None => {
                while seq.next_element::<IgnoredAny>()?.is_some() {
                    *self.count = self.count.saturating_add(1);
                }
            }
            Some((keys, rest)) => {
                let path = PathLevel { keys, rest };
                while seq
                    .next_element_seed(ObjectLevel {
                        path: &path,
                        count: self.count,
                    })?
                    .is_some()
                {}
            }
        }
        Ok(())
    }
}

/// The keys of one level and the levels below it.
struct PathLevel<'p> {
    keys: &'p [&'p str],
    rest: &'p [&'p [&'p str]],
}

/// An element that is an object of a middle level.
struct ObjectLevel<'a, 'p, 'c> {
    path: &'a PathLevel<'p>,
    count: &'c mut usize,
}

impl<'de> DeserializeSeed<'de> for ObjectLevel<'_, '_, '_> {
    type Value = ();

    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for ObjectLevel<'_, '_, '_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON object")
    }

    skip_scalars!();

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(())
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while let Some(key) = map.next_key::<Cow<'de, str>>()? {
            if self.path.keys.contains(&key.as_ref()) {
                map.next_value_seed(Elements {
                    rest: self.path.rest,
                    count: self.count,
                })?;
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repaired_bytes_counts_the_text_lenient_json_reads() {
        for bytes in [
            &b""[..],
            b"plain",
            "é€😀".as_bytes(),
            b"\xff",
            b"\xff\xff\xff",
            b"a\xf0\x9f\x98b",
            b"\xe2\x82",
        ] {
            let text = String::from_utf8_lossy(bytes);
            assert_eq!(repaired_bytes(bytes), text.len(), "{bytes:?}");
        }
        assert_eq!(repaired_bytes(&[0xff; 1_000]), 3_000);
    }

    #[test]
    fn decoding_bytes_are_capped_at_twice_the_limit_and_floored_at_two_copies() {
        assert_eq!(decoding_bytes(10, 5, 1_000), 50);
        assert_eq!(decoding_bytes(1_000, 5, 1_000), 2_000);
        // A text past the decoded limit (repaired text can be) keeps its
        // two copies.
        assert_eq!(decoding_bytes(3_000, 5, 1_000), 6_000);
        assert_eq!(decoding_bytes(usize::MAX, 5, 1_000), usize::MAX);
    }

    #[test]
    fn json_text_charges_what_is_left_of_the_copies() {
        let mut text = JsonText::new(1_000);
        // Five copies of three bytes, two of them already charged; one value.
        assert_eq!(text.add(b"123"), 9 + JSON_VALUE_BYTES);
        // An invalid byte is a three-byte character.
        assert_eq!(text.add(b"\xff"), 15 - 2 + JSON_VALUE_BYTES);
        // Past the cap of twice the decoded limit only the bytes count.
        let mut text = JsonText::new(100);
        assert_eq!(text.add(&[b'1'; 40]), 200 - 80 + JSON_VALUE_BYTES);
        assert_eq!(text.add(&[b'1'; 40]), JSON_VALUE_BYTES);
    }

    #[test]
    fn attachments_hold_their_names() {
        assert_eq!(
            attachment_bytes(1_000, 20),
            ATTACHMENT_BYTES + 3 * 1_000 + 20
        );
        assert_eq!(attachment_bytes(usize::MAX, 0), usize::MAX);
    }

    #[test]
    fn json_values_bound_what_parses() {
        let json_values = |text: &[u8]| json_shape(text).values;
        assert_eq!(json_values(b""), 0);
        assert_eq!(json_values(b"  "), 0);
        assert_eq!(json_values(b"1"), 1);
        assert_eq!(json_values(b"\"a,[{\""), 1);
        assert_eq!(json_values(b"[]"), 2);
        assert_eq!(json_values(b"[0,0,0]"), 4);
        assert_eq!(json_values(br#"{"a": [1, 2], "b": "x,y"}"#), 5);
        assert_eq!(json_values(br#"["\"", ","]"#), 3);
        // Never fewer than the values a parse builds.
        for text in [
            r#"{"post": [{}, {}, {"a": [1, {"b": null}]}]}"#,
            "[[[]], [], {}]",
            r#"{"k": "\\", "l": [true, false]}"#,
        ] {
            let value: serde_json::Value = serde_json::from_str(text).unwrap();
            assert!(json_values(text.as_bytes()) >= values_in(&value), "{text}");
        }
    }

    #[test]
    fn json_objects_are_counted_outside_strings() {
        let json_objects = |text: &[u8]| json_shape(text).objects;
        assert_eq!(json_objects(b""), 0);
        assert_eq!(json_objects(b"[0,[1]]"), 0);
        assert_eq!(json_objects(b"\"{{{\""), 0);
        assert_eq!(json_objects(br#"["\"{", "{"]"#), 0);
        assert_eq!(json_objects(br#"{"a": {"b": [{}, {"c": 0}]}}"#), 4);
        assert_eq!(json_shape(b"{}").operations, 0);
    }

    fn values_in(value: &serde_json::Value) -> usize {
        1 + match value {
            serde_json::Value::Array(items) => items.iter().map(values_in).sum(),
            serde_json::Value::Object(map) => map.values().map(values_in).sum(),
            _ => 0,
        }
    }

    #[test]
    fn array_elements_are_counted_along_a_path() {
        let batch = r#"{"post": [{}, 1, {"post": [1, 2]}], "patch": [{}], "other": [1, 2, 3]}"#;
        assert_eq!(json_array_elements(batch, &[&["post", "patch"]]), 4);
        assert_eq!(json_array_elements(r#"{"post": null}"#, &[&["post"]]), 0);
        assert_eq!(
            json_array_elements(r#"{"post": {"a": 1}}"#, &[&["post"]]),
            0
        );
        assert_eq!(json_array_elements("[1, 2]", &[&["post"]]), 0);
        let otlp = r#"{"resourceSpans": [
            {"scopeSpans": [{"spans": [{}, {}]}, {"spans": [{"name": "x"}]}]},
            {"resource": {}, "scope_spans": [{"spans": [{}], "scope": {}}]},
            5, {"scopeSpans": [3, {"spans": 4}]}
        ], "resource_spans": [{"scopeSpans": [{"spans": [{}]}]}]}"#;
        let path: &[&[&str]] = &[
            &["resourceSpans", "resource_spans"],
            &["scopeSpans", "scope_spans"],
            &["spans"],
        ];
        assert_eq!(json_array_elements(otlp, path), 5);
        // Text that is not JSON counts what came before the error.
        assert_eq!(
            json_array_elements(r#"{"post": [{}, {}, nope"#, &[&["post"]]),
            2
        );
        assert_eq!(json_array_elements("", &[&["post"]]), 0);
    }

    #[test]
    fn counting_skips_deep_values_without_recursing() {
        let deep = format!(
            r#"{{"post": [{}{}, {{}}]}}"#,
            "[".repeat(100_000),
            "]".repeat(100_000)
        );
        assert_eq!(json_array_elements(&deep, &[&["post"]]), 2);
    }

    #[test]
    fn memory_saturates() {
        let shape = Shape {
            operations: usize::MAX,
            values: 1,
            objects: 1,
        };
        assert_eq!(shape.memory(JSON_VALUE_BYTES), usize::MAX);
        assert_eq!(
            Shape {
                operations: 2,
                values: 3,
                objects: 4,
            }
            .memory(10),
            2 * OPERATION_BYTES + 30 + 4 * JSON_OBJECT_BYTES
        );
    }

    #[test]
    fn a_value_of_the_wrong_kind_along_a_path_is_skipped_whole() {
        // An object where the array of a counted key belongs: skipped, and
        // the next key is still counted.
        assert_eq!(
            json_array_elements(
                r#"{"post":{"a":[1],"b":2},"patch":[1,2]}"#,
                &[&["post", "patch"]]
            ),
            2
        );
        // An array where an object of a middle level belongs: likewise.
        assert_eq!(
            json_array_elements(r#"{"a":[[1,2],{"b":[1,2,3]}],"c":0}"#, &[&["a"], &["b"]]),
            3
        );
    }
}
