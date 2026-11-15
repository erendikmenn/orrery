//! Run queries (`api/openapi.yaml`, `RunQuery`) and the "changed since"
//! query of rule watermarks and live views.
//!
//! Every query is bounded: runs queries by a time range of `start_time`,
//! changed-runs queries by a receive-time watermark.

use serde::{Deserialize, Serialize};

use crate::error::ValidationError;
use crate::filter::{RunFilter, validate_search};
use crate::ids::{ProjectId, RunId};
use crate::page::{Page, default_page_size, validate_cursor, validate_limit};
use crate::run::RunSummary;
use crate::time::Timestamp;

/// The most projects one runs query may name.
pub const MAX_QUERY_PROJECTS: usize = 50;
/// The most runs one changed-runs query returns.
pub const MAX_CHANGED_RUNS: u32 = 10_000;
/// The most projects one changed-runs query reads.
pub const MAX_CHANGED_PROJECTS: usize = 1_000;

/// A half-open range `[from, to)` of run `start_time`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeRange {
    /// Inclusive start.
    pub from: Timestamp,
    /// Exclusive end.
    pub to: Timestamp,
}

impl TimeRange {
    /// Checks that `from < to`.
    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.from < self.to {
            Ok(())
        } else {
            Err(ValidationError::new("time_range.to", "must be after from"))
        }
    }

    /// Whether `time` lies in the range.
    pub fn contains(&self, time: Timestamp) -> bool {
        self.from <= time && time < self.to
    }
}

/// A sortable run field.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortField {
    /// Identity start time (the default).
    #[default]
    StartTime,
    /// Latency.
    LatencyMs,
    /// Total tokens.
    TotalTokens,
    /// Total cost.
    TotalCost,
    /// Name.
    Name,
}

impl SortField {
    /// The field name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::StartTime => "start_time",
            Self::LatencyMs => "latency_ms",
            Self::TotalTokens => "total_tokens",
            Self::TotalCost => "total_cost",
            Self::Name => "name",
        }
    }
}

/// A sort direction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortDirection {
    /// Ascending.
    Asc,
    /// Descending (the default).
    #[default]
    Desc,
}

/// The order of a runs query. Ties are broken by `start_time` and then the
/// run id (by its bytes, as [`crate::ids::RunId`] compares), in the same
/// direction; runs without a value of the sort field come last in both
/// directions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RunSort {
    /// The field.
    #[serde(default)]
    pub field: SortField,
    /// The direction.
    #[serde(default)]
    pub direction: SortDirection,
}

const fn yes() -> bool {
    true
}

/// A runs query (`POST /api/v1/runs/query`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunQuery {
    /// The projects to search (1 to 50).
    pub project_ids: Vec<ProjectId>,
    /// The range of `start_time`.
    pub time_range: TimeRange,
    /// A filter on the merged state.
    #[serde(default)]
    pub filter: Option<RunFilter>,
    /// Full-text search over inputs, outputs and error.
    #[serde(default)]
    pub search: Option<String>,
    /// Root runs only.
    #[serde(default)]
    pub root_only: bool,
    /// The order.
    #[serde(default)]
    pub sort: RunSort,
    /// Attach feedback statistics to each run.
    #[serde(default = "yes")]
    pub include_feedback_stats: bool,
    /// The previous page's `next_cursor`.
    #[serde(default)]
    pub cursor: Option<String>,
    /// Page size.
    #[serde(default = "default_page_size")]
    pub limit: u32,
}

impl RunQuery {
    /// A query over `project_ids` in `time_range` with defaults otherwise.
    pub fn new(project_ids: Vec<ProjectId>, time_range: TimeRange) -> Self {
        Self {
            project_ids,
            time_range,
            filter: None,
            search: None,
            root_only: false,
            sort: RunSort::default(),
            include_feedback_stats: true,
            cursor: None,
            limit: default_page_size(),
        }
    }

    /// Checks the query as a whole.
    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.project_ids.is_empty() || self.project_ids.len() > MAX_QUERY_PROJECTS {
            return Err(ValidationError::new(
                "project_ids",
                format!("must name 1 to {MAX_QUERY_PROJECTS} projects"),
            ));
        }
        self.time_range.validate()?;
        if let Some(filter) = &self.filter {
            filter.check_limits()?;
        }
        if let Some(search) = &self.search {
            validate_search("search", search)?;
        }
        validate_limit(self.limit)?;
        validate_cursor(self.cursor.as_deref())
    }
}

/// A page of runs.
pub type RunPage = Page<RunSummary>;

/// The position after which a changed-runs query continues.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangedRunsCursor {
    /// The receive position: the run's `last_received_at` for changed runs,
    /// or the latest selected receive time of its trace for settled orphans.
    /// The orphan's summary keeps its own `last_received_at`.
    pub last_received_at: Timestamp,
    /// The last returned run's start time.
    pub start_time: Timestamp,
    /// The last returned run's id.
    pub run_id: RunId,
}

impl ChangedRunsCursor {
    /// The cursor after `run`.
    pub fn after(run: &RunSummary) -> Option<Self> {
        Some(Self {
            last_received_at: run.last_received_at?,
            start_time: run.start_time,
            run_id: run.id,
        })
    }
}

/// The runs of a project that received an event after a watermark, in
/// receive order (`last_received_at`, then start time and id). Serves rule
/// watermarks, live views and zombie sweeps.
#[derive(Clone, Debug, PartialEq)]
pub struct ChangedRunsQuery {
    /// The projects (1 to [`MAX_CHANGED_PROJECTS`]).
    pub project_ids: Vec<ProjectId>,
    /// Runs whose latest event was received after this time (exclusive).
    pub since: Timestamp,
    /// ... and at or before this time (inclusive), if given: rules leave a
    /// grace period so late updates are seen.
    pub until: Option<Timestamp>,
    /// A filter on the merged state.
    pub filter: Option<RunFilter>,
    /// Continue strictly after this position of a previous page.
    pub after: Option<ChangedRunsCursor>,
    /// The most runs to return (1 to [`MAX_CHANGED_RUNS`]).
    pub limit: u32,
}

impl ChangedRunsQuery {
    /// The runs of `project_id` changed after `since`, at most `limit`.
    pub fn new(project_id: ProjectId, since: Timestamp, limit: u32) -> Self {
        Self::of_projects(vec![project_id], since, limit)
    }

    /// The runs of `project_ids` changed after `since`, at most `limit`.
    pub fn of_projects(project_ids: Vec<ProjectId>, since: Timestamp, limit: u32) -> Self {
        Self {
            project_ids,
            since,
            until: None,
            filter: None,
            after: None,
            limit,
        }
    }

    /// Checks the query.
    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.project_ids.is_empty() || self.project_ids.len() > MAX_CHANGED_PROJECTS {
            return Err(ValidationError::new(
                "project_ids",
                format!("must name 1 to {MAX_CHANGED_PROJECTS} projects"),
            ));
        }
        if !(1..=MAX_CHANGED_RUNS).contains(&self.limit) {
            return Err(ValidationError::new(
                "limit",
                format!("must be between 1 and {MAX_CHANGED_RUNS}"),
            ));
        }
        if let Some(until) = self.until
            && until <= self.since
        {
            return Err(ValidationError::new("until", "must be after since"));
        }
        if let Some(filter) = &self.filter {
            filter.check_limits()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use uuid::Uuid;

    use super::*;

    fn range() -> TimeRange {
        TimeRange {
            from: Timestamp::from_micros(0),
            to: Timestamp::from_micros(10),
        }
    }

    #[test]
    fn parses_the_openapi_body_with_defaults() {
        let query: RunQuery = serde_json::from_value(json!({
            "project_ids": ["01a17e76-9c64-738e-9cc4-e33934b7a2de"],
            "time_range": {"from": "2026-10-27T00:00:00Z", "to": "2026-10-28T00:00:00Z"},
            "filter": {"op": "eq", "field": "run_type", "value": "llm"},
            "sort": {"field": "latency_ms"}
        }))
        .unwrap();
        assert_eq!(query.limit, 50);
        assert!(query.include_feedback_stats);
        assert!(!query.root_only);
        assert_eq!(query.sort.field, SortField::LatencyMs);
        assert_eq!(query.sort.direction, SortDirection::Desc);
        assert!(query.validate().is_ok());
        assert_eq!(SortField::TotalCost.as_str(), "total_cost");
    }

    #[test]
    fn invalid_queries_are_rejected() {
        let project = ProjectId::from_uuid(Uuid::from_u128(1));
        let mut query = RunQuery::new(Vec::new(), range());
        assert_eq!(query.validate().unwrap_err().field, "project_ids");
        query.project_ids = vec![project; 51];
        assert_eq!(query.validate().unwrap_err().field, "project_ids");
        query.project_ids = vec![project];
        assert!(query.validate().is_ok());
        query.time_range.to = query.time_range.from;
        assert_eq!(query.validate().unwrap_err().field, "time_range.to");
        query.time_range = range();
        query.search = Some("??".to_owned());
        assert_eq!(query.validate().unwrap_err().field, "search");
        query.search = None;
        query.limit = 500;
        assert_eq!(query.validate().unwrap_err().field, "limit");
        query.limit = 10;
        query.cursor = Some(String::new());
        assert_eq!(query.validate().unwrap_err().field, "cursor");
    }

    #[test]
    fn time_ranges_are_half_open() {
        assert!(range().contains(Timestamp::from_micros(0)));
        assert!(!range().contains(Timestamp::from_micros(10)));
    }

    #[test]
    fn changed_runs_queries_are_bounded() {
        let project = ProjectId::from_uuid(Uuid::from_u128(1));
        let mut query = ChangedRunsQuery::new(project, Timestamp::from_micros(5), 100);
        assert!(query.validate().is_ok());
        query.until = Some(Timestamp::from_micros(5));
        assert_eq!(query.validate().unwrap_err().field, "until");
        query.until = None;
        query.limit = 0;
        assert!(query.validate().is_err());
        query.limit = MAX_CHANGED_RUNS + 1;
        assert!(query.validate().is_err());
        query.limit = 1;
        query.project_ids.clear();
        assert_eq!(query.validate().unwrap_err().field, "project_ids");
        query.project_ids = vec![project; MAX_CHANGED_PROJECTS + 1];
        assert!(query.validate().is_err());
    }

    #[test]
    fn query_project_lists_may_fill_their_limits() {
        let project = ProjectId::from_uuid(Uuid::from_u128(1));
        let mut runs = RunQuery::new(vec![project; MAX_QUERY_PROJECTS], range());
        assert!(runs.validate().is_ok());
        runs.project_ids.push(project);
        assert_eq!(runs.validate().unwrap_err().field, "project_ids");
        let changed = ChangedRunsQuery::of_projects(
            vec![project; MAX_CHANGED_PROJECTS],
            Timestamp::from_micros(5),
            1,
        );
        assert!(changed.validate().is_ok());
    }

    fn run_received_at(last_received_at: Option<&str>) -> RunSummary {
        serde_json::from_value(json!({
            "id": Uuid::from_u128(1),
            "trace_id": Uuid::from_u128(2),
            "project_id": Uuid::from_u128(3),
            "is_root": true,
            "status": "success",
            "start_time": "2026-10-27T00:00:00Z",
            "tags": [],
            "metadata": {},
            "event_count": 1,
            "last_received_at": last_received_at,
        }))
        .unwrap()
    }

    #[test]
    fn a_changed_runs_cursor_follows_a_received_run() {
        assert_eq!(ChangedRunsCursor::after(&run_received_at(None)), None);
        let received = "2026-10-27T01:00:00Z";
        let run = run_received_at(Some(received));
        assert_eq!(
            ChangedRunsCursor::after(&run),
            Some(ChangedRunsCursor {
                last_received_at: Timestamp::parse(received).unwrap(),
                start_time: run.start_time,
                run_id: run.id,
            })
        );
    }
}
