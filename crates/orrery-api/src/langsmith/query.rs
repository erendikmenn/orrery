//! `POST /langsmith/runs/query` (`docs/contracts/langsmith-compat.md`
//! section 9): `list_runs` / `listRuns`, and `evaluate()` on an existing
//! experiment.
//!
//! The body names the runs by project (`session`), by id, by trace or by
//! parent, narrowed by `run_type`, `reference_example`, `is_root`,
//! `error`, `start_time`, `query` (full-text search) and `filter`
//! (LangSmith's filter language, [`orrery_core::langsmith_filter`]). It
//! becomes one runs query of the trace store, whose start-time range
//! comes from what was named: a project's runs start at most
//! `ORRERY_INGEST_MAX_START_AGE_DAYS` before it was created (ingest
//! refuses older ones) and at most `ORRERY_INGEST_MAX_START_AHEAD_HOURS`
//! after now; runs named by id or trace have stored start times.
//!
//! Rows are full `Run`s with the selected fields (`select`): payloads come
//! from the runs' full state, read for the whole page at once, and
//! `dotted_order` is derived for runs that store none from their traces,
//! also read at once. Offloaded payloads are fetched from the blob store;
//! a page stops early when they would exceed [`PAGE_PAYLOAD_BYTES`] (its
//! cursor continues after the last run returned).

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, Uri};
use axum::response::{IntoResponse as _, Response};
use futures_util::StreamExt as _;
use orrery_core::error::{ErrorCode, HasErrorCode as _, ValidationError};
use orrery_core::filter::{
    CompareOp, FilterValue, MAX_IN_VALUES, RunField, RunFilter, validate_search,
};
use orrery_core::ids::{ExampleId, ProjectId, RunId, TraceId, WorkspaceScope};
use orrery_core::query::{
    MAX_QUERY_PROJECTS, RunPage, RunQuery, RunSort, SortDirection, SortField, TimeRange,
};
use orrery_core::run::{RunDetail, RunSummary};
use orrery_core::time::Timestamp;
use orrery_storage::{MAX_TRACE_LOOKUP, RunKey, StorageError, StoredIdentity};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::auth::{LangSmithApi, Tenant};
use crate::error::LangSmithError;
use crate::langsmith::request::LangSmithJson;
use crate::langsmith::runs::{RunSource, Selection, payload_of, request_base, run_json};
use crate::state::AppState;

/// The largest page (the SDKs ask for at most 100).
pub const MAX_PAGE: u32 = 100;

/// The most bytes of offloaded payloads one page fetches; a page stops
/// before the run that would exceed it (it holds at least one run).
pub const PAGE_PAYLOAD_BYTES: u64 = 64 << 20;

/// How many runs of a page are assembled at once (blob fetches).
const ASSEMBLY_CONCURRENCY: usize = 8;

/// Memory a payload takes per byte while a read assembles it: its text,
/// the JSON value parsed from it and its share of the serialized
/// response.
pub const PAYLOAD_EXPANSION: u64 = 3;

/// The most bytes an inline payload holds (larger ones are offloaded).
const INLINE_PAYLOAD_BYTES: u64 = 64 * 1024;

/// The answer to a read that finds no room in the read budget.
pub fn read_busy() -> LangSmithError {
    LangSmithError::new(
        ErrorCode::Overloaded,
        "orrery is busy reading other runs' payloads; retry later",
    )
}

/// One value or a list (the SDKs send lists; other clients one value).
#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
pub enum OneOrMany<T> {
    /// A list.
    Many(Vec<T>),
    /// One value.
    One(T),
}

impl<T> OneOrMany<T> {
    fn into_vec(self) -> Vec<T> {
        match self {
            Self::Many(values) => values,
            Self::One(value) => vec![value],
        }
    }
}

/// The body of `POST /runs/query`. Unknown keys are ignored.
#[derive(Debug, Default, Deserialize)]
pub struct RunsQueryBody {
    #[serde(default)]
    session: Option<OneOrMany<ProjectId>>,
    #[serde(default)]
    id: Option<OneOrMany<RunId>>,
    #[serde(default)]
    trace: Option<TraceId>,
    #[serde(default)]
    parent_run: Option<RunId>,
    #[serde(default)]
    run_type: Option<String>,
    #[serde(default)]
    reference_example: Option<OneOrMany<ExampleId>>,
    #[serde(default)]
    is_root: Option<bool>,
    #[serde(default)]
    error: Option<bool>,
    #[serde(default)]
    start_time: Option<Timestamp>,
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    filter: Option<String>,
    #[serde(default)]
    trace_filter: Option<String>,
    #[serde(default)]
    tree_filter: Option<String>,
    #[serde(default)]
    select: Option<Vec<String>>,
    #[serde(default)]
    limit: Option<u32>,
    #[serde(default)]
    cursor: Option<String>,
    #[serde(default)]
    order: Option<String>,
    #[serde(default)]
    execution_order: Option<u32>,
}

fn bad_request(message: impl Into<String>) -> LangSmithError {
    LangSmithError::new(ErrorCode::InvalidRequest, message)
}

fn invalid(error: &ValidationError) -> LangSmithError {
    bad_request(error.to_string())
}

fn store_error(error: &StorageError) -> LangSmithError {
    match error {
        StorageError::Invalid(validation) => invalid(validation),
        StorageError::InvalidCursor => bad_request("cursor: is not a cursor of this query"),
        StorageError::CursorVersionUnsupported => {
            bad_request("cursor: comes from a newer orrery version; restart from the first page")
        }
        other => {
            tracing::warn!(error = %other, "a LangSmith runs query failed");
            let detail = match other.error_code() {
                ErrorCode::Unavailable => "the trace store is unavailable; retry later",
                _ => "internal error",
            };
            LangSmithError::new(other.error_code(), detail)
        }
    }
}

/// The filters the body's plain fields mean (everything but the scope).
fn body_filters(body: &RunsQueryBody) -> Result<Vec<RunFilter>, LangSmithError> {
    for (name, value) in [
        ("trace_filter", &body.trace_filter),
        ("tree_filter", &body.tree_filter),
    ] {
        if value.as_deref().is_some_and(|text| !text.trim().is_empty()) {
            return Err(bad_request(format!("{name} is not supported")));
        }
    }
    let mut filters = Vec::new();
    let eq = |field, value| RunFilter::Compare {
        op: CompareOp::Eq,
        field,
        value,
    };
    if let Some(run_type) = &body.run_type {
        filters.push(eq(RunField::RunType, FilterValue::Text(run_type.clone())));
    }
    if let Some(examples) = body.reference_example.clone() {
        let values: Vec<FilterValue> = examples
            .into_vec()
            .into_iter()
            .map(|id| FilterValue::Id(id.as_uuid()))
            .collect();
        if !values.is_empty() {
            filters.push(RunFilter::In {
                field: RunField::ReferenceExampleId,
                values,
                includes_null: false,
            });
        }
    }
    let root = body
        .is_root
        .or((body.execution_order == Some(1)).then_some(true));
    if let Some(root) = root {
        filters.push(eq(RunField::IsRoot, FilterValue::Bool(root)));
    }
    if let Some(failed) = body.error {
        filters.push(RunFilter::IsNull {
            field: RunField::Error,
            is_null: !failed,
        });
    }
    if let Some(parent) = body.parent_run {
        filters.push(eq(RunField::ParentRunId, FilterValue::Id(parent.as_uuid())));
    }
    if let Some(trace) = body.trace {
        filters.push(eq(RunField::TraceId, FilterValue::Id(trace.as_uuid())));
    }
    if let Some(ids) = body.id.clone() {
        let values: Vec<FilterValue> = ids
            .into_vec()
            .into_iter()
            .map(|id| FilterValue::Id(id.as_uuid()))
            .collect();
        if !values.is_empty() {
            filters.push(RunFilter::In {
                field: RunField::Id,
                values,
                includes_null: false,
            });
        }
    }
    if let Some(text) = body.filter.as_deref().filter(|t| !t.trim().is_empty()) {
        filters.push(orrery_core::langsmith_filter::parse(text).map_err(|e| invalid(&e))?);
    }
    Ok(filters)
}

/// How long before it was received and after now a run may start: the
/// ingest settings of the process (or the API's, which mirror them).
fn run_window(state: &AppState) -> (Duration, Duration) {
    state.ingest().map_or_else(
        || {
            let api = state.api().copied().unwrap_or_default();
            (api.max_start_age, api.max_start_ahead)
        },
        |ingest| {
            (
                ingest.config().max_start_age,
                ingest.config().max_start_ahead,
            )
        },
    )
}

/// The live projects among `sessions` and the range their runs' start
/// times lie in.
async fn sessions_scope(
    state: &AppState,
    scope: &WorkspaceScope,
    sessions: Vec<ProjectId>,
) -> Result<Option<(Vec<ProjectId>, TimeRange)>, LangSmithError> {
    if sessions.len() > MAX_QUERY_PROJECTS {
        return Err(bad_request(format!(
            "session: at most {MAX_QUERY_PROJECTS} projects"
        )));
    }
    let mut projects = Vec::new();
    let mut earliest: Option<Timestamp> = None;
    for id in sessions {
        let project = state.meta().projects().get(scope, id).await.map_err(|e| {
            tracing::warn!(error = %e, "reading a project failed");
            LangSmithError::new(e.error_code(), "reading the project failed")
        })?;
        if let Some(project) = project {
            earliest = Some(earliest.map_or(project.created_at, |t| t.min(project.created_at)));
            projects.push(project.id);
        }
    }
    let Some(earliest) = earliest else {
        return Ok(None);
    };
    let (age, ahead) = run_window(state);
    let range = TimeRange {
        from: earliest.saturating_sub(age),
        to: Timestamp::now()
            .saturating_add(ahead)
            .saturating_add_micros(1),
    };
    Ok(Some((projects, range)))
}

/// The projects and start times of the stored runs the body names by id,
/// by trace or by parent.
async fn named_runs(
    state: &AppState,
    scope: &WorkspaceScope,
    body: &RunsQueryBody,
) -> Result<Vec<(ProjectId, Timestamp)>, LangSmithError> {
    let storage = state.storage();
    if let Some(ids) = body.id.clone() {
        let ids = ids.into_vec();
        let stored = storage
            .run_identities(scope, &ids)
            .await
            .map_err(|e| store_error(&e))?;
        return Ok(stored
            .iter()
            .map(|s| (s.identity.project_id, s.identity.start_time))
            .collect());
    }
    let trace = match (body.trace, body.parent_run) {
        (Some(trace), _) => Some(trace),
        (None, Some(parent)) => storage
            .run_identities(scope, &[parent])
            .await
            .map_err(|e| store_error(&e))?
            .first()
            .map(|s| s.identity.trace_id),
        (None, None) => {
            return Err(bad_request(
                "one of session, id, trace or parent_run is required",
            ));
        }
    };
    let Some(trace) = trace else {
        return Ok(Vec::new());
    };
    let tree = storage
        .get_trace(scope, trace)
        .await
        .map_err(|e| store_error(&e))?;
    Ok(tree
        .map(|tree| {
            tree.runs
                .iter()
                .filter(|run| !run.placeholder)
                .map(|run| (run.project_id, run.start_time))
                .collect()
        })
        .unwrap_or_default())
}

/// The projects and start-time range the body's scope covers, or `None`
/// when it names nothing stored.
async fn scope_of_body(
    state: &AppState,
    scope: &WorkspaceScope,
    body: &RunsQueryBody,
) -> Result<Option<(Vec<ProjectId>, TimeRange)>, LangSmithError> {
    if matches!(&body.id, Some(OneOrMany::Many(ids)) if ids.len() > MAX_IN_VALUES) {
        return Err(bad_request(format!("id: at most {MAX_IN_VALUES} runs")));
    }
    if let Some(sessions) = body.session.clone() {
        return sessions_scope(state, scope, sessions.into_vec()).await;
    }
    let runs = named_runs(state, scope, body).await?;
    let (Some(from), Some(to)) = (
        runs.iter().map(|(_, start)| *start).min(),
        runs.iter().map(|(_, start)| *start).max(),
    ) else {
        return Ok(None);
    };
    let mut projects: Vec<ProjectId> = runs.iter().map(|(project, _)| *project).collect();
    projects.sort_unstable();
    projects.dedup();
    if projects.len() > MAX_QUERY_PROJECTS {
        return Err(bad_request(
            "the runs span too many projects; name a session",
        ));
    }
    Ok(Some((
        projects,
        TimeRange {
            from,
            to: to.saturating_add_micros(1),
        },
    )))
}

/// The runs query of the body, or `None` when it selects nothing.
async fn runs_query(
    state: &AppState,
    scope: &WorkspaceScope,
    body: &RunsQueryBody,
    selection: &Selection,
) -> Result<Option<RunQuery>, LangSmithError> {
    let filters = body_filters(body)?;
    if let Some(text) = &body.query {
        validate_search("query", text).map_err(|e| invalid(&e))?;
    }
    // The SDKs send the caller's own limit (`list_runs(limit=500)`) and
    // stop iterating at it themselves, so a larger one only caps the page.
    let limit = match body.limit {
        None | Some(0) => MAX_PAGE,
        Some(limit) => limit.min(MAX_PAGE),
    };
    let direction = match body.order.as_deref() {
        None | Some("desc") => SortDirection::Desc,
        Some("asc") => SortDirection::Asc,
        Some(_) => return Err(bad_request("order: must be asc or desc")),
    };
    let Some((project_ids, mut range)) = scope_of_body(state, scope, body).await? else {
        return Ok(None);
    };
    if let Some(start) = body.start_time {
        range.from = range.from.max(start);
    }
    if range.from >= range.to {
        return Ok(None);
    }
    let filter = match filters.len() {
        0 => None,
        1 => filters.into_iter().next(),
        _ => Some(RunFilter::And(filters)),
    };
    let query = RunQuery {
        project_ids,
        time_range: range,
        filter,
        search: body.query.clone(),
        root_only: false,
        sort: RunSort {
            field: SortField::StartTime,
            direction,
        },
        include_feedback_stats: selection.wants("feedback_stats"),
        cursor: body.cursor.clone(),
        limit,
    };
    query.validate().map_err(|e| invalid(&e))?;
    Ok(Some(query))
}

/// The identity each run the body names by id reads as, when the query is
/// not scoped to projects: those show each project's row in it, a read by id
/// shows one row (`docs/contracts/data-model.md` section 3.1).
async fn selected_identities(
    state: &AppState,
    scope: &WorkspaceScope,
    body: &RunsQueryBody,
) -> Result<Option<HashMap<RunId, StoredIdentity>>, LangSmithError> {
    let (Some(ids), true) = (&body.id, body.session.is_none()) else {
        return Ok(None);
    };
    let stored = state
        .storage()
        .run_identities(scope, &ids.clone().into_vec())
        .await
        .map_err(|e| store_error(&e))?;
    Ok(Some(StoredIdentity::selected(stored)))
}

/// A page of `query`, without the rows of runs stored under conflicting
/// identities that are not the selected one: a page never shows another
/// identity's row (with the rollup of the selected one) next to it.
async fn selected_page(
    state: &AppState,
    scope: &WorkspaceScope,
    query: &RunQuery,
    selected: Option<&HashMap<RunId, StoredIdentity>>,
) -> Result<RunPage, LangSmithError> {
    let mut page = state
        .storage()
        .query_runs(scope, query)
        .await
        .map_err(|e| store_error(&e))?;
    if let Some(selected) = selected {
        page.items.retain(|run| {
            selected.get(&run.id).is_none_or(|stored| {
                let identity = stored.identity;
                (identity.project_id, identity.trace_id, identity.start_time)
                    == (run.project_id, run.trace_id, run.start_time)
            })
        });
    }
    Ok(page)
}

/// The derived `dotted_order` of the page's runs that store none.
async fn derived_orders(
    state: &AppState,
    scope: &WorkspaceScope,
    runs: &[RunSummary],
) -> Result<HashMap<RunId, String>, LangSmithError> {
    let mut traces: Vec<TraceId> = runs
        .iter()
        .filter(|run| run.dotted_order.is_none())
        .map(|run| run.trace_id)
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    traces.truncate(MAX_TRACE_LOOKUP);
    let trees = state
        .storage()
        .get_traces(scope, &traces)
        .await
        .map_err(|e| store_error(&e))?;
    Ok(trees
        .into_iter()
        .flat_map(|tree| tree.runs)
        .filter(|run| !run.placeholder)
        .map(|run| (run.id, run.dotted_order))
        .collect())
}

/// The bytes of offloaded payloads a run's selected fields fetch.
fn offloaded_bytes(detail: &RunDetail, selection: &Selection) -> u64 {
    selection
        .payloads()
        .filter_map(|field| payload_of(detail, field))
        .filter_map(|payload| payload.pointer.as_ref())
        .map(orrery_core::run::BlobPointer::size_bytes)
        .sum()
}

/// How many runs of a page, in order, fit `budget` bytes of offloaded
/// payloads (at least one).
fn within_budget(costs: &[u64], budget: u64) -> usize {
    let mut total = 0_u64;
    for (kept, cost) in costs.iter().enumerate() {
        total = total.saturating_add(*cost);
        if kept > 0 && total > budget {
            return kept;
        }
    }
    costs.len()
}

/// `POST /langsmith/runs/query`.
pub async fn query(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    uri: Uri,
    headers: HeaderMap,
    LangSmithJson(body): LangSmithJson<RunsQueryBody>,
) -> Result<Response, LangSmithError> {
    let scope = *tenant.scope();
    let selection = body
        .select
        .as_deref()
        .map_or_else(Selection::all, Selection::of);
    let Some(mut query) = runs_query(&state, &scope, &body, &selection).await? else {
        return Ok(Json(json!({"runs": [], "cursors": {"next": null}})).into_response());
    };
    let storage = state.storage();
    let selected = selected_identities(&state, &scope, &body).await?;
    let mut page = selected_page(&state, &scope, &query, selected.as_ref()).await?;

    let mut details: HashMap<RunId, RunDetail> = HashMap::new();
    // What the page's payloads take while it is assembled, reserved
    // before they are read: inline ones at their largest, offloaded ones
    // at their stored size.
    let mut reservation = state.read_budget().reservation();
    if selection.needs_detail() && !page.items.is_empty() {
        let fields = selection.payloads().count() as u64;
        let inline = (page.items.len() as u64)
            .saturating_mul(fields)
            .saturating_mul(INLINE_PAYLOAD_BYTES * PAYLOAD_EXPANSION);
        state
            .reserve_read(&mut reservation, inline)
            .await
            .ok_or_else(read_busy)?;
        let keys: Vec<RunKey> = page
            .items
            .iter()
            .map(|run| RunKey {
                trace_id: run.trace_id,
                run_id: run.id,
            })
            .collect();
        details = storage
            .get_runs(&scope, &keys)
            .await
            .map_err(|e| store_error(&e))?
            .into_iter()
            .map(|detail| (detail.summary.id, detail))
            .collect();
        // Stop the page before the run whose offloaded payloads would
        // exceed the budget, and continue after the last run kept.
        let costs: Vec<u64> = page
            .items
            .iter()
            .map(|run| {
                details
                    .get(&run.id)
                    .map_or(0, |detail| offloaded_bytes(detail, &selection))
            })
            .collect();
        let kept = within_budget(&costs, PAGE_PAYLOAD_BYTES);
        let offloaded: u64 = costs.iter().take(kept).sum();
        state
            .reserve_read(
                &mut reservation,
                offloaded.saturating_mul(PAYLOAD_EXPANSION),
            )
            .await
            .ok_or_else(read_busy)?;
        if kept < page.items.len() {
            query.limit = u32::try_from(kept).unwrap_or(MAX_PAGE);
            page = selected_page(&state, &scope, &query, selected.as_ref()).await?;
        }
    }
    let orders = if selection.wants("dotted_order") {
        derived_orders(&state, &scope, &page.items).await?
    } else {
        HashMap::new()
    };
    let base = request_base(&headers, &uri);
    let selection = std::sync::Arc::new(selection);
    let next = page.next_cursor;
    // Each run is assembled from owned parts, so the futures borrow
    // nothing from the loop (and the handler stays `Send`).
    let assembled = page.items.into_iter().map(|summary| {
        let detail = details.remove(&summary.id);
        let dotted = summary
            .dotted_order
            .clone()
            .or_else(|| orders.get(&summary.id).cloned())
            .unwrap_or_default();
        let (state, selection, base) = (state.clone(), selection.clone(), base.clone());
        async move {
            let source = RunSource {
                summary: &summary,
                detail: detail.as_ref(),
                dotted_order: dotted,
            };
            run_json(&state, &scope, source, base.as_ref(), &selection).await
        }
    });
    let runs: Vec<Result<Value, LangSmithError>> = futures_util::stream::iter(assembled)
        .buffered(ASSEMBLY_CONCURRENCY)
        .collect()
        .await;
    let runs = runs.into_iter().collect::<Result<Vec<_>, _>>()?;
    let response = Json(query_json(runs, next.as_deref())).into_response();
    drop(reservation);
    Ok(response)
}

/// Insert payload values directly: `json!`'s `to_value` conversion reparses
/// arbitrary-precision numbers and changes exponent spelling.
fn query_json(runs: Vec<Value>, next: Option<&str>) -> Value {
    Value::Object(serde_json::Map::from_iter([
        ("runs".into(), Value::Array(runs)),
        ("cursors".into(), json!({"next": next})),
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_query_names_the_store_only_when_it_is_unavailable() {
        let answer = store_error(&StorageError::ShuttingDown);
        assert_eq!(answer.code, ErrorCode::Unavailable);
        assert_eq!(answer.detail, "the trace store is unavailable; retry later");
        let answer = store_error(&StorageError::Corrupt("private detail".to_owned()));
        assert_eq!(answer.code, ErrorCode::Internal);
        assert_eq!(answer.detail, "internal error");
    }

    #[test]
    fn pages_stop_before_the_payload_budget() {
        assert_eq!(within_budget(&[], 10), 0);
        assert_eq!(within_budget(&[4, 4, 4], 10), 2);
        assert_eq!(within_budget(&[4, 6, 4], 10), 2);
        assert_eq!(within_budget(&[0, 0, 0], 0), 3);
        // The first run always comes back, even over the budget.
        assert_eq!(within_budget(&[50, 1], 10), 1);
        assert_eq!(within_budget(&[u64::MAX, u64::MAX], 10), 1);
    }

    #[test]
    fn body_fields_become_filters() {
        let body: RunsQueryBody = serde_json::from_value(json!({
            "session": "01a17e76-9c64-738e-9cc4-e33934b7a2de",
            "run_type": "llm", "is_root": true, "error": false,
            "reference_example": ["01a17e76-9c64-738e-9cc4-e33934b7a2de"],
            "filter": "has(tags, \"x\")", "unknown": [1, 2],
        }))
        .unwrap();
        assert_eq!(body_filters(&body).unwrap().len(), 5);
        let legacy: RunsQueryBody = serde_json::from_value(json!({"execution_order": 1})).unwrap();
        assert_eq!(
            body_filters(&legacy).unwrap(),
            [RunFilter::Compare {
                op: CompareOp::Eq,
                field: RunField::IsRoot,
                value: FilterValue::Bool(true),
            }]
        );
        let tree: RunsQueryBody =
            serde_json::from_value(json!({"tree_filter": "eq(name, \"x\")"})).unwrap();
        assert!(
            body_filters(&tree)
                .unwrap_err()
                .detail
                .contains("tree_filter")
        );
        let bad: RunsQueryBody =
            serde_json::from_value(json!({"filter": "eq(secret, \"x\")"})).unwrap();
        assert!(body_filters(&bad).unwrap_err().detail.contains("`secret`"));
    }
}
