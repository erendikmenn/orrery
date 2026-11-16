//! Evaluator rules (`docs/architecture.md` sections 5.4 and 10,
//! `docs/adr/0016-evaluator-revisions-rules-and-the-rule-scheduler.md`):
//! what a rule targets, which runs it evaluates, how it samples them, the
//! idempotency keys of its jobs and the cursors of its scans.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::error::ValidationError;
use crate::filter::{FilterValue, RunField, RunFilter};
use crate::ids::{DatasetId, ProjectId, RuleId, RunId};
use crate::query::ChangedRunsCursor;
use crate::run::{RunStatus, RunSummary};
use crate::time::Timestamp;

/// A rule's grace period when it sets none: a run is evaluated once it
/// has been quiet this long, so late updates (outputs, token usage) are
/// seen.
pub const DEFAULT_GRACE_SECONDS: u32 = 10;
/// The longest grace period.
pub const MAX_GRACE_SECONDS: u32 = 3_600;
/// How far behind the present the settle scan stays: long enough for any
/// accepted run event to have become visible to reads (the write deadline
/// and the deferral window of updates waiting for their run).
pub const SETTLE_HORIZON: Duration = Duration::from_secs(120);
/// The metadata key of runs written by a job; rules never evaluate them,
/// so a rule on the `evaluators` project cannot feed itself.
pub const JOB_METADATA_KEY: &str = "orrery_job_id";
/// The most experiments a dataset rule follows (the newest).
pub const MAX_DATASET_EXPERIMENTS: usize = 1_000;
/// The project evaluator runs are traced in.
pub const EVALUATORS_PROJECT: &str = "evaluators";

/// What a rule is attached to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleTargetKind {
    /// The runs of a project, as they arrive.
    Project,
    /// The runs of every experiment on a dataset, as they arrive.
    Dataset,
    /// Every run of one experiment, from its first.
    Experiment,
}

impl RuleTargetKind {
    /// Every kind.
    pub const ALL: [Self; 3] = [Self::Project, Self::Dataset, Self::Experiment];

    /// The stored and API name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Project => "project",
            Self::Dataset => "dataset",
            Self::Experiment => "experiment",
        }
    }

    /// The kind stored as `text`.
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == text)
    }
}

/// A rule's target.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RuleTarget {
    /// A project.
    Project(ProjectId),
    /// A dataset's experiments.
    Dataset(DatasetId),
    /// One experiment.
    Experiment(ProjectId),
}

impl RuleTarget {
    /// The kind.
    pub const fn kind(self) -> RuleTargetKind {
        match self {
            Self::Project(_) => RuleTargetKind::Project,
            Self::Dataset(_) => RuleTargetKind::Dataset,
            Self::Experiment(_) => RuleTargetKind::Experiment,
        }
    }

    /// The project of a project or experiment rule.
    pub const fn project_id(self) -> Option<ProjectId> {
        match self {
            Self::Project(id) | Self::Experiment(id) => Some(id),
            Self::Dataset(_) => None,
        }
    }

    /// The dataset of a dataset rule.
    pub const fn dataset_id(self) -> Option<DatasetId> {
        match self {
            Self::Dataset(id) => Some(id),
            Self::Project(_) | Self::Experiment(_) => None,
        }
    }
}

/// Whether a rule with `sampling_rate` evaluates `run_id`: the first 8
/// bytes of `SHA-256("orrery/rule-sample/v1" ‖ rule id ‖ run id)`, as a
/// big-endian fraction of 2^64, are below the rate. Deterministic, so
/// every scan of a run samples it alike.
pub fn sampled(rule_id: RuleId, run_id: RunId, sampling_rate: f64) -> bool {
    if sampling_rate >= 1.0 {
        return true;
    }
    let mut hash = Sha256::new();
    hash.update(b"orrery/rule-sample/v1");
    hash.update(rule_id.as_bytes());
    hash.update(run_id.as_bytes());
    let digest = hash.finalize();
    let mut head = [0_u8; 8];
    head.copy_from_slice(digest.get(..8).unwrap_or(&[0; 8]));
    #[allow(clippy::cast_precision_loss)]
    let fraction = u64::from_be_bytes(head) as f64 / 18_446_744_073_709_551_616.0;
    fraction < sampling_rate
}

/// The idempotency key of the job of `rule_id` evaluating `run_id` with
/// `evaluator_id`: online scans, settle scans and backfills share it, so a
/// run is evaluated once per rule and evaluator.
pub fn idempotency_key(
    rule_id: RuleId,
    run_id: RunId,
    evaluator_id: impl std::fmt::Display,
) -> String {
    format!("rule:{rule_id}:run:{run_id}:evaluator:{evaluator_id}")
}

/// Checks a rule's filter: within the filter limits and without
/// full-text search, which the scans cannot use.
pub fn validate_filter(filter: &RunFilter) -> Result<(), ValidationError> {
    filter.check_limits()?;
    if filter.any(&|node| matches!(node, RunFilter::Search(_))) {
        return Err(ValidationError::new(
            "filter",
            "rules cannot use full-text search",
        ));
    }
    Ok(())
}

/// The filter a rule scans with: its own (root runs when it has none),
/// runs that ended, and none that a job wrote.
pub fn scan_filter(filter: Option<&RunFilter>) -> RunFilter {
    let own = filter.cloned().unwrap_or(RunFilter::Compare {
        op: crate::filter::CompareOp::Eq,
        field: RunField::IsRoot,
        value: FilterValue::Bool(true),
    });
    RunFilter::And(vec![
        own,
        RunFilter::In {
            field: RunField::Status,
            values: vec![
                FilterValue::Status(RunStatus::Success),
                FilterValue::Status(RunStatus::Error),
            ],
            includes_null: false,
        },
        RunFilter::Not(Box::new(RunFilter::Metadata {
            key: JOB_METADATA_KEY.to_owned(),
            value: None,
        })),
    ])
}

/// A scan position over runs in receive order (`last_received_at`, then
/// start time and id). Settled missing-parent runs use the whole trace's
/// latest selected receive time as their scan time. Every logical run up
/// to the shared root/orphan position was scanned. Without `last`,
/// every run received at or before `received_at`; with it, those received
/// before and those received at `received_at` up to `last` (start time,
/// run id) in that order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RuleCursor {
    /// The receive time reached.
    pub received_at: Timestamp,
    /// The last run scanned at `received_at`, when a page ended there.
    pub last: Option<(Timestamp, RunId)>,
}

impl RuleCursor {
    /// Everything received at or before `received_at`.
    pub const fn at(received_at: Timestamp) -> Self {
        Self {
            received_at,
            last: None,
        }
    }

    /// The position after `run`, the last of a full page.
    pub fn after_run(run: &RunSummary) -> Option<Self> {
        Some(Self {
            received_at: run.last_received_at?,
            last: Some((run.start_time, run.id)),
        })
    }

    /// The `since` of the next changed-runs read: runs received after it
    /// may follow the cursor.
    pub const fn since(&self) -> Timestamp {
        match self.last {
            Some(_) => self.received_at.saturating_add_micros(-1),
            None => self.received_at,
        }
    }

    /// The `after` of the next changed-runs read.
    pub fn after(&self) -> Option<ChangedRunsCursor> {
        self.last.map(|(start_time, run_id)| ChangedRunsCursor {
            last_received_at: self.received_at,
            start_time,
            run_id,
        })
    }
}

/// Checks a sampling rate: in `(0, 1]`.
pub fn validate_sampling_rate(rate: f64) -> Result<(), ValidationError> {
    if rate.is_finite() && rate > 0.0 && rate <= 1.0 {
        Ok(())
    } else {
        Err(ValidationError::new(
            "sampling_rate",
            "must be above 0 and at most 1",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sampling_is_deterministic_and_near_the_rate() {
        let rule = RuleId::new_v7();
        let runs: Vec<RunId> = (0..20_000).map(|_| RunId::new_v7()).collect();
        let picked = runs.iter().filter(|r| sampled(rule, **r, 0.25)).count();
        assert!((4_500..=5_500).contains(&picked), "{picked}");
        for run in &runs[..100] {
            assert_eq!(sampled(rule, *run, 0.25), sampled(rule, *run, 0.25));
            // A higher rate keeps every run a lower rate picked.
            if sampled(rule, *run, 0.25) {
                assert!(sampled(rule, *run, 0.5));
            }
        }
        assert!(runs.iter().all(|r| sampled(rule, *r, 1.0)));
        let other = RuleId::new_v7();
        let differ = runs[..1_000]
            .iter()
            .filter(|r| sampled(rule, **r, 0.5) != sampled(other, **r, 0.5))
            .count();
        assert!(differ > 300, "{differ}");
    }

    #[test]
    fn sampling_follows_the_documented_hash() {
        let rule: RuleId = "01a17e76-9c64-738e-9cc4-e33934b7a2de".parse().unwrap();
        let run: RunId = "01a17e76-9c64-738e-9cc4-e33934b7a2df".parse().unwrap();
        let mut hash = Sha256::new();
        hash.update(b"orrery/rule-sample/v1");
        hash.update(rule.as_bytes());
        hash.update(run.as_bytes());
        let digest = hash.finalize();
        let head = u64::from_be_bytes(digest[..8].try_into().unwrap());
        #[allow(clippy::cast_precision_loss)]
        let fraction = head as f64 / 2_f64.powi(64);
        assert!(sampled(rule, run, fraction + 1e-9));
        assert!(!sampled(rule, run, fraction));
    }

    #[test]
    fn keys_filters_and_rates() {
        let rule: RuleId = "01a17e76-9c64-738e-9cc4-e33934b7a2de".parse().unwrap();
        let run: RunId = "01a17e76-9c64-738e-9cc4-e33934b7a2df".parse().unwrap();
        assert_eq!(
            idempotency_key(rule, run, "e1"),
            "rule:01a17e76-9c64-738e-9cc4-e33934b7a2de:run:01a17e76-9c64-738e-9cc4-e33934b7a2df:evaluator:e1"
        );
        assert!(validate_filter(&RunFilter::Search("x".to_owned())).is_err());
        let nested = RunFilter::Not(Box::new(RunFilter::Search("x".to_owned())));
        assert!(validate_filter(&nested).is_err());
        assert!(validate_filter(&RunFilter::HasTag("t".to_owned())).is_ok());
        let RunFilter::And(parts) = scan_filter(None) else {
            panic!("not an and")
        };
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0].field(), Some(RunField::IsRoot));
        for rate in [0.0, -1.0, 1.5, f64::NAN] {
            assert!(validate_sampling_rate(rate).is_err());
        }
        assert!(validate_sampling_rate(1.0).is_ok());
        for kind in RuleTargetKind::ALL {
            assert_eq!(RuleTargetKind::parse(kind.as_str()), Some(kind));
        }
        let project = ProjectId::new_v7();
        assert_eq!(RuleTarget::Project(project).project_id(), Some(project));
        assert_eq!(RuleTarget::Dataset(DatasetId::new_v7()).project_id(), None);
    }

    #[test]
    fn cursors_continue_after_their_last_run() {
        let at = Timestamp::from_micros(1_000);
        let whole = RuleCursor::at(at);
        assert_eq!(whole.since(), at);
        assert_eq!(whole.after(), None);
        let run = RunId::new_v7();
        let partial = RuleCursor {
            received_at: at,
            last: Some((Timestamp::from_micros(5), run)),
        };
        assert_eq!(partial.since(), Timestamp::from_micros(999));
        let after = partial.after().unwrap();
        assert_eq!(after.last_received_at, at);
        assert_eq!(after.run_id, run);
    }

    #[test]
    fn a_target_names_its_dataset() {
        let dataset = DatasetId::new_v7();
        assert_eq!(RuleTarget::Dataset(dataset).dataset_id(), Some(dataset));
        assert_eq!(RuleTarget::Project(ProjectId::new_v7()).dataset_id(), None);
        assert_eq!(
            RuleTarget::Experiment(ProjectId::new_v7()).dataset_id(),
            None
        );
    }

    #[test]
    fn the_cursor_after_a_run_is_its_receive_time_and_position() {
        let received = "2026-10-27T01:00:00Z";
        let mut run: RunSummary = serde_json::from_value(serde_json::json!({
            "id": RunId::new_v7(),
            "trace_id": crate::ids::TraceId::new_v7(),
            "project_id": ProjectId::new_v7(),
            "is_root": true,
            "status": "success",
            "start_time": "2026-10-27T00:00:00Z",
            "tags": [],
            "metadata": {},
            "event_count": 1,
            "last_received_at": received,
        }))
        .unwrap();
        assert_eq!(
            RuleCursor::after_run(&run),
            Some(RuleCursor {
                received_at: Timestamp::parse(received).unwrap(),
                last: Some((run.start_time, run.id)),
            })
        );
        run.last_received_at = None;
        assert_eq!(RuleCursor::after_run(&run), None);
    }
}
