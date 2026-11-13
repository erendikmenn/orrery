//! Timestamps.
//!
//! orrery stores every time as microseconds since the Unix epoch in UTC
//! (ClickHouse `DateTime64(6, 'UTC')`), and prints it as RFC 3339 with
//! exactly six fractional digits (`2026-10-27T17:44:24.932410Z`), the format
//! of the orrery API.

use std::fmt;
use std::str::FromStr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, NaiveDateTime, SecondsFormat, Utc};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::{ErrorCode, HasErrorCode};

const MICROS_PER_MILLI: i64 = 1_000;
const MICROS_PER_SECOND: i64 = 1_000_000;

/// A UTC instant with microsecond precision.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp(i64);

/// A timestamp that could not be parsed or is out of range.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TimestampError {
    /// Not an RFC 3339 / ISO 8601 date-time.
    #[error("not an RFC 3339 timestamp")]
    Invalid,
    /// Outside the range orrery can store (years 1900 to 2299, the range of
    /// ClickHouse `DateTime64`).
    #[error("timestamp out of range")]
    OutOfRange,
}

impl HasErrorCode for TimestampError {
    fn error_code(&self) -> ErrorCode {
        ErrorCode::InvalidRequest
    }
}

impl Timestamp {
    /// The Unix epoch.
    pub const UNIX_EPOCH: Self = Self(0);
    /// The earliest storable instant, 1900-01-01T00:00:00Z.
    pub const MIN: Self = Self(-2_208_988_800 * MICROS_PER_SECOND);
    /// The latest storable instant, 2299-12-31T23:59:59.999999Z.
    pub const MAX: Self = Self(10_413_791_999 * MICROS_PER_SECOND + 999_999);

    /// The instant `micros` microseconds after the Unix epoch.
    pub const fn from_micros(micros: i64) -> Self {
        Self(micros)
    }

    /// Microseconds since the Unix epoch.
    pub const fn as_micros(self) -> i64 {
        self.0
    }

    /// The instant `millis` milliseconds after the Unix epoch (LangSmith JS
    /// sends `end_time` as epoch milliseconds), if representable.
    pub const fn from_millis(millis: i64) -> Option<Self> {
        match millis.checked_mul(MICROS_PER_MILLI) {
            Some(micros) => Some(Self(micros)),
            None => None,
        }
    }

    /// The instant `nanos` nanoseconds after the Unix epoch, truncated to
    /// microseconds (OTLP `*_time_unix_nano`).
    pub const fn from_unix_nanos(nanos: u64) -> Self {
        // u64::MAX / 1000 fits in i64.
        #[allow(clippy::cast_possible_wrap)]
        Self((nanos / 1_000) as i64)
    }

    /// The current time.
    pub fn now() -> Self {
        let since_epoch = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or(Duration::ZERO);
        let micros = i64::try_from(since_epoch.as_micros()).unwrap_or(i64::MAX);
        Self(micros.saturating_add(crate::test_clock::offset_micros()))
    }

    /// Whether this instant lies within [`Timestamp::MIN`] and
    /// [`Timestamp::MAX`].
    pub const fn is_storable(self) -> bool {
        self.0 >= Self::MIN.0 && self.0 <= Self::MAX.0
    }

    /// Parses an RFC 3339 date-time (`Z` or a numeric offset, any number of
    /// fractional digits; digits beyond microseconds are truncated). A
    /// date-time without an offset is read as UTC, as the LangSmith SDKs
    /// mean it.
    pub fn parse(text: &str) -> Result<Self, TimestampError> {
        let text = text.trim();
        let datetime = DateTime::parse_from_rfc3339(text)
            .map(|dt| dt.with_timezone(&Utc))
            .or_else(|_| {
                NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%.f").map(|dt| dt.and_utc())
            })
            .map_err(|_| TimestampError::Invalid)?;
        let timestamp = Self(datetime.timestamp_micros());
        if timestamp.is_storable() {
            Ok(timestamp)
        } else {
            Err(TimestampError::OutOfRange)
        }
    }

    /// The same instant as a `chrono` value.
    pub fn to_datetime(self) -> DateTime<Utc> {
        DateTime::from_timestamp_micros(self.0).unwrap_or(DateTime::<Utc>::MIN_UTC)
    }

    /// RFC 3339 with six fractional digits and `Z`.
    pub fn to_rfc3339(self) -> String {
        self.to_datetime()
            .to_rfc3339_opts(SecondsFormat::Micros, true)
    }

    /// This instant plus `micros` microseconds, saturating at the bounds of
    /// the representation.
    #[must_use]
    pub const fn saturating_add_micros(self, micros: i64) -> Self {
        Self(self.0.saturating_add(micros))
    }

    /// This instant plus `duration`, saturating.
    #[must_use]
    pub fn saturating_add(self, duration: Duration) -> Self {
        let micros = i64::try_from(duration.as_micros()).unwrap_or(i64::MAX);
        self.saturating_add_micros(micros)
    }

    /// This instant minus `duration`, saturating.
    #[must_use]
    pub fn saturating_sub(self, duration: Duration) -> Self {
        let micros = i64::try_from(duration.as_micros()).unwrap_or(i64::MAX);
        self.saturating_add_micros(micros.saturating_neg())
    }

    /// Microseconds from `earlier` to `self` (negative if `earlier` is
    /// later).
    pub const fn micros_since(self, earlier: Self) -> i64 {
        self.0.saturating_sub(earlier.0)
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_rfc3339())
    }
}

impl fmt::Debug for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Timestamp({})", self.to_rfc3339())
    }
}

impl FromStr for Timestamp {
    type Err = TimestampError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl Serialize for Timestamp {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_rfc3339())
    }
}

impl<'de> Deserialize<'de> for Timestamp {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = <std::borrow::Cow<'de, str>>::deserialize(deserializer)?;
        Self::parse(&text).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn parses_the_formats_the_sdks_send() {
        let expected = Timestamp::from_micros(1_793_123_064_932_410);
        for text in [
            "2026-10-27T17:44:24.932410Z",
            "2026-10-27T17:44:24.932410+00:00",
            "2026-10-27T19:44:24.932410+02:00",
            "2026-10-27T17:44:24.932410",
            "2026-10-27T17:44:24.932410999Z",
            " 2026-10-27T17:44:24.932410Z ",
        ] {
            assert_eq!(Timestamp::parse(text), Ok(expected), "{text}");
        }
        assert_eq!(
            Timestamp::parse("2026-10-27T17:44:24Z")
                .unwrap()
                .as_micros()
                % 1_000_000,
            0
        );
        assert_eq!(expected.to_string(), "2026-10-27T17:44:24.932410Z");
        assert_eq!(
            Timestamp::from_micros(1_793_123_064_000_000).to_string(),
            "2026-10-27T17:44:24.000000Z"
        );
    }

    #[test]
    fn submicrosecond_timestamps_use_the_containing_microsecond() {
        for (text, micros) in [
            ("1969-12-31T23:59:59.9999999", -1),
            ("1969-12-31T23:59:59.99999999Z", -1),
            ("1970-01-01T02:59:59.999999999+03:00", -1),
            ("1969-12-31T23:59:59.000000001Z", -1_000_000),
            ("1970-01-01T00:00:00.000000999", 0),
            ("1970-01-01T00:00:00.000001999Z", 1),
            ("1900-01-01T00:00:00.000000999Z", Timestamp::MIN.as_micros()),
            ("2299-12-31T23:59:59.999999999Z", Timestamp::MAX.as_micros()),
        ] {
            let parsed = Timestamp::parse(text).unwrap();
            assert_eq!(parsed.as_micros(), micros, "{text}");
            let emitted = serde_json::to_string(&parsed).unwrap();
            assert!(emitted.ends_with("Z\""));
            assert_eq!(serde_json::from_str::<Timestamp>(&emitted).unwrap(), parsed);
        }
        assert_eq!(
            Timestamp::parse("1899-12-31T23:59:59.999999999Z"),
            Err(TimestampError::OutOfRange)
        );
    }

    #[test]
    fn rejects_invalid_and_unstorable_timestamps() {
        for text in ["", "yesterday", "2026-13-01T00:00:00Z", "2026-10-27"] {
            assert_eq!(
                Timestamp::parse(text),
                Err(TimestampError::Invalid),
                "{text}"
            );
        }
        assert_eq!(
            Timestamp::parse("1899-12-31T23:59:59Z"),
            Err(TimestampError::OutOfRange)
        );
        assert_eq!(
            Timestamp::parse("2300-01-01T00:00:00Z"),
            Err(TimestampError::OutOfRange)
        );
        assert_eq!(Timestamp::parse("1900-01-01T00:00:00Z"), Ok(Timestamp::MIN));
        assert_eq!(
            Timestamp::parse("2299-12-31T23:59:59.999999Z"),
            Ok(Timestamp::MAX)
        );
    }

    #[test]
    fn converts_from_wire_units() {
        assert_eq!(
            Timestamp::from_millis(1_793_123_064_932),
            Some(Timestamp::from_micros(1_793_123_064_932_000))
        );
        assert_eq!(Timestamp::from_millis(i64::MAX), None);
        assert_eq!(
            Timestamp::from_unix_nanos(1_793_123_064_932_410_999),
            Timestamp::from_micros(1_793_123_064_932_410)
        );
        assert!(Timestamp::from_unix_nanos(u64::MAX).as_micros() > 0);
        assert!(Timestamp::now().is_storable());
    }

    #[test]
    fn arithmetic_saturates() {
        let t = Timestamp::from_micros(10);
        assert_eq!(t.saturating_add(Duration::from_micros(5)).as_micros(), 15);
        assert_eq!(t.saturating_sub(Duration::from_micros(15)).as_micros(), -5);
        assert_eq!(
            Timestamp::from_micros(i64::MAX).saturating_add_micros(1),
            Timestamp::from_micros(i64::MAX)
        );
        assert_eq!(t.micros_since(Timestamp::UNIX_EPOCH), 10);
    }

    #[test]
    fn serializes_as_rfc3339() {
        let t = Timestamp::from_micros(1_793_123_064_932_410);
        let json = serde_json::to_string(&t).unwrap();
        assert_eq!(json, "\"2026-10-27T17:44:24.932410Z\"");
        assert_eq!(serde_json::from_str::<Timestamp>(&json).unwrap(), t);
        assert!(serde_json::from_str::<Timestamp>("\"nope\"").is_err());
    }

    proptest! {
        #[test]
        fn text_round_trips(micros in Timestamp::MIN.as_micros()..=Timestamp::MAX.as_micros()) {
            let t = Timestamp::from_micros(micros);
            prop_assert_eq!(Timestamp::parse(&t.to_string()), Ok(t));
        }
    }

    #[test]
    fn debug_names_the_instant() {
        assert_eq!(
            format!("{:?}", Timestamp::from_micros(1_793_123_064_932_410)),
            "Timestamp(2026-10-27T17:44:24.932410Z)"
        );
    }
}
