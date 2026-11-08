//! Run payloads and blob pointers (`docs/contracts/data-model.md`
//! section 8).
//!
//! Each payload field (`inputs`, `outputs`, `error`, `events`, `extra`,
//! `serialized`) is canonical JSON text. Up to 64 KiB it is stored inline;
//! above that the full text goes to the blob store and the run keeps a
//! preview (the first 8 KiB, cut on a character boundary) and a pointer.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::{ErrorCode, HasErrorCode};

/// Payloads larger than this (canonical JSON bytes) are offloaded.
pub const OFFLOAD_THRESHOLD_BYTES: usize = 65_536;
/// Size of the preview kept for an offloaded payload.
pub const OFFLOAD_PREVIEW_BYTES: usize = 8_192;
/// Number of characters of a payload kept for list queries.
pub const LIST_PREVIEW_CHARS: usize = 2_048;

/// A payload field of a run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PayloadField {
    /// The run's inputs (a JSON object).
    Inputs,
    /// The run's outputs (a JSON object).
    Outputs,
    /// The run's error (a JSON string).
    Error,
    /// The run's events (a JSON array).
    Events,
    /// LangSmith `extra` (a JSON object, `metadata` included).
    Extra,
    /// LangSmith `serialized` (llm and prompt runs).
    Serialized,
}

impl PayloadField {
    /// Every field.
    pub const ALL: [Self; 6] = [
        Self::Inputs,
        Self::Outputs,
        Self::Error,
        Self::Events,
        Self::Extra,
        Self::Serialized,
    ];

    /// The field name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Inputs => "inputs",
            Self::Outputs => "outputs",
            Self::Error => "error",
            Self::Events => "events",
            Self::Extra => "extra",
            Self::Serialized => "serialized",
        }
    }
}

impl fmt::Display for PayloadField {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A pointer to an offloaded payload:
/// `orrery-blob:v1:<size_bytes>:<blake3_hex>:<key>`.
///
/// `size_bytes` is the uncompressed canonical size, `blake3_hex` the BLAKE3
/// hash of the uncompressed bytes, `key` the blob key (relative, `/`
/// separated, never `:`).
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct BlobPointer {
    size_bytes: u64,
    blake3_hex: String,
    key: String,
}

/// A blob pointer that does not follow the format.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum BlobPointerError {
    /// Not `orrery-blob:v1:...` (another prefix or version).
    #[error("not an orrery-blob:v1 pointer")]
    UnknownFormat,
    /// The size is not a decimal number.
    #[error("invalid blob size")]
    InvalidSize,
    /// The hash is not 64 lowercase hex digits.
    #[error("invalid BLAKE3 hash")]
    InvalidHash,
    /// The key is empty, absolute, or contains `:`, `\`, control
    /// characters or empty, `.` or `..` segments.
    #[error("invalid blob key")]
    InvalidKey,
}

impl HasErrorCode for BlobPointerError {
    fn error_code(&self) -> ErrorCode {
        ErrorCode::Internal
    }
}

const POINTER_PREFIX: &str = "orrery-blob:v1:";

impl BlobPointer {
    /// A pointer to the blob `key` of `size_bytes` with BLAKE3 hash
    /// `blake3_hex`.
    pub fn new(
        size_bytes: u64,
        blake3_hex: impl Into<String>,
        key: impl Into<String>,
    ) -> Result<Self, BlobPointerError> {
        let blake3_hex = blake3_hex.into();
        let key = key.into();
        if blake3_hex.len() != 64
            || !blake3_hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(BlobPointerError::InvalidHash);
        }
        if !is_valid_key(&key) {
            return Err(BlobPointerError::InvalidKey);
        }
        Ok(Self {
            size_bytes,
            blake3_hex,
            key,
        })
    }

    /// Size of the uncompressed canonical text in bytes.
    pub const fn size_bytes(&self) -> u64 {
        self.size_bytes
    }

    /// BLAKE3 hash of the uncompressed bytes, as 64 lowercase hex digits.
    pub fn blake3_hex(&self) -> &str {
        &self.blake3_hex
    }

    /// The blob key.
    pub fn key(&self) -> &str {
        &self.key
    }
}

fn is_valid_key(key: &str) -> bool {
    !key.is_empty()
        && !key.starts_with('/')
        && !key.contains([':', '\\'])
        && !key.chars().any(char::is_control)
        && key
            .split('/')
            .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
}

impl FromStr for BlobPointer {
    type Err = BlobPointerError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let rest = s
            .strip_prefix(POINTER_PREFIX)
            .ok_or(BlobPointerError::UnknownFormat)?;
        let mut parts = rest.splitn(3, ':');
        let size = parts.next().ok_or(BlobPointerError::InvalidSize)?;
        let hash = parts.next().ok_or(BlobPointerError::InvalidHash)?;
        let key = parts.next().ok_or(BlobPointerError::InvalidKey)?;
        if size.is_empty() || !size.bytes().all(|b| b.is_ascii_digit()) {
            return Err(BlobPointerError::InvalidSize);
        }
        let size_bytes = size.parse().map_err(|_| BlobPointerError::InvalidSize)?;
        Self::new(size_bytes, hash, key)
    }
}

impl fmt::Display for BlobPointer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{POINTER_PREFIX}{}:{}:{}",
            self.size_bytes, self.blake3_hex, self.key
        )
    }
}

impl fmt::Debug for BlobPointer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "BlobPointer({self})")
    }
}

impl Serialize for BlobPointer {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for BlobPointer {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = <std::borrow::Cow<'de, str>>::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

/// The stored form of one payload field.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Payload {
    /// The full canonical JSON text when inline; the preview (not valid
    /// JSON in general) when offloaded.
    pub text: String,
    /// The pointer to the full text when offloaded.
    pub pointer: Option<BlobPointer>,
}

impl Payload {
    /// An inline payload: the full canonical JSON text.
    pub fn inline(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            pointer: None,
        }
    }

    /// An offloaded payload: a preview and the pointer to the full text.
    pub fn offloaded(preview: impl Into<String>, pointer: BlobPointer) -> Self {
        Self {
            text: preview.into(),
            pointer: Some(pointer),
        }
    }

    /// Whether the full text lives in the blob store.
    pub const fn is_offloaded(&self) -> bool {
        self.pointer.is_some()
    }

    /// Whether canonical JSON text of `len` bytes must be offloaded.
    pub const fn must_offload(len: usize) -> bool {
        len > OFFLOAD_THRESHOLD_BYTES
    }
}

/// The longest prefix of `text` of at most `max_bytes` bytes that ends on a
/// character boundary.
pub fn truncate_utf8(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.get(..end).unwrap_or(text)
}

/// The first `max_chars` characters (Unicode code points) of `text`, as
/// ClickHouse `substringUTF8(text, 1, max_chars)` returns them.
pub fn truncate_chars(text: &str, max_chars: usize) -> &str {
    match text.char_indices().nth(max_chars) {
        Some((end, _)) => text.get(..end).unwrap_or(text),
        None => text,
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    const HASH: &str = "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262";

    #[test]
    fn pointers_round_trip() {
        let key =
            "payloads/0190f3a0-0000-7000-8000-000000000001/2026/10/27/run/event/inputs.json.zst";
        let text = format!("orrery-blob:v1:70000:{HASH}:{key}");
        let pointer: BlobPointer = text.parse().unwrap();
        assert_eq!(pointer.size_bytes(), 70_000);
        assert_eq!(pointer.blake3_hex(), HASH);
        assert_eq!(pointer.key(), key);
        assert_eq!(pointer.to_string(), text);
        let json = serde_json::to_string(&pointer).unwrap();
        assert_eq!(serde_json::from_str::<BlobPointer>(&json).unwrap(), pointer);
    }

    #[test]
    fn invalid_pointers_are_rejected() {
        let cases = [
            ("orrery-blob:v2:1:{HASH}:k", BlobPointerError::UnknownFormat),
            ("s3://bucket/key", BlobPointerError::UnknownFormat),
            ("orrery-blob:v1::{HASH}:k", BlobPointerError::InvalidSize),
            ("orrery-blob:v1:-1:{HASH}:k", BlobPointerError::InvalidSize),
            (
                "orrery-blob:v1:99999999999999999999:{HASH}:k",
                BlobPointerError::InvalidSize,
            ),
            ("orrery-blob:v1:1", BlobPointerError::InvalidHash),
            ("orrery-blob:v1:1:ABC:k", BlobPointerError::InvalidHash),
            ("orrery-blob:v1:1:{HASH}", BlobPointerError::InvalidKey),
            ("orrery-blob:v1:1:{HASH}:", BlobPointerError::InvalidKey),
            (
                "orrery-blob:v1:1:{HASH}:/etc/passwd",
                BlobPointerError::InvalidKey,
            ),
            (
                "orrery-blob:v1:1:{HASH}:a/../b",
                BlobPointerError::InvalidKey,
            ),
            ("orrery-blob:v1:1:{HASH}:a//b", BlobPointerError::InvalidKey),
            ("orrery-blob:v1:1:{HASH}:a:b", BlobPointerError::InvalidKey),
            ("orrery-blob:v1:1:{HASH}:a\\b", BlobPointerError::InvalidKey),
            ("orrery-blob:v1:1:{HASH}:a\nb", BlobPointerError::InvalidKey),
        ];
        for (text, expected) in cases {
            let text = text.replace("{HASH}", HASH);
            assert_eq!(text.parse::<BlobPointer>(), Err(expected), "{text}");
        }
    }

    #[test]
    fn payloads_know_whether_they_are_offloaded() {
        assert!(!Payload::inline("{}").is_offloaded());
        let pointer = BlobPointer::new(1, HASH, "k").unwrap();
        assert!(Payload::offloaded("{\"a\":", pointer).is_offloaded());
        assert!(!Payload::must_offload(OFFLOAD_THRESHOLD_BYTES));
        assert!(Payload::must_offload(OFFLOAD_THRESHOLD_BYTES + 1));
        assert_eq!(PayloadField::Serialized.to_string(), "serialized");
        assert_eq!(
            serde_json::to_string(&PayloadField::Inputs).unwrap(),
            "\"inputs\""
        );
    }

    #[test]
    fn truncation_respects_characters() {
        assert_eq!(truncate_utf8("héllo", 2), "h");
        assert_eq!(truncate_utf8("héllo", 3), "hé");
        assert_eq!(truncate_utf8("héllo", 100), "héllo");
        assert_eq!(truncate_chars("héllo", 2), "hé");
        assert_eq!(truncate_chars("héllo", 5), "héllo");
        assert_eq!(truncate_chars("", 3), "");
    }

    proptest! {
        #[test]
        fn truncations_are_prefixes_within_bounds(text in "\\PC{0,64}", n in 0_usize..80) {
            let bytes = truncate_utf8(&text, n);
            prop_assert!(bytes.len() <= n);
            prop_assert!(text.starts_with(bytes));
            let chars = truncate_chars(&text, n);
            prop_assert_eq!(chars.chars().count(), text.chars().count().min(n));
            prop_assert!(text.starts_with(chars));
        }
    }

    #[test]
    fn a_pointers_size_is_digits_only() {
        // Parsing the number alone would accept the plus sign.
        let text = format!("orrery-blob:v1:+1:{HASH}:k");
        assert_eq!(
            text.parse::<BlobPointer>(),
            Err(BlobPointerError::InvalidSize)
        );
    }

    #[test]
    fn a_pointers_debug_form_is_its_text() {
        let pointer = BlobPointer::new(7, HASH, "a/b").unwrap();
        assert_eq!(
            format!("{pointer:?}"),
            format!("BlobPointer(orrery-blob:v1:7:{HASH}:a/b)")
        );
    }
}
