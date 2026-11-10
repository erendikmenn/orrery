//! Experiments and their comparison (`docs/contracts/data-model.md`
//! section 11).
//!
//! An experiment is a project whose root runs reference dataset examples.
//! This module holds what the engines and the API share: the queries of
//! experiment aggregates and comparisons with their limits, what the
//! engines return, and the rule that derives an experiment's status from
//! its run activity (the SDKs never set an end time).

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::Value;

use crate::error::ValidationError;
use crate::feedback::{MAX_KEY_LEN, ProjectFeedbackStats, Score};
use crate::ids::{ExampleId, FeedbackId, ProjectId, RunId, TraceId};
use crate::page::{MAX_PAGE_SIZE, validate_cursor};
use crate::query::TimeRange;
use crate::run::RunStatus;
use crate::time::Timestamp;
use crate::usage::{CostUsage, TokenUsage, Usd};

/// How long an experiment without an open root run counts as running
/// after its last run activity: it may be between two examples.
pub const IDLE_PERIOD: Duration = Duration::from_secs(5 * 60);
/// How long an open root run keeps an experiment running without any run
/// activity; after that it counts as abandoned.
pub const ABANDON_PERIOD: Duration = Duration::from_secs(60 * 60);
/// The most experiments one comparison may name.
pub const MAX_COMPARED_EXPERIMENTS: usize = 10;
/// The most experiments whose aggregates one query computes (a page of
/// the experiment list).
pub const MAX_AGGREGATED_EXPERIMENTS: usize = MAX_PAGE_SIZE as usize;
/// The most root runs of one experiment and example in a comparison row
/// (the earliest).
pub const MAX_RUNS_PER_EXAMPLE: usize = 100;
/// The most runs a comparison page holds over its rows: a page stops
/// before the example that would take it past this (but holds at least
/// one example).
pub const MAX_RUNS_PER_PAGE: usize = 2_000;
/// The most feedback entries of one run and key in a comparison row (the
/// newest).
pub const MAX_FEEDBACK_PER_KEY: usize = 50;
/// The most feedback keys a query may restrict itself to.
pub const MAX_FEEDBACK_KEYS: usize = 100;
/// The most feedback entries of one compared run (by key, then newest
/// first within a key).
pub const MAX_FEEDBACK_PER_RUN: usize = 100;
/// The most feedback entries of one comparison page: a page stops before
/// the example that would take it past them; a first example alone past
/// them keeps its first entries only ([`ComparisonPage::feedback_truncated`]).
pub const MAX_FEEDBACK_PER_PAGE: usize = 10_000;
/// The Unicode scalar values of a compared feedback entry's comment returned,
/// and the longest value (JSON text, bytes) returned whole; the entry itself has
/// them in full.
pub const FEEDBACK_PREVIEW_CHARS: usize = 500;
/// The characters of a payload a comparison previews.
pub const PREVIEW_CHARS: usize = 2_048;

/// Whether an experiment is still producing runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ExperimentStatus {
    /// Runs are still expected.
    Running,
    /// No more runs are expected.
    Finished,
}

impl ExperimentStatus {
    /// The API name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Finished => "finished",
        }
    }
}

/// What the status rule reads of an experiment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StatusInputs {
    /// The stored end time.
    pub end_time: Option<Timestamp>,
    /// When the SDK's final PATCH arrived (`extra.__progress.ended_at`).
    pub sdk_ended_at: Option<Timestamp>,
    /// When the project was created.
    pub created_at: Timestamp,
    /// Root runs that are open (neither ended nor failed).
    pub open_roots: u64,
    /// The latest receive time of an event of its runs.
    pub last_activity: Option<Timestamp>,
    /// The latest end time of its root runs.
    pub last_root_end: Option<Timestamp>,
}

/// An experiment's derived status and end time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DerivedStatus {
    /// Running or finished.
    pub status: ExperimentStatus,
    /// The stored end time, else, once finished, the latest end time of
    /// its root runs.
    pub end_time: Option<Timestamp>,
}

/// The status of an experiment at `now` (data model section 11):
/// finished with an end time; else running while a root run is open and
/// the last activity is within [`ABANDON_PERIOD`]; else finished once the
/// SDK ended it; else running within [`IDLE_PERIOD`] of the last
/// activity (or the creation, without runs); else finished.
pub fn derive_status(inputs: &StatusInputs, now: Timestamp) -> DerivedStatus {
    if let Some(end_time) = inputs.end_time {
        return DerivedStatus {
            status: ExperimentStatus::Finished,
            end_time: Some(end_time),
        };
    }
    let last = inputs
        .last_activity
        .map_or(inputs.created_at, |at| at.max(inputs.created_at));
    let running = if inputs.open_roots > 0 && now < last.saturating_add(ABANDON_PERIOD) {
        true
    } else if inputs.sdk_ended_at.is_some() {
        false
    } else {
        now < last.saturating_add(IDLE_PERIOD)
    };
    if running {
        DerivedStatus {
            status: ExperimentStatus::Running,
            end_time: None,
        }
    } else {
        DerivedStatus {
            status: ExperimentStatus::Finished,
            end_time: inputs.last_root_end,
        }
    }
}

/// Which experiments a query reads, and over which runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExperimentsQuery {
    /// The experiments (projects).
    pub project_ids: Vec<ProjectId>,
    /// The start times their runs can have: from the earliest creation
    /// minus the ingest's start age to now plus its lead.
    pub range: TimeRange,
    /// Only the feedback with these keys; all keys when `None`.
    pub feedback_keys: Option<Vec<String>>,
}

impl ExperimentsQuery {
    /// Checks the range, the keys and that 1 to `max` experiments are
    /// named.
    pub fn validate(&self, max: usize) -> Result<(), ValidationError> {
        self.range.validate()?;
        if self.project_ids.is_empty() || self.project_ids.len() > max {
            return Err(ValidationError::new(
                "experiment_ids",
                format!("must name 1 to {max} experiments"),
            ));
        }
        validate_feedback_keys(self.feedback_keys.as_deref())
    }
}

/// Checks a feedback key filter: at most [`MAX_FEEDBACK_KEYS`] keys of 1
/// to [`MAX_KEY_LEN`] bytes.
pub fn validate_feedback_keys(keys: Option<&[String]>) -> Result<(), ValidationError> {
    let Some(keys) = keys else {
        return Ok(());
    };
    if keys.len() > MAX_FEEDBACK_KEYS {
        return Err(ValidationError::new(
            "feedback_keys",
            format!("must name at most {MAX_FEEDBACK_KEYS} keys"),
        ));
    }
    if keys
        .iter()
        .any(|key| key.is_empty() || key.len() > MAX_KEY_LEN)
    {
        return Err(ValidationError::new(
            "feedback_keys",
            format!("keys must be 1 to {MAX_KEY_LEN} bytes"),
        ));
    }
    Ok(())
}

/// The run aggregates of an experiment.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ExperimentRunStats {
    /// Root runs that reference an example.
    pub run_count: u64,
    /// Those of them that failed.
    pub error_count: u64,
    /// Median latency of those that ended.
    pub latency_p50_ms: Option<f64>,
    /// 99th percentile latency of those that ended.
    pub latency_p99_ms: Option<f64>,
    /// Token sums over its model runs.
    pub tokens: TokenUsage,
    /// Cost sum over its model runs; `None` when none has a cost.
    pub total_cost: Option<Usd>,
    /// Distinct examples its counted root runs reference.
    pub example_count: u64,
    /// Root runs (with or without an example) that are open.
    pub open_roots: u64,
    /// The latest receive time of an event of its runs.
    pub last_activity: Option<Timestamp>,
    /// The latest end time of its root runs.
    pub last_root_end: Option<Timestamp>,
}

impl ExperimentRunStats {
    /// `error_count / run_count`; `None` without runs.
    pub fn error_rate(&self) -> Option<f64> {
        #[allow(clippy::cast_precision_loss)]
        (self.run_count > 0).then(|| self.error_count as f64 / self.run_count as f64)
    }
}

/// An experiment's aggregates: its runs, the feedback on its counted root
/// runs (`feedback.runs`) and on itself (`feedback.project`, summary
/// evaluators' scores).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ExperimentAggregates {
    /// Run aggregates.
    pub runs: ExperimentRunStats,
    /// Feedback statistics per key.
    pub feedback: ProjectFeedbackStats,
}

/// A page of a comparison of experiments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComparisonQuery {
    /// The experiments (1 to [`MAX_COMPARED_EXPERIMENTS`]), their runs'
    /// range and the feedback keys of the rows.
    pub experiments: ExperimentsQuery,
    /// The `next_cursor` of the previous page.
    pub cursor: Option<String>,
    /// Rows per page (1 to [`MAX_PAGE_SIZE`]).
    pub limit: u32,
}

impl ComparisonQuery {
    /// Checks the experiments, the cursor's length and the limit.
    pub fn validate(&self) -> Result<(), ValidationError> {
        self.experiments.validate(MAX_COMPARED_EXPERIMENTS)?;
        validate_cursor(self.cursor.as_deref())?;
        crate::page::validate_limit(self.limit)?;
        Ok(())
    }
}

/// A feedback entry of a compared run.
#[derive(Clone, Debug, PartialEq)]
pub struct FeedbackEntry {
    /// Its id.
    pub id: FeedbackId,
    /// Its score.
    pub score: Option<Score>,
    /// Its value; `None` too when its JSON text is longer than
    /// [`FEEDBACK_PREVIEW_CHARS`] bytes.
    pub value: Option<Value>,
    /// The first [`FEEDBACK_PREVIEW_CHARS`] Unicode scalar values of its comment.
    pub comment: Option<String>,
    /// Whether the value or the comment was left out or cut.
    pub truncated: bool,
    /// The evaluator run it came from.
    pub source_run_id: Option<RunId>,
}

/// A root run of an experiment in a comparison row.
#[derive(Clone, Debug, PartialEq)]
pub struct ComparedRun {
    /// Its experiment.
    pub project_id: ProjectId,
    /// The run.
    pub run_id: RunId,
    /// Its trace.
    pub trace_id: TraceId,
    /// Its status.
    pub status: RunStatus,
    /// Its start time.
    pub start_time: Timestamp,
    /// The first [`PREVIEW_CHARS`] characters of its outputs.
    pub outputs_preview: Option<String>,
    /// The first [`PREVIEW_CHARS`] characters of its error.
    pub error_preview: Option<String>,
    /// Its latency.
    pub latency_ms: Option<f64>,
    /// Its trace's token totals over model runs.
    pub tokens: TokenUsage,
    /// Its trace's cost totals over model runs.
    pub cost: CostUsage,
    /// Its feedback per key, newest first (at most
    /// [`MAX_FEEDBACK_PER_KEY`] per key and [`MAX_FEEDBACK_PER_RUN`] in
    /// all, by key).
    pub feedback: BTreeMap<String, Vec<FeedbackEntry>>,
}

/// One example of a comparison: the compared root runs that reference it,
/// by experiment, each experiment's earliest first (at most
/// [`MAX_RUNS_PER_EXAMPLE`] per experiment).
#[derive(Clone, Debug, PartialEq)]
pub struct ComparisonRow {
    /// The example.
    pub example_id: ExampleId,
    /// Its runs.
    pub runs: Vec<ComparedRun>,
}

/// A page of comparison rows, by example id in byte order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ComparisonPage {
    /// The rows.
    pub rows: Vec<ComparisonRow>,
    /// The cursor of the next page; `None` on the last page.
    pub next_cursor: Option<String>,
    /// Whether the page's only example has more feedback entries than a
    /// page holds ([`MAX_FEEDBACK_PER_PAGE`]), so some of its runs lack
    /// some.
    pub feedback_truncated: bool,
}

/// The first [`PREVIEW_CHARS`] characters of `text`.
pub fn preview(text: &str) -> &str {
    match text.char_indices().nth(PREVIEW_CHARS) {
        Some((end, _)) => text.get(..end).unwrap_or(text),
        None => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: i64 = 60_000_000;

    fn inputs() -> StatusInputs {
        StatusInputs {
            end_time: None,
            sdk_ended_at: None,
            created_at: Timestamp::from_micros(0),
            open_roots: 0,
            last_activity: Some(Timestamp::from_micros(10 * MINUTE)),
            last_root_end: Some(Timestamp::from_micros(9 * MINUTE)),
        }
    }

    fn status_at(inputs: &StatusInputs, minutes: i64) -> DerivedStatus {
        derive_status(inputs, Timestamp::from_micros(minutes * MINUTE))
    }

    #[test]
    fn a_stored_end_time_finishes_an_experiment() {
        let ended = StatusInputs {
            end_time: Some(Timestamp::from_micros(MINUTE)),
            open_roots: 3,
            ..inputs()
        };
        assert_eq!(
            status_at(&ended, 11),
            DerivedStatus {
                status: ExperimentStatus::Finished,
                end_time: Some(Timestamp::from_micros(MINUTE)),
            }
        );
    }

    #[test]
    fn open_root_runs_keep_it_running_until_abandoned() {
        let open = StatusInputs {
            open_roots: 1,
            sdk_ended_at: Some(Timestamp::from_micros(11 * MINUTE)),
            ..inputs()
        };
        // Even after the SDK's final PATCH: its last runs may still come.
        assert_eq!(status_at(&open, 30).status, ExperimentStatus::Running);
        assert_eq!(status_at(&open, 69).status, ExperimentStatus::Running);
        let abandoned = status_at(&open, 70);
        assert_eq!(abandoned.status, ExperimentStatus::Finished);
        assert_eq!(abandoned.end_time, Some(Timestamp::from_micros(9 * MINUTE)));
    }

    #[test]
    fn the_sdk_end_finishes_it_without_open_root_runs() {
        let ended = StatusInputs {
            sdk_ended_at: Some(Timestamp::from_micros(10 * MINUTE)),
            ..inputs()
        };
        assert_eq!(status_at(&ended, 10).status, ExperimentStatus::Finished);
        assert_eq!(
            status_at(&ended, 10).end_time,
            Some(Timestamp::from_micros(9 * MINUTE))
        );
    }

    #[test]
    fn without_an_end_it_runs_for_the_idle_period() {
        let idle = inputs();
        assert_eq!(
            status_at(&idle, 14),
            DerivedStatus {
                status: ExperimentStatus::Running,
                end_time: None,
            }
        );
        assert_eq!(status_at(&idle, 15).status, ExperimentStatus::Finished);
        // Without runs, from its creation.
        let empty = StatusInputs {
            created_at: Timestamp::from_micros(20 * MINUTE),
            last_activity: None,
            last_root_end: None,
            ..inputs()
        };
        assert_eq!(status_at(&empty, 24).status, ExperimentStatus::Running);
        assert_eq!(
            status_at(&empty, 25),
            DerivedStatus {
                status: ExperimentStatus::Finished,
                end_time: None,
            }
        );
    }

    #[test]
    fn queries_are_bounded() {
        let range = TimeRange {
            from: Timestamp::from_micros(0),
            to: Timestamp::from_micros(1),
        };
        let query = |ids: usize, keys: Option<Vec<String>>| ExperimentsQuery {
            project_ids: (0..ids).map(|_| ProjectId::new_v7()).collect(),
            range,
            feedback_keys: keys,
        };
        assert!(query(1, None).validate(10).is_ok());
        assert!(query(10, Some(vec!["k".to_owned()])).validate(10).is_ok());
        assert!(query(0, None).validate(10).is_err());
        assert!(query(11, None).validate(10).is_err());
        assert!(query(1, Some(vec![String::new()])).validate(10).is_err());
        assert!(
            query(1, Some(vec!["k".to_owned(); MAX_FEEDBACK_KEYS + 1]))
                .validate(10)
                .is_err()
        );
        let backwards = ExperimentsQuery {
            range: TimeRange {
                from: range.to,
                to: range.from,
            },
            ..query(1, None)
        };
        assert!(backwards.validate(10).is_err());
        let compare = |limit: u32, cursor: Option<&str>| ComparisonQuery {
            experiments: query(2, None),
            cursor: cursor.map(str::to_owned),
            limit,
        };
        assert!(compare(50, Some("c")).validate().is_ok());
        assert!(compare(0, None).validate().is_err());
        assert!(compare(201, None).validate().is_err());
        assert!(compare(1, Some("")).validate().is_err());
    }

    #[test]
    fn previews_cut_on_characters() {
        let long = "é".repeat(PREVIEW_CHARS + 5);
        assert_eq!(preview(&long).chars().count(), PREVIEW_CHARS);
        assert_eq!(preview("short"), "short");
    }

    #[test]
    fn error_rates_need_runs() {
        let mut stats = ExperimentRunStats::default();
        assert_eq!(stats.error_rate(), None);
        stats.run_count = 4;
        stats.error_count = 1;
        assert_eq!(stats.error_rate(), Some(0.25));
        assert_eq!(ExperimentStatus::Running.as_str(), "running");
        assert_eq!(ExperimentStatus::Finished.as_str(), "finished");
    }

    #[test]
    fn feedback_key_lists_stop_exactly_at_their_limits() {
        let keys = |count: usize| vec!["k".to_owned(); count];
        assert!(validate_feedback_keys(Some(&keys(MAX_FEEDBACK_KEYS))).is_ok());
        assert!(validate_feedback_keys(Some(&keys(MAX_FEEDBACK_KEYS + 1))).is_err());
        assert!(validate_feedback_keys(Some(&["k".repeat(MAX_KEY_LEN)])).is_ok());
        assert!(validate_feedback_keys(Some(&["k".repeat(MAX_KEY_LEN + 1)])).is_err());
    }
}
