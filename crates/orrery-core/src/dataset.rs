//! Datasets and examples (`docs/contracts/data-model.md` section 11): the
//! values every write path checks the same way, whichever API it serves.
//!
//! - A dataset has a [`DataType`] and a name; a version can be tagged
//!   ([`check_tag`]; [`LATEST_TAG`] is implicit).
//! - An example belongs to one or more splits ([`normalize_splits`]),
//!   [`DEFAULT_SPLIT`] when it names none, and carries named attachments
//!   ([`check_attachment_name`]).
//! - Reads select a version by number, time or tag ([`VersionRef`]).

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::error::ValidationError;
use crate::time::Timestamp;

/// The split of an example that names none; a write may also name it.
pub const DEFAULT_SPLIT: &str = "base";
/// The longest split name.
pub const MAX_SPLIT_BYTES: usize = 256;
/// The most splits one example may belong to.
pub const MAX_SPLITS: usize = 64;
/// The longest attachment name.
pub const MAX_ATTACHMENT_NAME_BYTES: usize = 1_024;
/// The longest version tag.
pub const MAX_TAG_BYTES: usize = 256;
/// The implicit tag of a dataset's newest version; it cannot be set.
pub const LATEST_TAG: &str = "latest";

/// What a dataset's examples hold (LangSmith's `data_type`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DataType {
    /// Any key-value inputs and outputs.
    #[default]
    Kv,
    /// A prompt in, a completion out.
    Llm,
    /// Chat messages in, a message out.
    Chat,
}

impl DataType {
    /// The stored and wire name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Kv => "kv",
            Self::Llm => "llm",
            Self::Chat => "chat",
        }
    }

    /// The data type named `name`, if any.
    pub fn parse(name: &str) -> Option<Self> {
        [Self::Kv, Self::Llm, Self::Chat]
            .into_iter()
            .find(|kind| kind.as_str() == name)
    }
}

impl fmt::Display for DataType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Whether `text` holds a control character (NUL included), which names
/// and tags may not.
fn has_control(text: &str) -> bool {
    text.chars().any(char::is_control)
}

/// An example's splits: each 1 to [`MAX_SPLIT_BYTES`] bytes without
/// control characters, at most [`MAX_SPLITS`] of them, duplicates dropped
/// (the first occurrence keeps its place, so a list reads back in the
/// order it was given). No split at all is [`DEFAULT_SPLIT`].
pub fn normalize_splits(
    field: &str,
    splits: impl IntoIterator<Item = String>,
) -> Result<Vec<String>, ValidationError> {
    let mut out: Vec<String> = Vec::new();
    for split in splits {
        if split.is_empty() || split.len() > MAX_SPLIT_BYTES || has_control(&split) {
            return Err(ValidationError::new(
                field,
                format!(
                    "a split name must be 1 to {MAX_SPLIT_BYTES} bytes without control characters"
                ),
            ));
        }
        if !out.contains(&split) {
            if out.len() == MAX_SPLITS {
                return Err(ValidationError::new(
                    field,
                    format!("an example belongs to at most {MAX_SPLITS} splits"),
                ));
            }
            out.push(split);
        }
    }
    if out.is_empty() {
        out.push(DEFAULT_SPLIT.to_owned());
    }
    Ok(out)
}

/// The most attachments one example may have.
pub const MAX_ATTACHMENTS_PER_EXAMPLE: usize = 100;
/// The most attachments one write may upload (each is one blob write).
pub const MAX_ATTACHMENTS_PER_WRITE: usize = 1_000;

/// Checks an attachment name: 1 to [`MAX_ATTACHMENT_NAME_BYTES`] bytes
/// without control characters (periods are allowed: an example
/// attachment's part name `{id}.attachment.{name}` is read up to the
/// second period only).
pub fn check_attachment_name(field: &str, name: &str) -> Result<(), ValidationError> {
    if name.is_empty() || name.len() > MAX_ATTACHMENT_NAME_BYTES || has_control(name) {
        return Err(ValidationError::new(
            field,
            format!(
                "an attachment name must be 1 to {MAX_ATTACHMENT_NAME_BYTES} bytes without control characters"
            ),
        ));
    }
    Ok(())
}

/// Checks a version tag: 1 to [`MAX_TAG_BYTES`] bytes without control
/// characters, and not [`LATEST_TAG`], which always means the newest
/// version.
pub fn check_tag(field: &str, tag: &str) -> Result<(), ValidationError> {
    if tag.is_empty() || tag.len() > MAX_TAG_BYTES || has_control(tag) {
        return Err(ValidationError::new(
            field,
            format!("a tag must be 1 to {MAX_TAG_BYTES} bytes without control characters"),
        ));
    }
    if tag == LATEST_TAG {
        return Err(ValidationError::new(
            field,
            "`latest` always names the newest version and cannot be set",
        ));
    }
    Ok(())
}

/// The dataset version a read is made at.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum VersionRef {
    /// The newest version.
    #[default]
    Latest,
    /// Version number `n` (at least 1).
    Number(i64),
    /// The newest version created at or before this time.
    AsOf(Timestamp),
    /// The version this tag points at ([`LATEST_TAG`] is
    /// [`VersionRef::Latest`]).
    Tag(String),
}

impl VersionRef {
    /// LangSmith's `as_of`: a timestamp (RFC 3339, also with a space
    /// between date and time, as Python's `str(datetime)` writes it), or
    /// else a tag.
    pub fn parse_as_of(text: &str) -> Self {
        let text = text.trim();
        if text == LATEST_TAG {
            return Self::Latest;
        }
        match parse_time(text) {
            Some(at) => Self::AsOf(at),
            None => Self::Tag(text.to_owned()),
        }
    }
}

/// A timestamp in RFC 3339, or with a space instead of the `T` between
/// date and time.
pub fn parse_time(text: &str) -> Option<Timestamp> {
    let text = text.trim();
    if let Ok(at) = Timestamp::parse(text) {
        return Some(at);
    }
    // `2026-10-28 12:34:56.123456+00:00`: the date is ten bytes.
    let (date, rest) = (text.get(..10)?, text.get(10..)?);
    let time = rest.strip_prefix(' ')?;
    Timestamp::parse(&format!("{date}T{time}")).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn data_types_round_trip() {
        for kind in [DataType::Kv, DataType::Llm, DataType::Chat] {
            assert_eq!(DataType::parse(kind.as_str()), Some(kind));
            assert_eq!(
                serde_json::to_value(kind).unwrap(),
                serde_json::json!(kind.as_str())
            );
        }
        assert_eq!(DataType::parse("other"), None);
        assert_eq!(DataType::default(), DataType::Kv);
    }

    #[test]
    fn splits_keep_their_order_without_duplicates() {
        assert_eq!(
            normalize_splits("split", strings(&["train", "test", "train"])).unwrap(),
            ["train", "test"]
        );
        assert_eq!(normalize_splits("split", Vec::new()).unwrap(), ["base"]);
        // `base` is an ordinary name, alone or with others.
        assert_eq!(
            normalize_splits("split", strings(&["base"])).unwrap(),
            ["base"]
        );
        assert_eq!(
            normalize_splits("split", strings(&["train", "base"])).unwrap(),
            ["train", "base"]
        );
        for bad in [
            vec![String::new()],
            strings(&["a\0b"]),
            vec!["x".repeat(257)],
        ] {
            let err = normalize_splits("split", bad).unwrap_err();
            assert_eq!(err.field, "split");
        }
        let many: Vec<String> = (0..=MAX_SPLITS).map(|i| format!("s{i}")).collect();
        assert!(normalize_splits("split", many).is_err());
        let repeated = std::iter::repeat_n("same".to_owned(), 1_000);
        assert_eq!(normalize_splits("split", repeated).unwrap(), ["same"]);
    }

    #[test]
    fn names_and_tags_are_checked() {
        assert!(check_attachment_name("a", "report.final.pdf").is_ok());
        for bad in ["", "a\nb", &"x".repeat(1_025)] {
            assert!(check_attachment_name("a", bad).is_err(), "{bad:?}");
        }
        assert!(check_tag("tag", "prod").is_ok());
        for bad in ["", "latest", "a\u{0}", &"t".repeat(257)] {
            assert!(check_tag("tag", bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn as_of_is_a_time_or_a_tag() {
        let at = Timestamp::parse("2026-10-28T12:34:56.123456Z").unwrap();
        assert_eq!(
            VersionRef::parse_as_of("2026-10-28T12:34:56.123456Z"),
            VersionRef::AsOf(at)
        );
        assert_eq!(
            VersionRef::parse_as_of("2026-10-28 12:34:56.123456+00:00"),
            VersionRef::AsOf(at)
        );
        assert_eq!(
            VersionRef::parse_as_of("2026-10-28T14:34:56.123456+02:00"),
            VersionRef::AsOf(at)
        );
        assert_eq!(VersionRef::parse_as_of("latest"), VersionRef::Latest);
        assert_eq!(
            VersionRef::parse_as_of("prod"),
            VersionRef::Tag("prod".to_owned())
        );
        assert_eq!(parse_time("2026-10-28 x"), None);
        assert_eq!(parse_time("é"), None);
    }

    #[test]
    fn splits_names_and_tags_stop_exactly_at_their_limits() {
        assert_eq!(
            normalize_splits("split", vec!["s".repeat(MAX_SPLIT_BYTES)])
                .unwrap()
                .len(),
            1
        );
        assert!(normalize_splits("split", vec!["s".repeat(MAX_SPLIT_BYTES + 1)]).is_err());
        assert!(check_attachment_name("name", &"a".repeat(MAX_ATTACHMENT_NAME_BYTES)).is_ok());
        assert!(check_attachment_name("name", &"a".repeat(MAX_ATTACHMENT_NAME_BYTES + 1)).is_err());
        assert!(check_tag("tag", &"t".repeat(MAX_TAG_BYTES)).is_ok());
        assert!(check_tag("tag", &"t".repeat(MAX_TAG_BYTES + 1)).is_err());
        assert_eq!(DataType::Llm.to_string(), DataType::Llm.as_str());
    }
}
