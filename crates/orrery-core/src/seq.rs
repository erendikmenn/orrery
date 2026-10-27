//! The per-process sequence clock.
//!
//! `seq` orders events with equal event time and versions feedback rows
//! (`docs/contracts/data-model.md` section 3.2). It comes from a hybrid
//! clock: microseconds since the Unix epoch, bumped by one whenever the
//! clock would not increase. Values are unique and increasing within a
//! process and roughly time-ordered across processes. A request with `n`
//! operations reserves `n` consecutive values.

use std::sync::atomic::{AtomicU64, Ordering};

use crate::time::Timestamp;

/// A source of the current time in microseconds since the Unix epoch.
pub type TimeSource = fn() -> u64;

fn wall_clock_micros() -> u64 {
    u64::try_from(Timestamp::now().as_micros()).unwrap_or(0)
}

/// A hybrid clock handing out unique, increasing `seq` values.
///
/// Lock-free; share one per process (for example in an `Arc` or a
/// `static`).
#[derive(Debug)]
pub struct SeqClock {
    last: AtomicU64,
    now: TimeSource,
}

/// A block of consecutive `seq` values reserved by [`SeqClock::reserve`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SeqBlock {
    /// The first value of the block.
    pub base: u64,
    /// The number of values in the block.
    pub count: u32,
}

impl SeqBlock {
    /// The value for operation `index` of the block, if it is in range.
    pub fn get(&self, index: u32) -> Option<u64> {
        (index < self.count).then(|| self.base + u64::from(index))
    }

    /// Every value of the block, in order.
    pub fn iter(&self) -> impl Iterator<Item = u64> + use<> {
        let base = self.base;
        (0..u64::from(self.count)).map(move |i| base + i)
    }
}

impl SeqClock {
    /// A clock reading the system time.
    pub const fn new() -> Self {
        Self::with_time_source(wall_clock_micros)
    }

    /// A clock reading `now` (for tests and replay tooling).
    pub const fn with_time_source(now: TimeSource) -> Self {
        Self {
            last: AtomicU64::new(0),
            now,
        }
    }

    /// The next value.
    pub fn next(&self) -> u64 {
        self.reserve(1).base
    }

    /// Reserves `count` consecutive values (at least one).
    pub fn reserve(&self, count: u32) -> SeqBlock {
        let count = count.max(1);
        let now = (self.now)();
        let mut last = self.last.load(Ordering::Relaxed);
        loop {
            let base = now.max(last.saturating_add(1));
            let end = base.saturating_add(u64::from(count) - 1);
            match self
                .last
                .compare_exchange_weak(last, end, Ordering::AcqRel, Ordering::Relaxed)
            {
                Ok(_) => return SeqBlock { base, count },
                Err(actual) => last = actual,
            }
        }
    }

    /// Makes every later value greater than `seq` (after a replay that
    /// reused recorded values, so new values never collide with them).
    pub fn observe(&self, seq: u64) {
        self.last.fetch_max(seq, Ordering::AcqRel);
    }
}

impl Default for SeqClock {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::Arc;

    use super::*;

    fn frozen() -> u64 {
        1_000
    }

    #[test]
    fn values_follow_the_wall_clock() {
        let clock = SeqClock::new();
        let now = u64::try_from(Timestamp::now().as_micros()).unwrap();
        let seq = clock.next();
        assert!(seq >= now && seq < now + 60_000_000, "{seq} vs {now}");
    }

    #[test]
    fn a_frozen_clock_still_increases() {
        let clock = SeqClock::with_time_source(frozen);
        assert_eq!(clock.next(), 1_000);
        assert_eq!(clock.next(), 1_001);
        let block = clock.reserve(3);
        assert_eq!(
            block,
            SeqBlock {
                base: 1_002,
                count: 3
            }
        );
        assert_eq!(block.iter().collect::<Vec<_>>(), [1_002, 1_003, 1_004]);
        assert_eq!(block.get(2), Some(1_004));
        assert_eq!(block.get(3), None);
        assert_eq!(clock.next(), 1_005);
        // A zero-sized reservation still reserves one value.
        assert_eq!(
            clock.reserve(0),
            SeqBlock {
                base: 1_006,
                count: 1
            }
        );
        clock.observe(5_000);
        assert_eq!(clock.next(), 5_001);
        clock.observe(10);
        assert_eq!(clock.next(), 5_002);
    }

    #[test]
    fn concurrent_reservations_never_overlap() {
        let clock = Arc::new(SeqClock::with_time_source(frozen));
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let clock = Arc::clone(&clock);
                std::thread::spawn(move || {
                    (0..1_000)
                        .flat_map(|i| clock.reserve(i % 5).iter().collect::<Vec<_>>())
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        let mut seen = HashSet::new();
        let mut total = 0;
        for thread in threads {
            for value in thread.join().unwrap() {
                total += 1;
                assert!(seen.insert(value), "{value} was handed out twice");
            }
        }
        assert_eq!(seen.len(), total);
    }
}
