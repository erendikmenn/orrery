//! Keyset cursors of metadata lists.
//!
//! Lists are ordered newest first by `(created_at, id)`; a cursor is the
//! key of the last row of a page, so the next page starts strictly after
//! it whatever was inserted meanwhile. The text form is opaque to clients:
//! base64url of `m1:<created_at micros>:<id>`.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use orrery_core::page::MAX_CURSOR_LEN;
use orrery_core::time::Timestamp;
use uuid::Uuid;

use crate::error::MetaError;

const VERSION: &str = "m1";

/// The key of the last row of a page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Cursor {
    /// The row's `created_at`.
    pub created_at: Timestamp,
    /// The row's id.
    pub id: Uuid,
}

impl Cursor {
    /// The opaque text form.
    pub(crate) fn encode(self) -> String {
        URL_SAFE_NO_PAD.encode(format!(
            "{VERSION}:{}:{}",
            self.created_at.as_micros(),
            self.id.simple()
        ))
    }

    /// Parses a cursor that [`Cursor::encode`] produced.
    pub(crate) fn decode(text: &str) -> Result<Self, MetaError> {
        if text.is_empty() || text.len() > MAX_CURSOR_LEN {
            return Err(MetaError::InvalidCursor);
        }
        let bytes = URL_SAFE_NO_PAD
            .decode(text)
            .map_err(|_| MetaError::InvalidCursor)?;
        let text = std::str::from_utf8(&bytes).map_err(|_| MetaError::InvalidCursor)?;
        let mut parts = text.split(':');
        let (Some(VERSION), Some(micros), Some(id), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(MetaError::InvalidCursor);
        };
        let micros: i64 = micros.parse().map_err(|_| MetaError::InvalidCursor)?;
        let id = Uuid::try_parse(id).map_err(|_| MetaError::InvalidCursor)?;
        let created_at = Timestamp::from_micros(micros);
        if !created_at.is_storable() {
            return Err(MetaError::InvalidCursor);
        }
        Ok(Self { created_at, id })
    }
}

/// Splits `rows` (fetched with one extra row) into a page of at most
/// `limit` rows and the cursor of the next page.
pub(crate) fn paginate<T>(
    mut rows: Vec<T>,
    limit: u32,
    key: impl Fn(&T) -> Cursor,
) -> (Vec<T>, Option<String>) {
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    if rows.len() > limit {
        rows.truncate(limit);
        let next = rows.last().map(|row| key(row).encode());
        (rows, next)
    } else {
        (rows, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursors_round_trip() {
        let cursor = Cursor {
            created_at: Timestamp::parse("2026-10-27T17:44:24.932410Z").unwrap(),
            id: Uuid::now_v7(),
        };
        assert_eq!(Cursor::decode(&cursor.encode()).unwrap(), cursor);
    }

    #[test]
    fn foreign_cursors_are_rejected() {
        let encode = |text: &str| URL_SAFE_NO_PAD.encode(text);
        let id = Uuid::now_v7().simple().to_string();
        for text in [
            String::new(),
            "not base64!".to_owned(),
            encode("m2:1:x"),
            encode(&format!("m1:abc:{id}")),
            encode("m1:1:not-a-uuid"),
            encode(&format!("m1:1:{id}:extra")),
            encode(&format!("m1:{}:{id}", i64::MAX)),
            URL_SAFE_NO_PAD.encode([0xff, 0xfe]),
            "a".repeat(MAX_CURSOR_LEN + 1),
        ] {
            assert!(
                matches!(Cursor::decode(&text), Err(MetaError::InvalidCursor)),
                "{text}"
            );
        }
    }

    #[test]
    fn pages_end_where_rows_run_out() {
        let key = |n: &i64| Cursor {
            created_at: Timestamp::from_micros(*n),
            id: Uuid::nil(),
        };
        let (rows, next) = paginate(vec![3, 2, 1], 2, key);
        assert_eq!(rows, [3, 2]);
        assert_eq!(Cursor::decode(&next.unwrap()).unwrap(), key(&2));
        let (rows, next) = paginate(vec![3, 2], 2, key);
        assert_eq!(rows, [3, 2]);
        assert_eq!(next, None);
    }
}
