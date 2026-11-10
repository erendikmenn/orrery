//! Feedback (`docs/contracts/data-model.md` section 10).
//!
//! Scores and annotations on runs, threads and projects. Writes are
//! idempotent by id: a create or update writes the complete row again with a
//! newer version, and a delete writes a tombstone.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::error::ValidationError;
use crate::ids::{FeedbackId, ProjectId, RunId, TraceId};
use crate::page::{default_page_size, validate_cursor, validate_limit};
use crate::patch::{self, Patch};
use crate::run::UnknownName;
use crate::time::Timestamp;

/// The longest feedback key.
pub const MAX_KEY_LEN: usize = 256;
/// The most run ids a feedback list query may name.
pub const MAX_QUERY_RUN_IDS: usize = 1_000;
/// The most keys a feedback list query may name.
pub const MAX_QUERY_KEYS: usize = 100;
/// The largest offset of a feedback list query (LangSmith's offset pages).
pub const MAX_QUERY_OFFSET: u32 = 1_000_000;
/// The most keys one target's feedback stats hold: those with the most
/// entries (then by key).
pub const MAX_STATS_KEYS: usize = 100;
/// The most values one key's stats count ([`KeyStats::values`]): the most
/// frequent (then by label).
pub const MAX_STATS_VALUES: usize = 20;
/// The longest value, as compact JSON text, that stats count under its
/// label ([`value_label`]); longer values (free text, LLM rationales) are
/// counted in `n` only.
pub const MAX_LABEL_BYTES: usize = 256;

/// What a feedback entry is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum FeedbackTarget {
    /// One run.
    Run = 1,
    /// A thread of a project.
    Thread = 2,
    /// A project as a whole (for example experiment summary scores).
    Project = 3,
}

impl FeedbackTarget {
    /// The storage code.
    pub const fn code(self) -> u8 {
        self as u8
    }

    /// The target with the given storage code, if any.
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::Run),
            2 => Some(Self::Thread),
            3 => Some(Self::Project),
            _ => None,
        }
    }
}

/// Who produced a feedback entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedbackSourceType {
    /// An API client (the default).
    Api,
    /// An evaluator.
    Model,
    /// A human, through orrery's UI or an annotation queue.
    App,
}

impl FeedbackSourceType {
    /// Every source type.
    pub const ALL: [Self; 3] = [Self::Api, Self::Model, Self::App];

    /// The stored name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Api => "api",
            Self::Model => "model",
            Self::App => "app",
        }
    }
}

impl fmt::Display for FeedbackSourceType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for FeedbackSourceType {
    type Err = UnknownName;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|source| source.as_str() == s)
            .ok_or(UnknownName)
    }
}

/// A score: a number, or a boolean (which counts as 1 or 0 in averages and
/// is returned as a boolean).
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Score {
    /// A boolean score.
    Bool(bool),
    /// A finite numeric score.
    Number(f64),
}

impl Score {
    /// The score as a number (`true` = 1, `false` = 0).
    pub const fn as_f64(self) -> f64 {
        match self {
            Self::Bool(true) => 1.0,
            Self::Bool(false) => 0.0,
            Self::Number(n) => n,
        }
    }

    /// Whether the score is a boolean.
    pub const fn is_bool(self) -> bool {
        matches!(self, Self::Bool(_))
    }

    /// The score stored as a number and a boolean flag.
    pub const fn from_stored(score: f64, is_bool: bool) -> Self {
        if is_bool {
            Self::Bool(score != 0.0)
        } else {
            Self::Number(score)
        }
    }
}

impl<'de> Deserialize<'de> for Score {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = Box::<serde_json::value::RawValue>::deserialize(deserializer)?;
        match crate::json::parse(raw.get()).map_err(serde::de::Error::custom)? {
            Value::Bool(value) => Ok(Self::Bool(value)),
            Value::Number(number) => number
                .as_f64()
                .filter(|n| n.is_finite())
                .map(Self::Number)
                .ok_or_else(|| serde::de::Error::custom("score must be finite")),
            _ => Err(serde::de::Error::custom(
                "score must be a boolean or finite number",
            )),
        }
    }
}

/// A stored feedback entry.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Feedback {
    /// Client-supplied or derived id.
    pub id: FeedbackId,
    /// What the feedback is about.
    pub target: FeedbackTarget,
    /// The target run (run feedback only).
    pub run_id: Option<RunId>,
    /// The target run's trace.
    pub trace_id: Option<TraceId>,
    /// The start time the feedback is filed under: the target run's
    /// identity start time when the run was stored at the first write,
    /// else the start time the client sent; `None` when not known (and for
    /// thread and project feedback).
    pub run_start_time: Option<Timestamp>,
    /// The project of the target. As stored, the project the feedback is
    /// filed under (the run's when it was stored at the first write, else
    /// the client's); reads fill it from the run when it was not known.
    /// Rewrites keep the stored value.
    pub project_id: Option<ProjectId>,
    /// The target thread (thread feedback only).
    pub thread_id: Option<String>,
    /// The metric name.
    pub key: String,
    /// The score.
    pub score: Option<Score>,
    /// Any JSON value (for example a category).
    #[serde(default, deserialize_with = "crate::json::deserialize_optional_value")]
    pub value: Option<Value>,
    /// A free-text comment.
    pub comment: Option<String>,
    /// A correction (any JSON value).
    #[serde(default, deserialize_with = "crate::json::deserialize_optional_value")]
    pub correction: Option<Value>,
    /// Who produced it.
    pub source_type: FeedbackSourceType,
    /// The user who gave it (human feedback).
    pub source_user_id: Option<String>,
    /// The user's display name.
    pub source_user_name: Option<String>,
    /// Source metadata (JSON object; annotation queues put `queue_id` and
    /// `item_id` here).
    #[serde(default, deserialize_with = "crate::json::deserialize_optional_value")]
    pub source_metadata: Option<Value>,
    /// The evaluator run that produced it.
    pub source_run_id: Option<RunId>,
    /// Pairwise experiment id.
    pub comparative_experiment_id: Option<Uuid>,
    /// Pairwise feedback group.
    pub feedback_group_id: Option<Uuid>,
    /// How the key is interpreted (JSON object).
    #[serde(default, deserialize_with = "crate::json::deserialize_optional_value")]
    pub feedback_config: Option<Value>,
    /// Free JSON object.
    #[serde(default, deserialize_with = "crate::json::deserialize_optional_value")]
    pub extra: Option<Value>,
    /// Flagged as an evaluator error.
    pub is_error: bool,
    /// Server time of the first write.
    pub created_at: Timestamp,
    /// Server time of the latest write.
    pub modified_at: Timestamp,
    /// The row version (a `seq`); newer writes have larger versions.
    #[serde(skip)]
    pub version: u64,
}

/// A feedback entry to create.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NewFeedback {
    /// The id (client-supplied, or generated by the caller).
    pub id: FeedbackId,
    /// The target run.
    pub run_id: Option<RunId>,
    /// The target run's trace.
    pub trace_id: Option<TraceId>,
    /// The target run's start time.
    pub run_start_time: Option<Timestamp>,
    /// The project of the target, or the target project.
    pub project_id: Option<ProjectId>,
    /// The target thread (requires `project_id`).
    pub thread_id: Option<String>,
    /// The metric name.
    pub key: String,
    /// The score.
    pub score: Option<Score>,
    /// Any JSON value.
    pub value: Option<Value>,
    /// A free-text comment.
    pub comment: Option<String>,
    /// A correction.
    pub correction: Option<Value>,
    /// Who produced it.
    pub source_type: FeedbackSourceType,
    /// The user who gave it.
    pub source_user_id: Option<String>,
    /// The user's display name.
    pub source_user_name: Option<String>,
    /// Source metadata (JSON object).
    pub source_metadata: Option<Value>,
    /// The evaluator run that produced it.
    pub source_run_id: Option<RunId>,
    /// Pairwise experiment id.
    pub comparative_experiment_id: Option<Uuid>,
    /// Pairwise feedback group.
    pub feedback_group_id: Option<Uuid>,
    /// How the key is interpreted.
    pub feedback_config: Option<Value>,
    /// Free JSON object.
    pub extra: Option<Value>,
    /// Flagged as an evaluator error.
    pub is_error: bool,
    /// When and under which version the entry is written, when the writer
    /// decides them (ingest: the request's receive time and `seq` block, so
    /// a replay of the archive writes the same rows); the store assigns
    /// both otherwise. Never read from or written to JSON: a client cannot
    /// choose it.
    #[serde(skip)]
    pub written: Option<FeedbackStamp>,
    /// Historical raw archive replay (mapping versions 1–3) ignored tombstones
    /// during create filing. Internal only; clients cannot select this policy.
    #[serde(skip)]
    pub legacy_filing: bool,
}

/// The time and version of a feedback write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FeedbackStamp {
    /// The write's time (`created_at` of a new entry, `modified_at`).
    pub at: Timestamp,
    /// The row version (a `seq`).
    pub version: u64,
}

impl NewFeedback {
    /// A minimal entry: `key` from the API, nothing else set.
    pub fn new(id: FeedbackId, key: impl Into<String>) -> Self {
        Self {
            id,
            run_id: None,
            trace_id: None,
            run_start_time: None,
            project_id: None,
            thread_id: None,
            key: key.into(),
            score: None,
            value: None,
            comment: None,
            correction: None,
            source_type: FeedbackSourceType::Api,
            source_user_id: None,
            source_user_name: None,
            source_metadata: None,
            source_run_id: None,
            comparative_experiment_id: None,
            feedback_group_id: None,
            feedback_config: None,
            extra: None,
            is_error: false,
            written: None,
            legacy_filing: false,
        }
    }

    /// The target: a run when `run_id` is set, else a thread when
    /// `thread_id` is set (which needs `project_id`), else the project
    /// (which needs `project_id`). Also checks the key.
    pub fn validate(&self) -> Result<FeedbackTarget, ValidationError> {
        if self.key.is_empty() || self.key.len() > MAX_KEY_LEN {
            return Err(ValidationError::new(
                "key",
                format!("must be 1 to {MAX_KEY_LEN} bytes"),
            ));
        }
        if self.run_id.is_some() {
            Ok(FeedbackTarget::Run)
        } else if self.thread_id.is_some() {
            if self.project_id.is_none() {
                return Err(ValidationError::new(
                    "project_id",
                    "is required for thread feedback",
                ));
            }
            Ok(FeedbackTarget::Thread)
        } else if self.project_id.is_some() {
            Ok(FeedbackTarget::Project)
        } else {
            Err(ValidationError::new(
                "run_id",
                "one of run_id, thread_id with project_id, or project_id is required",
            ))
        }
    }

    /// The stored row for this entry, first written at `now` with
    /// `version`.
    pub fn into_feedback(self, now: Timestamp, version: u64) -> Result<Feedback, ValidationError> {
        let target = self.validate()?;
        Ok(Feedback {
            id: self.id,
            target,
            run_id: self.run_id,
            trace_id: self.trace_id,
            run_start_time: self.run_start_time,
            project_id: self.project_id,
            thread_id: self.thread_id,
            key: self.key,
            score: self.score,
            value: self.value,
            comment: self.comment,
            correction: self.correction,
            source_type: self.source_type,
            source_user_id: self.source_user_id,
            source_user_name: self.source_user_name,
            source_metadata: self.source_metadata,
            source_run_id: self.source_run_id,
            comparative_experiment_id: self.comparative_experiment_id,
            feedback_group_id: self.feedback_group_id,
            feedback_config: self.feedback_config,
            extra: self.extra,
            is_error: self.is_error,
            created_at: now,
            modified_at: now,
            version,
        })
    }
}

/// A change of a stored feedback entry.
#[derive(Clone, Debug, PartialEq)]
pub enum FeedbackChange {
    /// Apply a merge patch.
    Update(FeedbackUpdate),
    /// Delete the entry.
    Delete,
}

/// A JSON Merge Patch of a feedback entry (`PATCH /feedback/{id}`).
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct FeedbackUpdate {
    /// New score.
    #[serde(default, deserialize_with = "patch::deserialize")]
    pub score: Patch<Score>,
    /// New value.
    #[serde(default, deserialize_with = "crate::json::deserialize_patch_value")]
    pub value: Patch<Value>,
    /// New comment.
    #[serde(default, deserialize_with = "patch::deserialize")]
    pub comment: Patch<String>,
    /// New correction.
    #[serde(default, deserialize_with = "crate::json::deserialize_patch_value")]
    pub correction: Patch<Value>,
}

impl FeedbackUpdate {
    /// Applies the patch to `feedback`. Does not touch the version or
    /// timestamps.
    pub fn apply(&self, feedback: &mut Feedback) {
        self.score.apply_to(&mut feedback.score);
        self.value.apply_to(&mut feedback.value);
        self.comment.apply_to(&mut feedback.comment);
        self.correction.apply_to(&mut feedback.correction);
    }
}

/// Statistics of one feedback key.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct KeyStats {
    /// Number of entries.
    pub n: u64,
    /// Mean score (booleans count as 1 or 0); `None` without scores.
    pub avg: Option<f64>,
    /// Count per value label ([`value_label`]): at most
    /// [`MAX_STATS_VALUES`], the most frequent.
    pub values: BTreeMap<String, u64>,
    /// Entries flagged as evaluator errors.
    pub errors: u64,
    /// Entries with a comment.
    pub comments: u64,
}

/// Feedback statistics per key.
pub type FeedbackStats = BTreeMap<String, KeyStats>;

/// Feedback statistics of a project.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ProjectFeedbackStats {
    /// Over the feedback on the project's runs.
    pub runs: FeedbackStats,
    /// Over the feedback on the project itself (experiment summary
    /// scores).
    pub project: FeedbackStats,
}

/// The label of a feedback value in [`KeyStats::values`]: a string as is,
/// other values as compact JSON; none for `null` and for a value whose
/// compact JSON text is longer than [`MAX_LABEL_BYTES`].
pub fn value_label(value: &Value) -> Option<String> {
    if value.is_null() {
        return None;
    }
    let text = value.to_string();
    if text.len() > MAX_LABEL_BYTES {
        return None;
    }
    match value {
        Value::String(label) => Some(label.clone()),
        _ => Some(text),
    }
}

/// The [`MAX_STATS_VALUES`] most frequent of `values` (then by label).
fn most_frequent(values: BTreeMap<String, u64>) -> BTreeMap<String, u64> {
    if values.len() <= MAX_STATS_VALUES {
        return values;
    }
    let mut counted: Vec<(String, u64)> = values.into_iter().collect();
    counted.sort_by(|(a, ca), (b, cb)| cb.cmp(ca).then_with(|| a.cmp(b)));
    counted.truncate(MAX_STATS_VALUES);
    counted.into_iter().collect()
}

/// Accumulates [`FeedbackStats`] from entries or pre-aggregated groups.
#[derive(Clone, Debug, Default)]
pub struct StatsAccumulator {
    keys: BTreeMap<String, Partial>,
}

#[derive(Clone, Debug, Default)]
struct Partial {
    n: u64,
    scored: u64,
    sum: f64,
    values: BTreeMap<String, u64>,
    errors: u64,
    comments: u64,
}

/// A group of `count` feedback entries of one key that share a value
/// label, with the aggregates the storage engine computed for them.
#[derive(Clone, Debug, PartialEq)]
pub struct StatsGroup<'a> {
    /// The key.
    pub key: &'a str,
    /// The value label shared by the group ([`value_label`]).
    pub value_label: Option<&'a str>,
    /// Number of entries.
    pub count: u64,
    /// Number of entries with a score.
    pub scored: u64,
    /// Sum of their scores.
    pub score_sum: f64,
    /// Entries flagged as errors.
    pub errors: u64,
    /// Entries with a non-empty comment.
    pub comments: u64,
}

impl StatsAccumulator {
    /// An empty accumulator.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds one entry.
    pub fn add(&mut self, feedback: &Feedback) {
        let label = feedback.value.as_ref().and_then(value_label);
        self.add_group(&StatsGroup {
            key: &feedback.key,
            value_label: label.as_deref(),
            count: 1,
            scored: u64::from(feedback.score.is_some()),
            score_sum: feedback.score.map_or(0.0, Score::as_f64),
            errors: u64::from(feedback.is_error),
            comments: u64::from(feedback.comment.as_deref().is_some_and(|c| !c.is_empty())),
        });
    }

    /// Adds a pre-aggregated group.
    pub fn add_group(&mut self, group: &StatsGroup<'_>) {
        let partial = self.keys.entry(group.key.to_owned()).or_default();
        partial.n += group.count;
        partial.scored += group.scored;
        partial.sum += group.score_sum;
        partial.errors += group.errors;
        partial.comments += group.comments;
        if let Some(label) = group.value_label {
            *partial.values.entry(label.to_owned()).or_default() += group.count;
        }
    }

    /// Counts `count` entries of `key` under the value label `label`; their
    /// other aggregates come with a group without a label.
    pub fn add_value(&mut self, key: &str, label: &str, count: u64) {
        let partial = self.keys.entry(key.to_owned()).or_default();
        *partial.values.entry(label.to_owned()).or_default() += count;
    }

    /// Whether nothing was added.
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// The statistics: the [`MAX_STATS_KEYS`] keys with the most entries,
    /// each with its [`MAX_STATS_VALUES`] most frequent values.
    pub fn finish(self) -> FeedbackStats {
        let mut keys: Vec<(String, Partial)> = self.keys.into_iter().collect();
        if keys.len() > MAX_STATS_KEYS {
            keys.sort_by(|(a, pa), (b, pb)| pb.n.cmp(&pa.n).then_with(|| a.cmp(b)));
            keys.truncate(MAX_STATS_KEYS);
        }
        keys.into_iter()
            .map(|(key, p)| {
                #[allow(clippy::cast_precision_loss)]
                let avg = (p.scored > 0).then(|| p.sum / p.scored as f64);
                let stats = KeyStats {
                    n: p.n,
                    avg,
                    values: most_frequent(p.values),
                    errors: p.errors,
                    comments: p.comments,
                };
                (key, stats)
            })
            .collect()
    }
}

/// A feedback list query (`GET /api/v1/feedback`).
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct FeedbackQuery {
    /// Feedback on these runs.
    #[serde(default)]
    pub run_ids: Vec<RunId>,
    /// Feedback on runs of this trace.
    pub trace_id: Option<TraceId>,
    /// Feedback in this project (on its runs, threads or the project).
    pub project_id: Option<ProjectId>,
    /// Feedback on this thread (requires `project_id`).
    pub thread_id: Option<String>,
    /// Only these keys.
    #[serde(default)]
    pub keys: Vec<String>,
    /// Only these sources.
    #[serde(default)]
    pub source_types: Vec<FeedbackSourceType>,
    /// The previous page's `next_cursor`.
    pub cursor: Option<String>,
    /// How many entries to skip (LangSmith's offset pages; not with a
    /// cursor).
    #[serde(default)]
    pub offset: u32,
    /// Page size.
    #[serde(default = "default_page_size")]
    pub limit: u32,
}

impl FeedbackQuery {
    /// A query for feedback on `run_ids`.
    pub fn for_runs(run_ids: Vec<RunId>) -> Self {
        Self {
            run_ids,
            trace_id: None,
            project_id: None,
            thread_id: None,
            keys: Vec::new(),
            source_types: Vec::new(),
            cursor: None,
            offset: 0,
            limit: default_page_size(),
        }
    }

    /// Checks that the query names what the feedback is about: at least
    /// one of `run_ids`, `trace_id`, `project_id` or `thread_id` (the
    /// orrery API's lists; LangSmith's may list a whole workspace).
    pub fn require_target(&self) -> Result<(), ValidationError> {
        if self.run_ids.is_empty()
            && self.trace_id.is_none()
            && self.project_id.is_none()
            && self.thread_id.is_none()
        {
            return Err(ValidationError::new(
                "run_id",
                "one of run_id, trace_id, project_id or thread_id is required",
            ));
        }
        Ok(())
    }

    /// Checks the query: `thread_id` needs `project_id`; bounded lists,
    /// limit, offset and cursor, and not both an offset and a cursor.
    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.offset > MAX_QUERY_OFFSET {
            return Err(ValidationError::new(
                "offset",
                format!("must be at most {MAX_QUERY_OFFSET}"),
            ));
        }
        if self.offset > 0 && self.cursor.is_some() {
            return Err(ValidationError::new(
                "offset",
                "cannot be combined with a cursor",
            ));
        }
        if self.thread_id.is_some() && self.project_id.is_none() {
            return Err(ValidationError::new(
                "project_id",
                "is required with thread_id",
            ));
        }
        if self.run_ids.len() > MAX_QUERY_RUN_IDS {
            return Err(ValidationError::new(
                "run_id",
                format!("at most {MAX_QUERY_RUN_IDS} run ids"),
            ));
        }
        if self.keys.len() > MAX_QUERY_KEYS {
            return Err(ValidationError::new(
                "key",
                format!("at most {MAX_QUERY_KEYS} keys"),
            ));
        }
        validate_limit(self.limit)?;
        validate_cursor(self.cursor.as_deref())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn id(n: u128) -> FeedbackId {
        FeedbackId::from_uuid(Uuid::from_u128(n))
    }

    #[test]
    fn callers_cannot_select_historical_filing() {
        let entry = NewFeedback::new(FeedbackId::new_v7(), "quality");
        let mut wire = serde_json::to_value(&entry).unwrap();
        assert!(wire.get("legacy_filing").is_none());
        wire["legacy_filing"] = json!(true);
        let decoded: NewFeedback = serde_json::from_value(wire).unwrap();
        assert!(!decoded.legacy_filing);
    }

    #[test]
    fn scores_keep_their_type() {
        assert_eq!(
            serde_json::from_str::<Score>("true").unwrap(),
            Score::Bool(true)
        );
        assert_eq!(
            serde_json::from_str::<Score>("0.5").unwrap(),
            Score::Number(0.5)
        );
        assert_eq!(
            serde_json::from_str::<Score>("1").unwrap(),
            Score::Number(1.0)
        );
        assert!(serde_json::from_str::<Score>("\"1\"").is_err());
        assert!(serde_json::from_str::<Score>("1e400").is_err());
        assert!(
            serde_json::from_str::<Score>(r#"{"$serde_json::private::Number":"0.5"}"#).is_err()
        );
        assert_eq!(serde_json::to_string(&Score::Bool(false)).unwrap(), "false");
        assert_eq!(serde_json::to_string(&Score::Number(0.25)).unwrap(), "0.25");
        assert_eq!(Score::from_stored(1.0, true), Score::Bool(true));
        assert_eq!(Score::from_stored(0.0, true), Score::Bool(false));
        assert_eq!(Score::from_stored(0.0, false), Score::Number(0.0));
        assert!((Score::Bool(true).as_f64() - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn targets_follow_the_ids_given() {
        let mut new = NewFeedback::new(id(1), "correctness");
        assert!(new.validate().is_err());
        new.project_id = Some(ProjectId::from_uuid(Uuid::from_u128(2)));
        assert_eq!(new.validate(), Ok(FeedbackTarget::Project));
        new.thread_id = Some("t".to_owned());
        assert_eq!(new.validate(), Ok(FeedbackTarget::Thread));
        new.run_id = Some(RunId::from_uuid(Uuid::from_u128(3)));
        assert_eq!(new.validate(), Ok(FeedbackTarget::Run));

        let mut thread_only = NewFeedback::new(id(1), "k");
        thread_only.thread_id = Some("t".to_owned());
        assert_eq!(thread_only.validate().unwrap_err().field, "project_id");
        assert_eq!(
            NewFeedback::new(id(1), "").validate().unwrap_err().field,
            "key"
        );
        assert!(NewFeedback::new(id(1), "k".repeat(257)).validate().is_err());

        let row = new.into_feedback(Timestamp::from_micros(5), 42).unwrap();
        assert_eq!(row.target, FeedbackTarget::Run);
        assert_eq!(row.created_at, row.modified_at);
        assert_eq!(row.version, 42);
        for target in [
            FeedbackTarget::Run,
            FeedbackTarget::Thread,
            FeedbackTarget::Project,
        ] {
            assert_eq!(FeedbackTarget::from_code(target.code()), Some(target));
        }
        assert_eq!("model".parse(), Ok(FeedbackSourceType::Model));
        assert_eq!("human".parse::<FeedbackSourceType>(), Err(UnknownName));
    }

    #[test]
    fn updates_follow_json_merge_patch() {
        let mut row = NewFeedback::new(id(1), "k");
        row.project_id = Some(ProjectId::from_uuid(Uuid::from_u128(2)));
        row.comment = Some("keep".to_owned());
        row.value = Some(json!("good"));
        let mut row = row.into_feedback(Timestamp::UNIX_EPOCH, 1).unwrap();

        let patch: FeedbackUpdate =
            serde_json::from_value(json!({"score": 0.5, "value": null})).unwrap();
        assert_eq!(patch.comment, Patch::Unchanged);
        assert_eq!(patch.value, Patch::Clear);
        patch.apply(&mut row);
        assert_eq!(row.score, Some(Score::Number(0.5)));
        assert_eq!(row.value, None);
        assert_eq!(row.comment.as_deref(), Some("keep"));

        let clear: FeedbackUpdate = serde_json::from_value(json!({"comment": null})).unwrap();
        clear.apply(&mut row);
        assert_eq!(row.comment, None);
        assert_eq!(row.score, Some(Score::Number(0.5)));
    }

    #[test]
    fn stats_count_short_values_and_the_busiest_keys_only() {
        // Long values (free text) are counted in n, under no label.
        assert_eq!(
            value_label(&json!("x".repeat(MAX_LABEL_BYTES - 2))).map(|l| l.len()),
            Some(MAX_LABEL_BYTES - 2)
        );
        assert_eq!(value_label(&json!("x".repeat(MAX_LABEL_BYTES - 1))), None);
        assert_eq!(value_label(&json!([1, 2])).as_deref(), Some("[1,2]"));
        assert_eq!(value_label(&Value::Null), None);
        let mut acc = StatsAccumulator::new();
        for value in 0..(MAX_STATS_VALUES as u64 + 5) {
            let group = StatsGroup {
                key: "many",
                value_label: None,
                count: value + 1,
                scored: 0,
                score_sum: 0.0,
                errors: 0,
                comments: 0,
            };
            acc.add_group(&group);
            acc.add_value("many", &format!("v{value:03}"), value + 1);
        }
        for key in 0..MAX_STATS_KEYS {
            acc.add_group(&StatsGroup {
                key: &format!("k{key:03}"),
                value_label: Some("x"),
                count: 1,
                scored: 0,
                score_sum: 0.0,
                errors: 0,
                comments: 0,
            });
        }
        let stats = acc.finish();
        // The busiest keys win, then by name: "many" and k000..k098.
        assert_eq!(stats.len(), MAX_STATS_KEYS);
        assert!(stats.contains_key("many") && !stats.contains_key("k099"));
        let many = &stats["many"];
        assert_eq!(many.values.len(), MAX_STATS_VALUES);
        // The most frequent values win.
        assert!(!many.values.contains_key("v004") && many.values.contains_key("v005"));
        assert_eq!(many.values["v024"], 25);
    }

    #[test]
    fn stats_aggregate_per_key() {
        let mut acc = StatsAccumulator::new();
        assert!(acc.is_empty());
        let base = NewFeedback {
            project_id: Some(ProjectId::from_uuid(Uuid::from_u128(2))),
            ..NewFeedback::new(id(1), "quality")
        };
        let entries = [
            NewFeedback {
                score: Some(Score::Bool(true)),
                value: Some(json!("good")),
                ..base.clone()
            },
            NewFeedback {
                score: Some(Score::Number(0.0)),
                value: Some(json!("bad")),
                comment: Some("meh".into()),
                ..base.clone()
            },
            NewFeedback {
                value: Some(json!("good")),
                is_error: true,
                comment: Some(String::new()),
                ..base.clone()
            },
            NewFeedback {
                value: Some(json!({"label": 1})),
                ..NewFeedback::new(id(2), "other")
            },
        ];
        for entry in entries {
            let mut entry = entry;
            entry.project_id = base.project_id;
            acc.add(&entry.into_feedback(Timestamp::UNIX_EPOCH, 1).unwrap());
        }
        acc.add_group(&StatsGroup {
            key: "quality",
            value_label: None,
            count: 2,
            scored: 2,
            score_sum: 2.0,
            errors: 0,
            comments: 1,
        });
        let stats = acc.finish();
        let quality = &stats["quality"];
        assert_eq!(quality.n, 5);
        assert_eq!(quality.avg, Some(0.75));
        assert_eq!(
            quality.values,
            BTreeMap::from([("bad".into(), 1), ("good".into(), 2)])
        );
        assert_eq!(quality.errors, 1);
        assert_eq!(quality.comments, 2);
        assert_eq!(stats["other"].avg, None);
        assert_eq!(
            stats["other"].values,
            BTreeMap::from([(r#"{"label":1}"#.into(), 1)])
        );
        assert_eq!(value_label(&Value::Null), None);
        assert_eq!(value_label(&json!(3)), Some("3".to_owned()));
    }

    #[test]
    fn list_queries_are_validated() {
        let mut query = FeedbackQuery::for_runs(Vec::new());
        assert!(query.validate().is_ok(), "a workspace's feedback");
        assert_eq!(query.require_target().unwrap_err().field, "run_id");
        query.offset = MAX_QUERY_OFFSET + 1;
        assert_eq!(query.validate().unwrap_err().field, "offset");
        query.offset = 100;
        query.cursor = Some("fb1.e30".to_owned());
        assert_eq!(query.validate().unwrap_err().field, "offset");
        query.offset = 0;
        query.cursor = None;
        query.thread_id = Some("t".to_owned());
        assert_eq!(query.validate().unwrap_err().field, "project_id");
        query.project_id = Some(ProjectId::from_uuid(Uuid::from_u128(1)));
        assert!(query.validate().is_ok());
        assert!(query.require_target().is_ok());
        query.limit = 0;
        assert_eq!(query.validate().unwrap_err().field, "limit");
        let query: FeedbackQuery = serde_json::from_value(json!({
            "run_ids": ["01a17e76-9c64-738e-9cc4-e33934b7a2de"],
            "source_types": ["model"]
        }))
        .unwrap();
        assert_eq!(query.limit, 50);
        assert!(query.validate().is_ok());
    }

    #[test]
    fn scores_and_sources_read_as_they_are() {
        assert_eq!(
            "model".parse::<FeedbackSourceType>().unwrap().to_string(),
            "model"
        );
        assert!(Score::from_stored(1.0, true).is_bool());
        assert!(!Score::from_stored(1.0, false).is_bool());
        let mut longest = NewFeedback::new(id(1), "k".repeat(MAX_KEY_LEN));
        longest.project_id = Some(ProjectId::from_uuid(Uuid::from_u128(2)));
        assert!(longest.validate().is_ok());
    }

    #[test]
    fn stats_count_only_written_comments() {
        let base = NewFeedback {
            project_id: Some(ProjectId::from_uuid(Uuid::from_u128(2))),
            ..NewFeedback::new(id(1), "quality")
        };
        let mut acc = StatsAccumulator::new();
        for comment in ["a", "b", ""] {
            let row = NewFeedback {
                comment: Some(comment.to_owned()),
                ..base.clone()
            }
            .into_feedback(Timestamp::from_micros(5), 1)
            .unwrap();
            acc.add(&row);
        }
        assert!(!acc.is_empty());
        assert_eq!(acc.finish()["quality"].comments, 2);
    }

    #[test]
    fn a_query_may_name_a_trace_and_stops_at_its_limits() {
        let mut query = FeedbackQuery::for_runs(Vec::new());
        query.trace_id = Some(TraceId::new_v7());
        assert!(query.require_target().is_ok());
        query.trace_id = None;
        query.offset = MAX_QUERY_OFFSET;
        assert!(query.validate().is_ok());
        query.offset = 5;
        assert!(query.validate().is_ok());
        query.offset = 0;
        query.cursor = Some("fb1.e30".to_owned());
        assert!(query.validate().is_ok());
        query.cursor = None;
        query.run_ids = vec![RunId::new_v7(); MAX_QUERY_RUN_IDS];
        assert!(query.validate().is_ok());
        query.run_ids = vec![RunId::new_v7(); MAX_QUERY_RUN_IDS + 1];
        assert_eq!(query.validate().unwrap_err().field, "run_id");
        query.run_ids = Vec::new();
        query.keys = vec!["k".to_owned(); MAX_QUERY_KEYS];
        assert!(query.validate().is_ok());
        query.keys = vec!["k".to_owned(); MAX_QUERY_KEYS + 1];
        assert_eq!(query.validate().unwrap_err().field, "key");
    }
}
