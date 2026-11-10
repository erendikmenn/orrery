//! Projects as LangSmith sessions (`docs/contracts/langsmith-compat.md`
//! section 5): `POST /sessions[?upsert=true]`, `GET /sessions`,
//! `GET /sessions/{id}`, `PATCH /sessions/{id}`, `DELETE /sessions/{id}`.
//!
//! A session is a project; `tenant_id` is its workspace. Creates answer
//! 409 for a taken name unless `upsert=true`; one with a
//! `reference_dataset_id` is an experiment on that live dataset, at its
//! latest version. A patch ignores the fields it sends as `null`, and
//! replacing `extra` keeps orrery's `__progress` key, where creates store
//! the SDK's experiment progress hints (`num_examples`,
//! `num_repetitions`, `evaluator_keys`). A patch that sets
//! `extra.metadata.dataset_version` to a time (`evaluate()`'s last
//! request) re-resolves an experiment's dataset version and marks it
//! ended (`__progress.ended_at`). Lists use
//! LangSmith's offset pagination (at most 100 per page) and answer an
//! empty array, never 404. `include_stats` adds the project's totals over
//! its whole history.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse as _, Response};
use futures_util::StreamExt as _;
use orrery_core::error::ErrorCode;
use orrery_core::ids::{DatasetId, ProjectId, WorkspaceScope};
use orrery_core::patch::Patch;
use orrery_core::query::TimeRange;
use orrery_core::time::Timestamp;
use orrery_core::usage::Usd;
use orrery_meta::{
    ExperimentDataset, MetaError, NewProject, PROGRESS_KEY, PROJECT_ID_CONSTRAINT,
    PROJECT_NAME_CONSTRAINT, Project, ProjectFilter, ProjectUpdate,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::auth::{LangSmithApi, Tenant};
use crate::error::LangSmithError;
use crate::langsmith::datasets::MAX_OFFSET;
use crate::langsmith::request::{LangSmithJson, QueryParams, invalid};
use crate::state::AppState;

/// The largest page of `GET /sessions`.
pub const MAX_SESSIONS_PAGE: u32 = 100;

/// How many projects' statistics are computed at once for a list.
const STATS_CONCURRENCY: usize = 8;

/// The longest session name (as for runs that name one).
const MAX_NAME_BYTES: usize = 1_024;

fn store_error(error: &dyn std::fmt::Display, code: ErrorCode, what: &str) -> LangSmithError {
    if matches!(code, ErrorCode::Internal | ErrorCode::Unavailable) {
        tracing::warn!(error = %error, "{what} failed");
    }
    let detail = match code {
        ErrorCode::Unavailable => "a store is unavailable; retry later".to_owned(),
        ErrorCode::Internal => "internal error".to_owned(),
        _ => error.to_string(),
    };
    LangSmithError::new(code, detail)
}

fn meta_error(error: &MetaError) -> LangSmithError {
    if error.violates(PROJECT_NAME_CONSTRAINT) || error.violates(PROJECT_ID_CONSTRAINT) {
        return LangSmithError::new(ErrorCode::Conflict, "Session already exists");
    }
    if matches!(error, MetaError::MissingReference { .. }) {
        return LangSmithError::new(ErrorCode::NotFound, "the reference dataset does not exist");
    }
    store_error(
        error,
        orrery_core::error::HasErrorCode::error_code(error),
        "a session request",
    )
}

fn not_found() -> LangSmithError {
    LangSmithError::new(ErrorCode::NotFound, "Session not found")
}

fn check_name(name: &str) -> Result<(), LangSmithError> {
    if name.is_empty() || name.len() > MAX_NAME_BYTES || name.contains('\0') {
        return Err(invalid(
            "name",
            "must be 1 to 1024 bytes without NUL characters",
        ));
    }
    Ok(())
}

/// The `TracerSession` of a project.
fn session_json(project: &Project) -> Value {
    json!({
        "id": project.id,
        "name": project.name,
        "description": project.description,
        "start_time": project.start_time,
        "end_time": project.end_time,
        "extra": Value::Object(project.extra.clone()),
        "tenant_id": project.workspace_id,
        "reference_dataset_id": project.reference_dataset_id,
    })
}

/// Milliseconds as LangSmith's seconds (pydantic reads a number of
/// seconds as a `timedelta`).
fn seconds(ms: Option<f64>) -> Value {
    ms.map_or(Value::Null, |ms| Value::from(ms / 1000.0))
}

/// The `TracerSessionResult` of a project, with its statistics when
/// asked: root runs (traces) counted, model runs' tokens and cost, over
/// every start time a run of the project can have; the feedback on its
/// runs (`feedback_stats`) and on itself (`session_feedback_stats`).
async fn session_result(
    state: &AppState,
    scope: &WorkspaceScope,
    project: &Project,
    include_stats: bool,
) -> Result<Value, LangSmithError> {
    let mut session = session_json(project);
    if !include_stats {
        return Ok(session);
    }
    let window = state.api().copied().unwrap_or_default();
    let range = TimeRange {
        from: project.created_at.saturating_sub(window.max_start_age),
        to: Timestamp::now()
            .saturating_add(window.max_start_ahead)
            .saturating_add_micros(1),
    };
    let storage = state.storage();
    let (totals, last, feedback) = tokio::join!(
        storage.project_totals(scope, project.id, &range, true),
        storage.last_run_starts(scope, std::slice::from_ref(&project.id)),
        storage.project_feedback_stats(scope, project.id, None),
    );
    let totals = totals.map_err(|e| {
        store_error(
            &e,
            orrery_core::error::HasErrorCode::error_code(&e),
            "project stats",
        )
    })?;
    let last = last.map_err(|e| {
        store_error(
            &e,
            orrery_core::error::HasErrorCode::error_code(&e),
            "project stats",
        )
    })?;
    let feedback = feedback.map_err(|e| {
        store_error(
            &e,
            orrery_core::error::HasErrorCode::error_code(&e),
            "project feedback stats",
        )
    })?;
    if let Value::Object(fields) = &mut session {
        let summary = json!({
            "run_count": totals.run_count,
            "latency_p50": seconds(totals.latency_p50_ms),
            "latency_p99": seconds(totals.latency_p99_ms),
            "first_token_p50": seconds(totals.first_token_p50_ms),
            "first_token_p99": null,
            "total_tokens": totals.total_tokens,
            "prompt_tokens": totals.prompt_tokens,
            "completion_tokens": totals.completion_tokens,
            "total_cost": totals.total_cost.map(Usd::to_dollars),
            "prompt_cost": totals.prompt_cost.map(Usd::to_dollars),
            "completion_cost": totals.completion_cost.map(Usd::to_dollars),
            "error_rate": totals.error_rate,
            "last_run_start_time": last.get(&project.id),
            "feedback_stats": feedback.runs,
            "session_feedback_stats": feedback.project,
        });
        if let Value::Object(summary) = summary {
            fields.extend(summary);
        }
    }
    Ok(session)
}

/// The body of `POST /sessions`.
#[derive(Deserialize)]
pub struct SessionCreate {
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    extra: Option<Map<String, Value>>,
    #[serde(default)]
    id: Option<ProjectId>,
    #[serde(default)]
    reference_dataset_id: Option<DatasetId>,
    #[serde(default)]
    start_time: Option<Timestamp>,
    #[serde(default)]
    end_time: Option<Timestamp>,
    #[serde(default)]
    num_examples: Option<u64>,
    #[serde(default)]
    num_repetitions: Option<u64>,
    #[serde(default)]
    evaluator_keys: Option<Vec<String>>,
}

impl SessionCreate {
    /// The transport-only progress hints, as orrery stores them.
    fn progress(&self) -> Option<Value> {
        let mut progress = Map::new();
        if let Some(n) = self.num_examples {
            progress.insert("num_examples".to_owned(), Value::from(n));
        }
        if let Some(n) = self.num_repetitions {
            progress.insert("num_repetitions".to_owned(), Value::from(n));
        }
        if let Some(keys) = &self.evaluator_keys {
            progress.insert("evaluator_keys".to_owned(), json!(keys));
        }
        (!progress.is_empty()).then_some(Value::Object(progress))
    }
}

/// `POST /sessions[?upsert=true]`.
pub async fn create(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    params: QueryParams,
    LangSmithJson(body): LangSmithJson<SessionCreate>,
) -> Result<Response, LangSmithError> {
    check_name(&body.name)?;
    let upsert = params.flag("upsert")?.unwrap_or(false);
    let projects = state.meta().projects();
    let mut extra = body.extra.clone().unwrap_or_default();
    extra.remove(PROGRESS_KEY);
    if let Some(progress) = body.progress() {
        extra.insert(PROGRESS_KEY.to_owned(), progress);
    }
    let new = NewProject {
        id: body.id,
        name: body.name.clone(),
        description: body.description.clone(),
        extra,
        experiment: body
            .reference_dataset_id
            .map(|dataset_id| ExperimentDataset {
                dataset_id,
                version: None,
            }),
        start_time: body.start_time,
        end_time: body.end_time,
        heartbeat_ttl_seconds: None,
    };
    let project = match projects.create(tenant.scope(), new).await {
        Ok(project) => project,
        Err(err) if upsert && err.violates(PROJECT_NAME_CONSTRAINT) => {
            let existing = projects
                .get_by_name(tenant.scope(), &body.name)
                .await
                .map_err(|e| meta_error(&e))?
                .ok_or_else(|| meta_error(&err))?;
            let update = ProjectUpdate {
                description: body
                    .description
                    .clone()
                    .map_or(Patch::Unchanged, Patch::Set),
                extra: body.extra.clone(),
                end_time: body.end_time.map_or(Patch::Unchanged, Patch::Set),
                ..ProjectUpdate::default()
            };
            projects
                .update(tenant.scope(), existing.id, update)
                .await
                .map_err(|e| meta_error(&e))?
                .ok_or_else(not_found)?
        }
        Err(err) => return Err(meta_error(&err)),
    };
    Ok(Json(session_json(&project)).into_response())
}

fn session_id(text: &str) -> Result<ProjectId, LangSmithError> {
    text.parse()
        .map_err(|_| invalid("session_id", "must be a UUID"))
}

/// `GET /sessions/{session_id}[?include_stats=true]`.
pub async fn read(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    Path(id): Path<String>,
    params: QueryParams,
) -> Result<Response, LangSmithError> {
    let id = session_id(&id)?;
    let include_stats = params.flag("include_stats")?.unwrap_or(false);
    let project = state
        .meta()
        .projects()
        .get(tenant.scope(), id)
        .await
        .map_err(|e| meta_error(&e))?
        .ok_or_else(not_found)?;
    let session = session_result(&state, tenant.scope(), &project, include_stats).await?;
    Ok(Json(session).into_response())
}

/// `GET /sessions?...`: a page of sessions, newest first.
pub async fn list(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    params: QueryParams,
) -> Result<Response, LangSmithError> {
    let limit: u32 = params
        .parsed("limit", "must be a number from 1 to 100")?
        .unwrap_or(MAX_SESSIONS_PAGE);
    if !(1..=MAX_SESSIONS_PAGE).contains(&limit) {
        return Err(invalid("limit", "must be a number from 1 to 100"));
    }
    let offset: u64 = params
        .parsed("offset", "must be a number from 0 to 1000000")?
        .unwrap_or(0);
    if offset > MAX_OFFSET {
        return Err(invalid("offset", "must be a number from 0 to 1000000"));
    }
    let ids = params
        .all("id")
        .iter()
        .map(|id| session_id(id))
        .collect::<Result<Vec<_>, _>>()?;
    let mut metadata: Option<Map<String, Value>> = match params.get("metadata") {
        None => None,
        Some(text) => match serde_json::from_str(text) {
            Ok(Value::Object(map)) => Some(map),
            _ => return Err(invalid("metadata", "must be a JSON object")),
        },
    };
    if let Some(version) = params.get("dataset_version") {
        metadata
            .get_or_insert_with(Map::new)
            .insert("dataset_version".to_owned(), Value::from(version));
    }
    let filter = ProjectFilter {
        ids: (!ids.is_empty()).then_some(ids),
        name: params.get("name").map(str::to_owned),
        name_contains: params.get("name_contains").map(str::to_owned),
        reference_dataset_id: params.parsed("reference_dataset", "must be a UUID")?,
        reference_free: params.flag("reference_free")?,
        metadata,
        ..ProjectFilter::default()
    };
    let include_stats = params.flag("include_stats")?.unwrap_or(false);
    let projects = state
        .meta()
        .projects()
        .list_offset(tenant.scope(), &filter, offset, limit)
        .await
        .map_err(|e| meta_error(&e))?;
    let scope = *tenant.scope();
    let sessions: Vec<Result<Value, LangSmithError>> =
        futures_util::stream::iter(projects.into_iter().map(|project| {
            let state = state.clone();
            async move { session_result(&state, &scope, &project, include_stats).await }
        }))
        .buffered(STATS_CONCURRENCY)
        .collect()
        .await;
    let sessions = sessions.into_iter().collect::<Result<Vec<_>, _>>()?;
    Ok(Json(Value::Array(sessions)).into_response())
}

/// The body of `PATCH /sessions/{id}`; `null` fields are ignored.
#[derive(Deserialize)]
pub struct SessionPatch {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    extra: Option<Map<String, Value>>,
    #[serde(default)]
    end_time: Option<Timestamp>,
}

/// `PATCH /sessions/{session_id}`.
pub async fn update(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    Path(id): Path<String>,
    LangSmithJson(body): LangSmithJson<SessionPatch>,
) -> Result<Response, LangSmithError> {
    let id = session_id(&id)?;
    if let Some(name) = &body.name {
        check_name(name)?;
    }
    let renamed = body.name.is_some();
    let mut extra = body.extra;
    if let Some(extra) = &mut extra {
        extra.remove(PROGRESS_KEY);
    }
    let mut update = ProjectUpdate {
        name: body.name,
        description: body.description.map_or(Patch::Unchanged, Patch::Set),
        extra,
        end_time: body.end_time.map_or(Patch::Unchanged, Patch::Set),
        ..ProjectUpdate::default()
    };
    // `evaluate()`'s final PATCH sets the dataset version it ran on: the
    // SDK has ended the experiment (the store marks experiments only).
    update.mark_ended = update.dataset_version_time().is_some();
    let project = state
        .meta()
        .projects()
        .update(tenant.scope(), id, update)
        .await
        .map_err(|e| meta_error(&e))?
        .ok_or_else(not_found)?;
    if renamed {
        forget_project(&state, tenant.scope(), id);
    }
    Ok(Json(session_json(&project)).into_response())
}

/// Makes this process's ingest forget a deleted or renamed project.
fn forget_project(state: &AppState, scope: &WorkspaceScope, id: ProjectId) {
    if let Some(ingest) = state.ingest() {
        ingest.forget_project(scope, id);
    }
}

/// `DELETE /sessions/{session_id}`. The project disappears at once; its
/// runs stay in the trace store, unreachable through it.
pub async fn delete(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    Path(id): Path<String>,
) -> Result<Response, LangSmithError> {
    let id = session_id(&id)?;
    if state
        .meta()
        .projects()
        .get(tenant.scope(), id)
        .await
        .map_err(|e| meta_error(&e))?
        .is_none()
    {
        return Err(not_found());
    }
    crate::deletion::put_project_tombstone(&state, tenant.scope(), id)
        .await
        .map_err(|err| LangSmithError::new(err.code, err.message))?;
    if state
        .meta()
        .projects()
        .delete(tenant.scope(), id)
        .await
        .map_err(|e| meta_error(&e))?
    {
        forget_project(&state, tenant.scope(), id);
        Ok(StatusCode::NO_CONTENT.into_response())
    } else {
        Err(not_found())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_store_failure_hides_its_cause_but_not_a_client_error() {
        let unavailable = store_error(&"private cause", ErrorCode::Unavailable, "a read");
        assert_eq!(unavailable.detail, "a store is unavailable; retry later");
        let internal = store_error(&"private cause", ErrorCode::Internal, "a read");
        assert_eq!(internal.detail, "internal error");
        let conflict = store_error(&"what happened", ErrorCode::Conflict, "a read");
        assert_eq!(conflict.detail, "what happened");
        assert_eq!(conflict.code, ErrorCode::Conflict);
    }

    #[test]
    fn a_taken_id_or_name_answers_conflict() {
        for constraint in [PROJECT_NAME_CONSTRAINT, PROJECT_ID_CONSTRAINT] {
            let answer = meta_error(&MetaError::Conflict {
                constraint: Some(constraint.to_owned()),
            });
            assert_eq!(answer.code, ErrorCode::Conflict);
            assert_eq!(answer.detail, "Session already exists");
        }
    }

    #[test]
    fn a_session_name_is_1_to_1024_bytes_without_nul() {
        assert!(check_name("n").is_ok());
        assert!(check_name(&"n".repeat(1024)).is_ok());
        assert!(check_name("").is_err());
        assert!(check_name(&"n".repeat(1025)).is_err());
        assert!(check_name("a\0b").is_err());
    }
}
