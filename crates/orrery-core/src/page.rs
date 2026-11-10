//! Cursor pagination (`api/openapi.yaml`, "Pagination").
//!
//! List endpoints return a page of items and an opaque `next_cursor`, which
//! is `null` on the last page. Cursors are produced and interpreted by the
//! storage engine; callers pass them back unchanged.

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
    fn a_cursor_may_be_exactly_as_long_as_the_limit() {
        assert!(validate_cursor(Some(&"c".repeat(MAX_CURSOR_LEN))).is_ok());
    }
}
