//! Conversions between Postgres column types and domain types.

use chrono::{DateTime, Utc};
use orrery_core::time::Timestamp;

/// A `timestamptz` (microsecond precision) as a [`Timestamp`].
pub(crate) fn timestamp(value: DateTime<Utc>) -> Timestamp {
    Timestamp::from_micros(value.timestamp_micros())
}

/// An optional `timestamptz` as a [`Timestamp`].
pub(crate) fn optional_timestamp(value: Option<DateTime<Utc>>) -> Option<Timestamp> {
    value.map(timestamp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_keep_microseconds() {
        let instant = Timestamp::parse("2026-10-27T17:44:24.932410Z").unwrap();
        assert_eq!(timestamp(instant.to_datetime()), instant);
        assert_eq!(optional_timestamp(None), None);
    }
}
