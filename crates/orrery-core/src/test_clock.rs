//! A process clock offset for the chaos campaign (RB H6, scenarios C-CLK-03..06).
//!
//! Only a build with the `test-clock` feature has it; without the feature
//! [`offset_micros`] is a constant zero and release binaries keep the system
//! clock. With it, [`crate::time::Timestamp::now`] adds an offset in
//! milliseconds taken from `ORRERY_TEST_CLOCK_OFFSET_MS` (read once) plus the
//! integer in the file `ORRERY_TEST_CLOCK_FILE` (default
//! `/tmp/orrery-clock-offset-ms`, re-read at most every 100 ms), so a runner
//! can step one process's clock back or forward while it runs, as a VM clock
//! step would, without touching the host clock. Postgres `now()` and
//! ClickHouse keep their own clocks.

/// Parses an offset in milliseconds; anything else is no offset.
pub fn parse_millis(text: &str) -> i64 {
    text.trim().parse().unwrap_or(0)
}

#[cfg(feature = "test-clock")]
mod offset {
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    const DEFAULT_FILE: &str = "/tmp/orrery-clock-offset-ms";
    const REFRESH: Duration = Duration::from_millis(100);

    static FIXED: OnceLock<i64> = OnceLock::new();
    static CACHE: Mutex<Option<(Instant, i64)>> = Mutex::new(None);

    pub fn millis() -> i64 {
        let fixed = *FIXED.get_or_init(|| {
            super::parse_millis(&std::env::var("ORRERY_TEST_CLOCK_OFFSET_MS").unwrap_or_default())
        });
        let Ok(mut cache) = CACHE.lock() else {
            return fixed;
        };
        if let Some((read_at, value)) = *cache
            && read_at.elapsed() < REFRESH
        {
            return fixed.saturating_add(value);
        }
        let path =
            std::env::var("ORRERY_TEST_CLOCK_FILE").unwrap_or_else(|_| DEFAULT_FILE.to_owned());
        let value = super::parse_millis(&std::fs::read_to_string(path).unwrap_or_default());
        *cache = Some((Instant::now(), value));
        fixed.saturating_add(value)
    }
}

/// The offset added to the process clock, in microseconds; always zero
/// without the feature.
#[inline]
pub fn offset_micros() -> i64 {
    #[cfg(feature = "test-clock")]
    {
        offset::millis().saturating_mul(1_000)
    }
    #[cfg(not(feature = "test-clock"))]
    {
        0
    }
}

/// Whether this build has the test clock (the `test-clock` feature).
pub const COMPILED: bool = cfg!(feature = "test-clock");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_offset_is_whole_milliseconds_or_none() {
        assert_eq!(parse_millis("-600000\n"), -600_000);
        assert_eq!(parse_millis(" 3600000 "), 3_600_000);
        assert_eq!(parse_millis(""), 0);
        assert_eq!(parse_millis("1.5"), 0);
        assert_eq!(parse_millis("soon"), 0);
    }

    #[test]
    fn without_the_feature_the_clock_is_the_system_clock() {
        if !COMPILED {
            assert_eq!(offset_micros(), 0);
        }
    }
}
