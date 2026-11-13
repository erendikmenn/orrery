//! Cursor pagination (`api/openapi.yaml`, "Pagination").
//!
//! List endpoints return a page of items and an opaque `next_cursor`, which
//! is `null` on the last page. Cursors are produced and interpreted by the
//! storage engine; callers pass them back unchanged.
//!
//! Every cursor is versioned (ADR 0038): it begins with a kind, letters
//! naming the list and digits its version (`runs2`, `fb1`, `m1`). A version
//! changes whenever what a cursor's position means changes. A server reads
//! the versions it knows, and refuses a cursor of the same list with a
//! higher version with `cursor_version_unsupported` (400), so a client
//! handed a cursor by a newer server during a rolling upgrade knows to
//! restart from the first page; anything else that does not parse stays
//! an invalid cursor.

use serde::{Deserialize, Serialize};

use crate::error::ValidationError;

/// The default page size.
pub const DEFAULT_PAGE_SIZE: u32 = 50;
/// The largest page size.
pub const MAX_PAGE_SIZE: u32 = 200;
/// The longest cursor accepted from a client.
pub const MAX_CURSOR_LEN: usize = 4_096;

/// One page of a list.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Page<T> {
    /// The items of this page, in the list's order.
    pub items: Vec<T>,
    /// The cursor of the next page; `None` on the last page.
    pub next_cursor: Option<String>,
}

impl<T> Page<T> {
    /// The last page with `items`.
    pub fn last(items: Vec<T>) -> Self {
        Self {
            items,
            next_cursor: None,
        }
    }
}

impl<T> Default for Page<T> {
    fn default() -> Self {
        Self::last(Vec::new())
    }
}

/// Checks a requested page size: 1 to [`MAX_PAGE_SIZE`].
pub fn validate_limit(limit: u32) -> Result<u32, ValidationError> {
    if (1..=MAX_PAGE_SIZE).contains(&limit) {
        Ok(limit)
    } else {
        Err(ValidationError::new(
            "limit",
            format!("must be between 1 and {MAX_PAGE_SIZE}"),
        ))
    }
}

/// Checks a client cursor's length (its content is checked by the engine
/// that issued it).
pub fn validate_cursor(cursor: Option<&str>) -> Result<(), ValidationError> {
    match cursor {
        Some(cursor) if cursor.is_empty() || cursor.len() > MAX_CURSOR_LEN => {
            Err(ValidationError::new("cursor", "is not a valid cursor"))
        }
        _ => Ok(()),
    }
}

/// A cursor kind's list and version: `runs2` is `("runs", 2)`. `None` when
/// `kind` is not letters followed by a version without leading zeros.
pub fn split_kind(kind: &str) -> Option<(&str, u32)> {
    let digits = kind.len() - kind.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    let (family, version) = kind.split_at(kind.len() - digits);
    let letters = !family.is_empty() && family.bytes().all(|b| b.is_ascii_alphabetic());
    if !letters || version.is_empty() || version.starts_with('0') || version.len() > 9 {
        return None;
    }
    Some((family, version.parse().ok()?))
}

/// Whether `cursor_kind` is a later version of the list `known` names, a
/// cursor this server cannot read but a newer one issued (ADR 0038).
pub fn is_newer_kind(known: &str, cursor_kind: &str) -> bool {
    match (split_kind(known), split_kind(cursor_kind)) {
        (Some((family, version)), Some((other, later))) => family == other && later > version,
        _ => false,
    }
}

/// `serde(default)` helper for page sizes.
pub const fn default_page_size() -> u32 {
    DEFAULT_PAGE_SIZE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_are_bounded() {
        assert_eq!(validate_limit(1), Ok(1));
        assert_eq!(validate_limit(200), Ok(200));
        assert!(validate_limit(0).is_err());
        assert!(validate_limit(201).is_err());
        assert_eq!(default_page_size(), 50);
    }

    #[test]
    fn cursors_are_bounded() {
        assert!(validate_cursor(None).is_ok());
        assert!(validate_cursor(Some("abc")).is_ok());
        assert!(validate_cursor(Some("")).is_err());
        assert!(validate_cursor(Some(&"x".repeat(MAX_CURSOR_LEN + 1))).is_err());
    }

    #[test]
    fn pages_serialize_like_the_api() {
        let page = Page {
            items: vec![1, 2],
            next_cursor: Some("c".to_owned()),
        };
        assert_eq!(
            serde_json::to_value(&page).unwrap(),
            serde_json::json!({"items": [1, 2], "next_cursor": "c"})
        );
        assert_eq!(
            serde_json::to_value(Page::<u8>::default()).unwrap(),
            serde_json::json!({"items": [], "next_cursor": null})
        );
    }

    #[test]
    fn cursor_kinds_name_their_list_and_version() {
        assert_eq!(split_kind("runs2"), Some(("runs", 2)));
        assert_eq!(split_kind("m1"), Some(("m", 1)));
        assert_eq!(split_kind("threads12"), Some(("threads", 12)));
        for bad in [
            "runs",
            "2",
            "runs02",
            "ru2ns",
            "",
            "runs-2",
            "runs9999999999",
        ] {
            assert_eq!(split_kind(bad), None, "{bad}");
        }
        assert!(is_newer_kind("runs2", "runs3"));
        assert!(is_newer_kind("m1", "m10"));
        assert!(!is_newer_kind("runs2", "runs2"));
        assert!(!is_newer_kind("runs2", "runs1"));
        assert!(!is_newer_kind("runs2", "turns3"));
        assert!(!is_newer_kind("runs2", "runs03"));
    }

    #[test]
    fn a_cursor_may_be_exactly_as_long_as_the_limit() {
        assert!(validate_cursor(Some(&"c".repeat(MAX_CURSOR_LEN))).is_ok());
    }
}
