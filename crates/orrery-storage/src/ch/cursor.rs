//! Opaque pagination cursors: `<kind>.<base64url of a JSON position>`.
//!
//! The kind names the list and order a cursor belongs to, so a cursor of
//! one query is refused by another. Cursors carry only positions (sort
//! values and ids), never filters, and are not secret.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Serialize;
use serde::de::DeserializeOwned;

use super::sql::RUN_ID_KEY;
use crate::error::StorageError;

/// The order of run ids in a walk through the pages of a list of runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IdOrder {
    /// RFC 9562 byte order, the contract's: every walk that starts now.
    Bytes,
    /// ClickHouse's own `UUID` comparison, which the runs lists used until
    /// they followed the contract. A walk that started then ends in it: the
    /// runs of its current microsecond were split by that order, so
    /// resuming in another would skip some and repeat others. Such a cursor
    /// can outlive a restart: a rule's backfill keeps its own in Postgres.
    Halves,
}

impl IdOrder {
    /// The sort key of `run_id`.
    pub(crate) const fn column(self) -> &'static str {
        match self {
            Self::Bytes => RUN_ID_KEY,
            Self::Halves => "run_id",
        }
    }

    /// The sort key of a `UUID` placeholder, comparable to [`Self::column`].
    pub(crate) fn value(self, placeholder: &str) -> String {
        match self {
            Self::Bytes => format!("UUIDToNum({placeholder})"),
            Self::Halves => placeholder.to_owned(),
        }
    }

    /// The rank of `id` in this order, for turns merged outside ClickHouse.
    /// ClickHouse compares a `UUID` by its second half, then its first.
    pub(crate) const fn rank(self, id: uuid::Uuid) -> u128 {
        match self {
            Self::Bytes => id.as_u128(),
            Self::Halves => id.as_u128().rotate_left(64),
        }
    }
}

/// The cursor kinds of a list of runs, one per [`IdOrder`].
#[derive(Clone, Copy, Debug)]
pub(crate) struct RunCursors {
    /// The kind of a walk in [`IdOrder::Bytes`].
    pub(crate) bytes: &'static str,
    /// The kind of a walk in [`IdOrder::Halves`], which nothing starts.
    pub(crate) halves: &'static str,
}

impl RunCursors {
    /// The kind of a cursor of a walk in `order`.
    pub(crate) const fn kind(self, order: IdOrder) -> &'static str {
        match order {
            IdOrder::Bytes => self.bytes,
            IdOrder::Halves => self.halves,
        }
    }

    /// Encodes `position` as a cursor of a walk in `order`.
    pub(crate) fn encode<T: Serialize>(self, order: IdOrder, position: &T) -> String {
        encode(self.kind(order), position)
    }

    /// Decodes a cursor of this list, with the order of its walk.
    pub(crate) fn decode<T: DeserializeOwned>(
        self,
        cursor: &str,
    ) -> Result<(T, IdOrder), StorageError> {
        if cursor
            .strip_prefix(self.halves)
            .is_some_and(|rest| rest.starts_with('.'))
        {
            return Ok((decode(self.halves, cursor)?, IdOrder::Halves));
        }
        Ok((decode(self.bytes, cursor)?, IdOrder::Bytes))
    }
}

/// Encodes `position` as a cursor of `kind`.
pub(crate) fn encode<T: Serialize>(kind: &str, position: &T) -> String {
    // Serializing plain data to JSON cannot fail.
    let json = serde_json::to_vec(position).unwrap_or_default();
    format!("{kind}.{}", URL_SAFE_NO_PAD.encode(json))
}

/// Decodes a cursor of `kind`; a cursor of a later version of the same
/// list is [`StorageError::CursorVersionUnsupported`] (ADR 0038).
pub(crate) fn decode<T: DeserializeOwned>(kind: &str, cursor: &str) -> Result<T, StorageError> {
    let encoded = cursor
        .strip_prefix(kind)
        .and_then(|rest| rest.strip_prefix('.'))
        .ok_or_else(|| {
            let newer = cursor
                .split_once('.')
                .is_some_and(|(other, _)| orrery_core::page::is_newer_kind(kind, other));
            if newer {
                StorageError::CursorVersionUnsupported
            } else {
                StorageError::InvalidCursor
            }
        })?;
    let json = URL_SAFE_NO_PAD
        .decode(encoded)
        .map_err(|_| StorageError::InvalidCursor)?;
    serde_json::from_slice(&json).map_err(|_| StorageError::InvalidCursor)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_cursor_keeps_the_order_of_its_walk() {
        let list = RunCursors {
            bytes: "list2",
            halves: "list1",
        };
        for order in [IdOrder::Bytes, IdOrder::Halves] {
            let cursor = list.encode(order, &7_i64);
            assert_eq!(list.decode::<i64>(&cursor).unwrap(), (7, order));
        }
        assert!(list.encode(IdOrder::Bytes, &7_i64).starts_with("list2."));
        assert!(list.encode(IdOrder::Halves, &7_i64).starts_with("list1."));
        for other in [encode("list3", &7_i64), encode("list11", &7_i64)] {
            assert!(matches!(
                list.decode::<i64>(&other),
                Err(StorageError::CursorVersionUnsupported)
            ));
        }
        for other in [encode("list0", &7_i64), encode("turns3", &7_i64)] {
            assert!(matches!(
                list.decode::<i64>(&other),
                Err(StorageError::InvalidCursor)
            ));
        }
    }

    #[test]
    fn a_rank_sorts_like_the_order_it_names() {
        let low_second_half = uuid::Uuid::from_u128(0xFFFF_0000_0000_0000_0000_0000_0000_0001);
        let high_second_half = uuid::Uuid::from_u128(0x0000_0000_0000_0001_FFFF_0000_0000_0000);
        assert!(IdOrder::Bytes.rank(high_second_half) < IdOrder::Bytes.rank(low_second_half));
        assert!(IdOrder::Halves.rank(low_second_half) < IdOrder::Halves.rank(high_second_half));
    }

    #[test]
    fn id_orders_compare_a_key_with_a_key_of_the_same_kind() {
        assert_eq!(IdOrder::Bytes.column(), "UUIDToNum(run_id)");
        assert_eq!(IdOrder::Bytes.value("{p:UUID}"), "UUIDToNum({p:UUID})");
        assert_eq!(IdOrder::Halves.column(), "run_id");
        assert_eq!(IdOrder::Halves.value("{p:UUID}"), "{p:UUID}");
    }

    #[test]
    fn cursors_round_trip_and_reject_other_kinds() {
        let cursor = encode("fb1", &(42_i64, "x".to_owned()));
        assert!(cursor.starts_with("fb1."));
        assert_eq!(
            decode::<(i64, String)>("fb1", &cursor).unwrap(),
            (42, "x".to_owned())
        );
        assert!(matches!(
            decode::<(i64, String)>("runs1", &cursor),
            Err(StorageError::InvalidCursor)
        ));
        for bad in ["", "fb1", "fb1.", "fb1.!!!", "fb1x.e30", "fb1.e30"] {
            assert!(decode::<(i64, String)>("fb1", bad).is_err(), "{bad}");
        }
    }
}
