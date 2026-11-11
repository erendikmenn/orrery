//! Experiments (`api/openapi.yaml`, tag Experiments;
//! `docs/contracts/data-model.md` section 11): the list, one experiment,
//! and the comparison of experiments on one dataset.
//!
//! An experiment is a project of kind `experiment`; another project's id
//! is 404 here. Aggregates and comparison rows come from the trace store
//! (computed in ClickHouse over every start time the experiments' runs can
//! have), the example previews of comparison rows from the metadata store.
//! The status is derived from run activity and the SDK's end mark
//! ([`orrery_core::experiment::derive_status`]). orrery's own runner
//! uses its stored state and queue progress (ADR 0017).

use std::collections::{HashMap, HashSet};

use axum::Json;
use axum::extract::{Path, State};
use axum::response::{IntoResponse as _, Response};
use orrery_core::error::ValidationError;
use orrery_core::experiment::{
    ComparedRun, ComparisonPage, ComparisonQuery, ExperimentAggregates, ExperimentsQuery,
    FEEDBACK_PREVIEW_CHARS, FeedbackEntry, MAX_COMPARED_EXPERIMENTS, PREVIEW_CHARS, StatusInputs,
    derive_status, preview, validate_feedback_keys,
};
use orrery_core::ids::{ExampleId, ProjectId, WorkspaceScope};
use orrery_core::job::JobStatus;
use orrery_core::page::{default_page_size, validate_cursor, validate_limit};
use orrery_core::query::TimeRange;
use orrery_core::runner::ExperimentJobs;
use orrery_core::time::Timestamp;
use orrery_core::usage::Usd;
use orrery_meta::{ExamplePreview, Project, ProjectFilter, ProjectKind, Runner};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tracing::Instrument as _;

use crate::auth::Tenant;
use crate::error::ApiError;
use crate::state::AppState;
use crate::v1::extract::{ApiJson, ApiQuery, path_id};

/// The start times the runs of `experiments` can have: from the earliest
/// creation minus the ingest's start age to now plus its lead.
fn runs_range(state: &AppState, experiments: &[Project]) -> TimeRange {
    let window = state.api().copied().unwrap_or_default();
    let created = experiments
        .iter()
        .map(|e| e.created_at)
        .min()
        .unwrap_or_else(Timestamp::now);
    TimeRange {
        from: created.saturating_sub(window.max_start_age),
        to: Timestamp::now()
            .saturating_add(window.max_start_ahead)
            .saturating_add_micros(1),
    }
}

/// The aggregates of `experiments` (feedback restricted to `keys`).
async fn aggregates(
    state: &AppState,
    scope: &WorkspaceScope,
    experiments: &[Project],
    keys: Option<Vec<String>>,
) -> Result<HashMap<ProjectId, ExperimentAggregates>, ApiError> {
    if experiments.is_empty() {
        return Ok(HashMap::new());
    }
    let query = ExperimentsQuery {
        project_ids: experiments.iter().map(|e| e.id).collect(),
        range: runs_range(state, experiments),
        feedback_keys: keys,
    };
    Ok(state.storage().experiment_aggregates(scope, &query).await?)
}

/// A non-negative integer of the SDK's progress hints.
fn hint(project: &Project, key: &str) -> Option<u64> {
    project
        .progress()
        .and_then(|progress| progress.get(key))
        .and_then(Value::as_u64)
}

/// USD as the API's number of dollars.
fn dollars(usd: Option<Usd>) -> Value {
    usd.map_or(Value::Null, |usd| json!(usd.to_dollars()))
}

/// The `Experiment` schema.
fn experiment_json(project: &Project, aggregates: &ExperimentAggregates, now: Timestamp) -> Value {
    let runs = &aggregates.runs;
    let derived = derive_status(
        &StatusInputs {
            end_time: project.end_time,
            sdk_ended_at: project.ended_at(),
            created_at: project.created_at,
            open_roots: runs.open_roots,
            last_activity: runs.last_activity,
            last_root_end: runs.last_root_end,
        },
        now,
    );
    let repetitions = hint(project, "num_repetitions")
        .or_else(|| {
            project
                .metadata()
                .and_then(|m| m.get("num_repetitions"))
                .and_then(Value::as_u64)
        })
        .unwrap_or(1)
        .max(1);
    let evaluator_keys: Vec<&str> = project
        .progress()
        .and_then(|progress| progress.get("evaluator_keys"))
        .and_then(Value::as_array)
        .map(|keys| keys.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    json!({
        "id": project.id,
        "name": project.name,
        "description": project.description,
        "dataset_id": project.reference_dataset_id,
        "dataset_version": project.reference_dataset_version,
        "runner": "sdk",
        "status": derived.status.as_str(),
        "start_time": project.start_time,
        "end_time": derived.end_time,
        "metadata": project.metadata().cloned().unwrap_or_default(),
        "repetitions": repetitions,
        "evaluator_keys": evaluator_keys,
        "planned_example_count": hint(project, "num_examples"),
        "example_count": runs.example_count,
        "aggregates": {
            "run_count": runs.run_count,
            "error_count": runs.error_count,
            "error_rate": runs.error_rate(),
            "latency_p50_ms": runs.latency_p50_ms,
            "latency_p99_ms": runs.latency_p99_ms,
            "prompt_tokens": runs.tokens.prompt_tokens.unwrap_or(0),
            "completion_tokens": runs.tokens.completion_tokens.unwrap_or(0),
            "total_tokens": runs.tokens.total_tokens.unwrap_or(0),
            "total_cost": dollars(runs.total_cost),
            "feedback_stats": aggregates.feedback.runs,
            "summary_feedback_stats": aggregates.feedback.project,
        },
    })
}

/// The `Experiment` of each of `experiments`, in their order.
pub(super) async fn experiments_json(
    state: &AppState,
    scope: &WorkspaceScope,
    experiments: &[Project],
    aggregates: &HashMap<ProjectId, ExperimentAggregates>,
) -> Result<Vec<Value>, ApiError> {
    let runners = runner_state(state, scope, experiments).await?;
    Ok(experiments_json_with(experiments, aggregates, &runners))
}

/// The runner rows of `experiments` and their jobs' counts.
pub(super) struct RunnerState {
    runners: HashMap<ProjectId, Runner>,
    counts: HashMap<ProjectId, ExperimentJobs>,
}

/// The runner state of `experiments`, to read **before** their aggregates.
/// An evaluation job completes only after it wrote its feedback, so an
/// experiment read here as finished has all of it in aggregates read
/// afterwards; read the other way round, a response could say finished with
/// the last evaluation's feedback missing from its statistics (the volume
/// lane's experiment machine saw it twice in 300 experiments).
pub(super) async fn runner_state(
    state: &AppState,
    scope: &WorkspaceScope,
    experiments: &[Project],
) -> Result<RunnerState, ApiError> {
    let ids: Vec<ProjectId> = experiments.iter().map(|e| e.id).collect();
    let runners = state
        .meta()
        .experiment_runners()
        .get_many(scope, &ids)
        .await?;
    let ids: Vec<ProjectId> = runners.keys().copied().collect();
    let counts = state
        .queue()
        .experiment_stats(scope, &ids)
        .await
        .map_err(super::jobs::queue_error)?;
    Ok(RunnerState { runners, counts })
}

/// The `Experiment` JSON of `experiments`, from their aggregates and runner
/// state.
pub(super) fn experiments_json_with(
    experiments: &[Project],
    aggregates: &HashMap<ProjectId, ExperimentAggregates>,
    state: &RunnerState,
) -> Vec<Value> {
    let (runners, counts) = (&state.runners, &state.counts);
    let now = Timestamp::now();
    let empty = ExperimentAggregates::default();
    experiments.iter().map(|project| {
        let mut value = experiment_json(project, aggregates.get(&project.id).unwrap_or(&empty), now);
        if let Value::Object(fields) = &mut value {
            fields.insert("progress".to_owned(), Value::Null);
            fields.insert("runner_config".to_owned(), Value::Null);
            if let Some(runner) = runners.get(&project.id) {
                let counts = counts.get(&project.id).copied().unwrap_or_default();
                let keys: std::collections::BTreeSet<&String> = runner.evaluators.iter().flat_map(|e| &e.feedback_keys).collect();
                fields.extend(Map::from_iter([
                    ("runner".to_owned(), json!("orrery")),
                    ("status".to_owned(), json!(if runner.state == orrery_core::runner::RunnerState::Running { "running" } else { "finished" })),
                    ("end_time".to_owned(), json!(runner.finished_at)),
                    ("repetitions".to_owned(), json!(runner.repetitions)),
                    ("evaluator_keys".to_owned(), json!(keys)),
                    ("planned_example_count".to_owned(), json!(runner.planned_runs / u64::from(runner.repetitions.max(1)))),
                    ("progress".to_owned(), progress_json(runner, counts)),
                    ("runner_config".to_owned(), json!({"target": runner.target, "evaluators": runner.evaluators,
                        "splits": runner.splits, "repetitions": runner.repetitions, "max_concurrency": runner.max_concurrency})),
                ]));
            }
        }
        value
    }).collect()
}

/// The `progress` of an experiment of the runner. Items a deleted dataset
/// left without a job are terminal: failed targets, not pending ones.
fn progress_json(runner: &Runner, mut counts: ExperimentJobs) -> Value {
    let abandoned = runner.abandoned_targets;
    let pending = runner
        .planned_runs
        .saturating_sub(counts.targets.total())
        .saturating_sub(abandoned);
    counts.targets.add(JobStatus::Failed, abandoned);
    json!({
        "state": runner.state,
        "stop_reason": runner.stop_reason,
        "planned_runs": runner.planned_runs,
        "pending_runs": pending,
        "targets": counts.targets,
        "evaluations": counts.evaluations,
        "finished_at": runner.finished_at,
    })
}

/// The query of `GET /experiments`.
#[derive(Deserialize)]
pub struct ListQuery {
    #[serde(default)]
    dataset_id: Option<orrery_core::ids::DatasetId>,
    #[serde(default)]
    cursor: Option<String>,
    #[serde(default = "default_page_size")]
    limit: u32,
}

/// `GET /experiments`.
pub async fn list(
    State(state): State<AppState>,
    tenant: Tenant,
    ApiQuery(query): ApiQuery<ListQuery>,
) -> Result<Response, ApiError> {
    let limit = validate_limit(query.limit)?;
    let filter = ProjectFilter {
        kind: Some(ProjectKind::Experiment),
        reference_dataset_id: query.dataset_id,
        ..ProjectFilter::default()
    };
    let page = state
        .meta()
        .projects()
        .list(tenant.scope(), &filter, limit, query.cursor.as_deref())
        .await?;
    let runners = runner_state(&state, tenant.scope(), &page.items).await?;
    let aggregates = aggregates(&state, tenant.scope(), &page.items, None).await?;
    let items = experiments_json_with(&page.items, &aggregates, &runners);
    Ok(Json(json!({"items": items, "next_cursor": page.next_cursor})).into_response())
}

/// A live experiment of the workspace, or 404.
pub(super) async fn experiment(
    state: &AppState,
    scope: &WorkspaceScope,
    id: ProjectId,
) -> Result<Project, ApiError> {
    state
        .meta()
        .projects()
        .get(scope, id)
        .await?
        .filter(Project::is_experiment)
        .ok_or_else(|| ApiError::not_found("experiment"))
}

/// `GET /experiments/{experiment_id}`.
pub async fn get(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(experiment_id): Path<String>,
) -> Result<Response, ApiError> {
    let id: ProjectId = path_id(&experiment_id, "experiment")?;
    let project = experiment(&state, tenant.scope(), id).await?;
    let projects = [project];
    let runners = runner_state(&state, tenant.scope(), &projects).await?;
    let aggregates = aggregates(&state, tenant.scope(), &projects, None).await?;
    let mut items = experiments_json_with(&projects, &aggregates, &runners);
    Ok(Json(items.pop().unwrap_or(Value::Null)).into_response())
}

/// `ExperimentComparisonQuery`.
#[derive(Deserialize)]
pub struct CompareBody {
    experiment_ids: Vec<ProjectId>,
    #[serde(default)]
    feedback_keys: Option<Vec<String>>,
    #[serde(default)]
    cursor: Option<String>,
    #[serde(default = "default_page_size")]
    limit: u32,
}

/// About what a comparison page takes as JSON: its previews (example
/// previews at most twice as much per row) and feedback entries.
fn page_bytes(page: &ComparisonPage) -> u64 {
    let text = |text: Option<&String>| text.map_or(0, String::len);
    let mut bytes: usize = 0;
    for row in &page.rows {
        bytes = bytes.saturating_add(4 * PREVIEW_CHARS * 2 + 256);
        for run in &row.runs {
            bytes = bytes
                .saturating_add(512)
                .saturating_add(text(run.outputs_preview.as_ref()))
                .saturating_add(text(run.error_preview.as_ref()));
            for entries in run.feedback.values() {
                for entry in entries {
                    bytes = bytes
                        .saturating_add(256 + FEEDBACK_PREVIEW_CHARS)
                        .saturating_add(text(entry.comment.as_ref()));
                }
            }
        }
    }
    u64::try_from(bytes).unwrap_or(u64::MAX)
}

/// The `ComparisonFeedback` of an entry.
fn entry_json(entry: &FeedbackEntry) -> Value {
    json!({
        "feedback_id": entry.id,
        "score": entry.score,
        "value": entry.value,
        "comment": entry.comment,
        "truncated": entry.truncated,
        "source_run_id": entry.source_run_id,
    })
}

/// The `ComparisonRun` of a run.
fn run_json(run: &ComparedRun) -> Value {
    let feedback: Map<String, Value> = run
        .feedback
        .iter()
        .map(|(key, entries)| {
            (
                key.clone(),
                Value::Array(entries.iter().map(entry_json).collect()),
            )
        })
        .collect();
    json!({
        "run_id": run.run_id,
        "trace_id": run.trace_id,
        "status": run.status.as_str(),
        "start_time": run.start_time,
        "outputs_preview": run.outputs_preview,
        "error_preview": run.error_preview,
        "latency_ms": run.latency_ms,
        "total_tokens": run.tokens.total_tokens,
        "total_cost": dollars(run.cost.total_cost),
        "feedback": feedback,
    })
}

/// The `ComparisonRow`s of a page.
fn rows_json(
    page: &ComparisonPage,
    experiments: &[Project],
    previews: &HashMap<ExampleId, ExamplePreview>,
) -> Vec<Value> {
    page.rows
        .iter()
        .map(|row| {
            let mut results: Map<String, Value> = experiments
                .iter()
                .map(|e| (e.id.to_string(), Value::Array(Vec::new())))
                .collect();
            for run in &row.runs {
                if let Some(Value::Array(runs)) = results.get_mut(&run.project_id.to_string()) {
                    runs.push(run_json(run));
                }
            }
            let preview = previews.get(&row.example_id);
            let cut = |text: Option<&String>| text.map(|text| preview_of(text));
            json!({
                "example_id": row.example_id,
                "inputs_preview": cut(preview.and_then(|p| p.inputs.as_ref())),
                "reference_outputs_preview": cut(preview.and_then(|p| p.outputs.as_ref())),
                "results": results,
            })
        })
        .collect()
}

/// A preview as the API returns it (the store already cut it; this keeps
/// the API's limit whatever the store does).
fn preview_of(text: &str) -> String {
    preview(text).to_owned()
}

/// The experiments `ids` names, in its order, each once: 404 when one is
/// not a live experiment of the workspace, 400 when they are on several
/// datasets.
async fn compared(
    state: &AppState,
    scope: &WorkspaceScope,
    ids: &[ProjectId],
) -> Result<Vec<Project>, ApiError> {
    let mut seen = HashSet::new();
    let ids: Vec<ProjectId> = ids.iter().copied().filter(|id| seen.insert(*id)).collect();
    let filter = ProjectFilter {
        kind: Some(ProjectKind::Experiment),
        ids: Some(ids.clone()),
        ..ProjectFilter::default()
    };
    let limit = u32::try_from(ids.len()).unwrap_or(u32::MAX);
    let mut found: HashMap<ProjectId, Project> = state
        .meta()
        .projects()
        .list_offset(scope, &filter, 0, limit)
        .await?
        .into_iter()
        .map(|p| (p.id, p))
        .collect();
    let experiments = ids
        .iter()
        .map(|id| {
            found
                .remove(id)
                .ok_or_else(|| ApiError::not_found("experiment"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let datasets: HashSet<_> = experiments.iter().map(|e| e.reference_dataset_id).collect();
    if datasets.len() > 1 {
        return Err(ApiError::invalid(&ValidationError::new(
            "experiment_ids",
            "must name experiments on one dataset",
        )));
    }
    Ok(experiments)
}

/// The dataset version a comparison previews examples at: the newest of
/// the experiments', else the dataset's latest (0 when it has none or is
/// deleted).
async fn preview_version(
    state: &AppState,
    scope: &WorkspaceScope,
    experiments: &[Project],
) -> Result<Option<i64>, ApiError> {
    if let Some(version) = experiments
        .iter()
        .filter_map(|e| e.reference_dataset_version)
        .max()
    {
        return Ok(Some(version));
    }
    let Some(dataset_id) = experiments.first().and_then(|e| e.reference_dataset_id) else {
        return Ok(None);
    };
    let dataset = state.meta().datasets().get(scope, dataset_id).await?;
    Ok(dataset.map(|d| d.latest_version).filter(|v| *v > 0))
}

/// `POST /experiments/compare`.
pub async fn compare(
    State(state): State<AppState>,
    tenant: Tenant,
    ApiJson(body): ApiJson<CompareBody>,
) -> Result<Response, ApiError> {
    let scope = tenant.scope();
    // The body is checked before any store is read.
    if body.experiment_ids.is_empty() || body.experiment_ids.len() > MAX_COMPARED_EXPERIMENTS {
        return Err(ApiError::invalid(&ValidationError::new(
            "experiment_ids",
            format!("must name 1 to {MAX_COMPARED_EXPERIMENTS} experiments"),
        )));
    }
    validate_limit(body.limit)?;
    validate_cursor(body.cursor.as_deref())?;
    validate_feedback_keys(body.feedback_keys.as_deref())?;
    let span = tracing::info_span!(
        "experiments.compare",
        experiments = body.experiment_ids.len(),
        limit = body.limit,
        rows = tracing::field::Empty,
        runs = tracing::field::Empty,
    );
    compare_in(&state, scope, body).instrument(span).await
}

/// The comparison of `body`'s experiments, in the request's span.
async fn compare_in(
    state: &AppState,
    scope: &WorkspaceScope,
    body: CompareBody,
) -> Result<Response, ApiError> {
    let experiments = compared(state, scope, &body.experiment_ids).await?;
    let query = ComparisonQuery {
        experiments: ExperimentsQuery {
            project_ids: experiments.iter().map(|e| e.id).collect(),
            range: runs_range(state, &experiments),
            feedback_keys: body.feedback_keys,
        },
        cursor: body.cursor,
        limit: body.limit,
    };
    query.validate()?;
    let runners = runner_state(state, scope, &experiments).await?;
    let storage = state.storage();
    let (aggregates, page, version) = tokio::try_join!(
        async {
            Ok::<_, ApiError>(
                storage
                    .experiment_aggregates(scope, &query.experiments)
                    .await?,
            )
        },
        async { Ok::<_, ApiError>(storage.compare_experiments(scope, &query).await?) },
        preview_version(state, scope, &experiments),
    )?;
    let span = tracing::Span::current();
    span.record("rows", page.rows.len());
    span.record(
        "runs",
        page.rows.iter().map(|r| r.runs.len()).sum::<usize>(),
    );
    // The page is bounded (previews, feedback entries); what its JSON
    // takes is reserved before it is built, so concurrent comparisons
    // wait for room or are answered 429.
    let mut reservation = state.read_budget().reservation();
    state
        .reserve_read(&mut reservation, page_bytes(&page).saturating_mul(3))
        .await
        .ok_or_else(|| {
            ApiError::new(
                orrery_core::error::ErrorCode::Overloaded,
                "orrery is busy with other reads; retry later",
            )
        })?;
    let dataset_id = experiments.first().and_then(|e| e.reference_dataset_id);
    let previews = match (dataset_id, version) {
        (Some(dataset_id), Some(version)) => {
            let ids: Vec<ExampleId> = page.rows.iter().map(|r| r.example_id).collect();
            state
                .meta()
                .examples()
                .previews(scope, dataset_id, &ids, version)
                .await?
        }
        _ => HashMap::new(),
    };
    let rows = rows_json(&page, &experiments, &previews);
    Ok(Json(json!({
        "dataset_id": dataset_id,
        "dataset_version": version,
        "experiments": experiments_json_with(&experiments, &aggregates, &runners),
        "rows": rows,
        "next_cursor": page.next_cursor,
        "feedback_truncated": page.feedback_truncated,
    }))
    .into_response())
}
