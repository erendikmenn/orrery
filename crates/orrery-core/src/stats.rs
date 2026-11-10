//! Project statistics over time (`GET /api/v1/projects/{project_id}/stats`).
//!
//! Buckets of run start time with run and error counts, latency and
//! first-token percentiles, tokens and cost. Run counts can be restricted
//! to root runs (traces); token and cost totals always count model runs
//! only ([`crate::usage::counts_toward_totals`]).

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::ValidationError;
use crate::ids::ProjectId;
use crate::run::UnknownName;
use crate::time::Timestamp;
use crate::usage::Usd;

/// The most buckets one stats query may produce.
pub const MAX_STATS_BUCKETS: i64 = 2_000;

/// A bucket width.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum StatsInterval {
    /// One minute.
    OneMinute,
    /// Five minutes.
    FiveMinutes,
    /// Fifteen minutes.
    FifteenMinutes,
    /// One hour (the default).
    #[default]
    OneHour,
    /// Six hours.
    SixHours,
    /// One day.
    OneDay,
}

impl StatsInterval {
    /// Every interval.
    pub const ALL: [Self; 6] = [
        Self::OneMinute,
        Self::FiveMinutes,
        Self::FifteenMinutes,
        Self::OneHour,
        Self::SixHours,
        Self::OneDay,
    ];

    /// The API name (`1m`, `5m`, `15m`, `1h`, `6h`, `1d`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OneMinute => "1m",
            Self::FiveMinutes => "5m",
            Self::FifteenMinutes => "15m",
            Self::OneHour => "1h",
            Self::SixHours => "6h",
            Self::OneDay => "1d",
        }
    }

    /// The width in seconds.
    pub const fn seconds(self) -> i64 {
        match self {
            Self::OneMinute => 60,
            Self::FiveMinutes => 300,
            Self::FifteenMinutes => 900,
            Self::OneHour => 3_600,
            Self::SixHours => 21_600,
            Self::OneDay => 86_400,
        }
    }

    /// The width in microseconds.
    pub const fn micros(self) -> i64 {
        self.seconds() * 1_000_000
    }

    /// The start of the bucket that contains `time` (buckets are aligned
    /// to the Unix epoch in UTC).
    pub const fn bucket_start(self, time: Timestamp) -> Timestamp {
        let width = self.micros();
        Timestamp::from_micros(time.as_micros().div_euclid(width) * width)
    }
}

impl fmt::Display for StatsInterval {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for StatsInterval {
    type Err = UnknownName;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|interval| interval.as_str() == s)
            .ok_or(UnknownName)
    }
}

impl Serialize for StatsInterval {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for StatsInterval {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = <std::borrow::Cow<'de, str>>::deserialize(deserializer)?;
        text.parse()
            .map_err(|_| serde::de::Error::custom("interval must be 1m, 5m, 15m, 1h, 6h or 1d"))
    }
}

/// A stats query.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatsQuery {
    /// Start of the range (inclusive), by run start time.
    pub from: Timestamp,
    /// End of the range (exclusive).
    pub to: Timestamp,
    /// Bucket width.
    #[serde(default)]
    pub interval: StatsInterval,
    /// Count root runs only (traces).
    #[serde(default = "root_only_default")]
    pub root_only: bool,
}

const fn root_only_default() -> bool {
    true
}

impl StatsQuery {
    /// Checks the range and the number of buckets it spans.
    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.from >= self.to {
            return Err(ValidationError::new("to", "must be after from"));
        }
        if self.bucket_count() > MAX_STATS_BUCKETS {
            return Err(ValidationError::new(
                "interval",
                format!("the range spans more than {MAX_STATS_BUCKETS} buckets"),
            ));
        }
        Ok(())
    }

    /// The number of buckets from the one containing `from` to the one
    /// containing the last instant before `to`.
    pub fn bucket_count(&self) -> i64 {
        let first = self.interval.bucket_start(self.from).as_micros();
        let last = self
            .interval
            .bucket_start(self.to.saturating_add_micros(-1))
            .as_micros();
        last.saturating_sub(first) / self.interval.micros() + 1
    }

    /// The start of every bucket, in order.
    pub fn bucket_starts(&self) -> impl Iterator<Item = Timestamp> + use<> {
        let first = self.interval.bucket_start(self.from).as_micros();
        let width = self.interval.micros();
        (0..self.bucket_count().max(0)).map(move |i| Timestamp::from_micros(first + i * width))
    }
}

/// The rootless traces of a bucket or range (data model 5.7).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RootlessCount {
    /// Rootless traces, by their head.
    pub rootless_trace_count: u64,
    /// Those holding an error run.
    pub rootless_error_trace_count: u64,
}

/// The rootless traces of a project over a range.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RootlessCounts {
    /// Over the whole range.
    pub totals: RootlessCount,
    /// Per bucket start; buckets without one are absent.
    pub buckets: BTreeMap<Timestamp, RootlessCount>,
}

/// The statistics of one bucket (or of the whole range).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StatsBucket {
    /// The bucket start (the range start for totals).
    pub start: Timestamp,
    /// Runs counted (root runs only when `root_only`).
    pub run_count: u64,
    /// Counted runs with status `error`.
    pub error_count: u64,
    /// `error_count / run_count`; `None` without runs.
    pub error_rate: Option<f64>,
    /// Median latency of counted runs that ended.
    pub latency_p50_ms: Option<f64>,
    /// 99th percentile latency of counted runs that ended.
    pub latency_p99_ms: Option<f64>,
    /// Median time to first token of counted runs that streamed.
    pub first_token_p50_ms: Option<f64>,
    /// Prompt tokens of model runs.
    pub prompt_tokens: u64,
    /// Completion tokens of model runs.
    pub completion_tokens: u64,
    /// Total tokens of model runs.
    pub total_tokens: u64,
    /// Cost of the input tokens of model runs; `None` when no model run's
    /// cost is known (unknown, never 0).
    pub prompt_cost: Option<Usd>,
    /// Cost of the output tokens of model runs; `None` likewise.
    pub completion_cost: Option<Usd>,
    /// Total cost of model runs; `None` likewise.
    pub total_cost: Option<Usd>,
    /// Rootless traces whose head started here (data model 5.7). They are
    /// never in `run_count` under `root_only`. Only `/api/v1` reads them;
    /// a store's stats leave them 0.
    #[serde(default)]
    pub rootless_trace_count: u64,
    /// Those of them holding an error run.
    #[serde(default)]
    pub rootless_error_trace_count: u64,
}

impl StatsBucket {
    /// A bucket without runs.
    pub fn empty(start: Timestamp) -> Self {
        Self {
            start,
            run_count: 0,
            error_count: 0,
            error_rate: None,
            latency_p50_ms: None,
            latency_p99_ms: None,
            first_token_p50_ms: None,
            prompt_tokens: 0,
            completion_tokens: 0,
            total_tokens: 0,
            prompt_cost: None,
            completion_cost: None,
            total_cost: None,
            rootless_trace_count: 0,
            rootless_error_trace_count: 0,
        }
    }
}

/// Statistics of a project over a range.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProjectStats {
    /// The project.
    pub project_id: ProjectId,
    /// Range start.
    pub from: Timestamp,
    /// Range end.
    pub to: Timestamp,
    /// Bucket width.
    pub interval: StatsInterval,
    /// Statistics over the whole range.
    pub totals: StatsBucket,
    /// One bucket per interval, gaps included, in order.
    pub buckets: Vec<StatsBucket>,
}

impl ProjectStats {
    /// Sets the rootless counts of the totals and of each bucket.
    pub fn add_rootless(&mut self, counts: &RootlessCounts) {
        self.totals.rootless_trace_count = counts.totals.rootless_trace_count;
        self.totals.rootless_error_trace_count = counts.totals.rootless_error_trace_count;
        for bucket in &mut self.buckets {
            let count = counts
                .buckets
                .get(&bucket.start)
                .copied()
                .unwrap_or_default();
            bucket.rootless_trace_count = count.rootless_trace_count;
            bucket.rootless_error_trace_count = count.rootless_error_trace_count;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> Timestamp {
        Timestamp::parse(text).unwrap()
    }

    #[test]
    fn intervals_have_api_names_and_widths() {
        for interval in StatsInterval::ALL {
            assert_eq!(interval.as_str().parse(), Ok(interval));
            assert_eq!(
                serde_json::to_string(&interval).unwrap(),
                format!("\"{interval}\"")
            );
        }
        assert_eq!(StatsInterval::default(), StatsInterval::OneHour);
        assert_eq!(StatsInterval::FifteenMinutes.seconds(), 900);
        assert!(serde_json::from_str::<StatsInterval>("\"2h\"").is_err());
        assert_eq!(
            StatsInterval::OneHour.bucket_start(at("2026-10-27T17:44:24.932410Z")),
            at("2026-10-27T17:00:00Z")
        );
        assert_eq!(
            StatsInterval::OneDay.bucket_start(at("1969-12-31T12:00:00Z")),
            at("1969-12-31T00:00:00Z")
        );
    }

    #[test]
    fn buckets_cover_the_range() {
        let query = StatsQuery {
            from: at("2026-10-27T10:30:00Z"),
            to: at("2026-10-27T13:00:00Z"),
            interval: StatsInterval::OneHour,
            root_only: true,
        };
        assert_eq!(query.bucket_count(), 3);
        assert_eq!(
            query.bucket_starts().collect::<Vec<_>>(),
            [
                at("2026-10-27T10:00:00Z"),
                at("2026-10-27T11:00:00Z"),
                at("2026-10-27T12:00:00Z")
            ]
        );
        assert!(query.validate().is_ok());
        let too_many = StatsQuery {
            from: at("2026-01-01T00:00:00Z"),
            to: at("2026-10-01T00:00:00Z"),
            interval: StatsInterval::OneMinute,
            root_only: true,
        };
        assert_eq!(too_many.validate().unwrap_err().field, "interval");
        let empty = StatsQuery {
            to: query.from,
            ..query
        };
        assert_eq!(empty.validate().unwrap_err().field, "to");
        let parsed: StatsQuery = serde_json::from_value(serde_json::json!({
            "from": "2026-10-27T00:00:00Z", "to": "2026-10-28T00:00:00Z"
        }))
        .unwrap();
        assert!(parsed.root_only);
        assert_eq!(parsed.interval, StatsInterval::OneHour);
        assert_eq!(StatsBucket::empty(query.from).run_count, 0);
    }

    #[test]
    fn intervals_read_back_from_json() {
        for interval in StatsInterval::ALL {
            let text = serde_json::to_string(&interval).unwrap();
            assert_eq!(
                serde_json::from_str::<StatsInterval>(&text).unwrap(),
                interval
            );
        }
    }

    #[test]
    fn a_range_may_span_exactly_the_most_buckets() {
        let from = at("2026-10-27T00:00:00Z");
        let width = StatsInterval::OneMinute.micros();
        let query = |buckets: i64| StatsQuery {
            from,
            to: from.saturating_add_micros(buckets * width),
            interval: StatsInterval::OneMinute,
            root_only: true,
        };
        let most = query(MAX_STATS_BUCKETS);
        assert_eq!(most.bucket_count(), MAX_STATS_BUCKETS);
        assert!(most.validate().is_ok());
        let over = query(MAX_STATS_BUCKETS + 1);
        assert_eq!(over.validate().unwrap_err().field, "interval");
    }
}
