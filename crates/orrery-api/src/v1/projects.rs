//! Projects (`api/openapi.yaml`, tag Projects) and their statistics (tag
//! Stats).
//!
//! A project's `metadata` is the `metadata` object of its LangSmith
//! session `extra`; the rest of `extra` (SDK settings, orrery's progress
//! hints) is not part of this API and survives every update.
//! `last_run_start_time` comes from the trace store.

use std::collections::HashMap;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse as _, Response};
use orrery_core::error::{ErrorCode, ValidationError};
use orrery_core::ids::{DatasetId, ProjectId, WorkspaceScope};
use orrery_core::page::{default_page_size, validate_limit};
use orrery_core::patch::{self, Patch};
use orrery_core::query::TimeRange;
use orrery_core::stats::{StatsInterval, StatsQuery};
use orrery_core::time::Timestamp;
use orrery_meta::{
    NewProject, PROJECT_NAME_CONSTRAINT, Project, ProjectFilter, ProjectKind, ProjectUpdate,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::auth::Tenant;
use crate::error::ApiError;
use crate::state::AppState;
use crate::v1::extract::{ApiJson, ApiQuery, check_name, path_id};

/// The `metadata` object of a project's `extra`.
fn metadata_of(project: &Project) -> Value {
    match project.extra.get("metadata") {
        Some(Value::Object(metadata)) => Value::Object(metadata.clone()),
        _ => Value::Object(Map::new()),
    }
}

/// The `Project` schema.
pub fn project_json(project: &Project, last_run_start_time: Option<Timestamp>) -> Value {
    json!({
        "id": project.id,
        "workspace_id": project.workspace_id,
        "name": project.name,
        "description": project.description,
        "kind": project.kind.as_str(),
        "metadata": metadata_of(project),
        "reference_dataset_id": project.reference_dataset_id,
        "reference_dataset_version": project.reference_dataset_version,
        "start_time": project.start_time,
        "end_time": project.end_time,
        "heartbeat_ttl_seconds": project.heartbeat_ttl_seconds,
        "last_run_start_time": last_run_start_time,
        "created_at": project.created_at,
        "updated_at": project.updated_at,
    })
}

/// A live project of the workspace, or 404.
pub async fn live_project(
    state: &AppState,
    scope: &WorkspaceScope,
    project_id: &str,
) -> Result<Project, ApiError> {
    let id: ProjectId = path_id(project_id, "project")?;
    state
        .meta()
        .projects()
        .get(scope, id)
        .await?
        .ok_or_else(|| ApiError::not_found("project"))
}

/// The latest run start time of each project.
async fn last_starts(
    state: &AppState,
    scope: &WorkspaceScope,
    projects: &[Project],
) -> Result<HashMap<ProjectId, Timestamp>, ApiError> {
    let ids: Vec<ProjectId> = projects.iter().map(|p| p.id).collect();
    Ok(state.storage().last_run_starts(scope, &ids).await?)
}

/// A name conflict, or another store error.
fn name_taken(error: orrery_meta::MetaError) -> ApiError {
    if error.violates(PROJECT_NAME_CONSTRAINT) {
        ApiError::new(
            ErrorCode::Conflict,
            "a project of the workspace has this name",
        )
    } else {
        error.into()
    }
}

/// The query of `GET /projects`.
#[derive(Deserialize)]
pub struct ListQuery {
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    name_contains: Option<String>,
    #[serde(default)]
    reference_dataset_id: Option<DatasetId>,
    #[serde(default)]
    cursor: Option<String>,
    #[serde(default = "default_page_size")]
    limit: u32,
}

/// `GET /projects`.
pub async fn list(
    State(state): State<AppState>,
    tenant: Tenant,
    ApiQuery(query): ApiQuery<ListQuery>,
) -> Result<Response, ApiError> {
    let limit = validate_limit(query.limit)?;
    let kind = match query.kind.as_deref() {
        None => None,
        Some("tracing") => Some(ProjectKind::Tracing),
        Some("experiment") => Some(ProjectKind::Experiment),
        Some(_) => {
            return Err(ApiError::invalid(&ValidationError::new(
                "kind",
                "must be tracing or experiment",
            )));
        }
    };
    let filter = ProjectFilter {
        kind,
        name_contains: query.name_contains,
        reference_dataset_id: query.reference_dataset_id,
        ..ProjectFilter::default()
    };
    let page = state
        .meta()
        .projects()
        .list(tenant.scope(), &filter, limit, query.cursor.as_deref())
        .await?;
    let starts = last_starts(&state, tenant.scope(), &page.items).await?;
    let items: Vec<Value> = page
        .items
        .iter()
        .map(|p| project_json(p, starts.get(&p.id).copied()))
        .collect();
    Ok(Json(json!({"items": items, "next_cursor": page.next_cursor})).into_response())
}

/// A heartbeat TTL: at least one second.
fn check_ttl(ttl: Option<u32>) -> Result<(), ApiError> {
    if ttl == Some(0) {
        return Err(ApiError::invalid(&ValidationError::new(
            "heartbeat_ttl_seconds",
            "must be at least 1",
        )));
    }
    Ok(())
}

/// `ProjectCreate`.
#[derive(Deserialize)]
pub struct ProjectCreate {
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    metadata: Option<Map<String, Value>>,
    #[serde(default)]
    heartbeat_ttl_seconds: Option<u32>,
}

/// `POST /projects`: a tracing project.
pub async fn create(
    State(state): State<AppState>,
    tenant: Tenant,
    ApiJson(body): ApiJson<ProjectCreate>,
) -> Result<Response, ApiError> {
    check_name("name", &body.name)?;
    check_ttl(body.heartbeat_ttl_seconds)?;
    let mut extra = Map::new();
    if let Some(metadata) = body.metadata {
        extra.insert("metadata".to_owned(), Value::Object(metadata));
    }
    let project = state
        .meta()
        .projects()
        .create(
            tenant.scope(),
            NewProject {
                description: body.description,
                extra,
                heartbeat_ttl_seconds: body.heartbeat_ttl_seconds,
                ..NewProject::named(body.name)
            },
        )
        .await
        .map_err(name_taken)?;
    Ok((StatusCode::CREATED, Json(project_json(&project, None))).into_response())
}

/// `GET /projects/{project_id}`.
pub async fn get(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(project_id): Path<String>,
) -> Result<Response, ApiError> {
    let project = live_project(&state, tenant.scope(), &project_id).await?;
    let starts = last_starts(&state, tenant.scope(), std::slice::from_ref(&project)).await?;
    Ok(Json(project_json(&project, starts.get(&project.id).copied())).into_response())
}

/// `ProjectUpdate` (JSON Merge Patch).
#[derive(Deserialize)]
pub struct ProjectPatch {
    #[serde(default, deserialize_with = "patch::present")]
    name: Option<String>,
    #[serde(default, deserialize_with = "patch::deserialize")]
    description: Patch<String>,
    #[serde(default, deserialize_with = "patch::present")]
    metadata: Option<Map<String, Value>>,
    #[serde(default, deserialize_with = "patch::deserialize")]
    end_time: Patch<Timestamp>,
    #[serde(default, deserialize_with = "patch::deserialize")]
    heartbeat_ttl_seconds: Patch<u32>,
}

/// `PATCH /projects/{project_id}`.
pub async fn update(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(project_id): Path<String>,
    ApiJson(body): ApiJson<ProjectPatch>,
) -> Result<Response, ApiError> {
    let id: ProjectId = path_id(&project_id, "project")?;
    if let Some(name) = &body.name {
        check_name("name", name)?;
    }
    let renamed = body.name.is_some();
    if let Patch::Set(ttl) = body.heartbeat_ttl_seconds {
        check_ttl(Some(ttl))?;
    }
    let project = state
        .meta()
        .projects()
        .update(
            tenant.scope(),
            id,
            ProjectUpdate {
                name: body.name,
                description: body.description,
                metadata: body.metadata,
                end_time: body.end_time,
                heartbeat_ttl_seconds: body.heartbeat_ttl_seconds,
                ..ProjectUpdate::default()
            },
        )
        .await
        .map_err(name_taken)?
        .ok_or_else(|| ApiError::not_found("project"))?;
    if renamed {
        forget_project(&state, tenant.scope(), id);
    }
    let starts = last_starts(&state, tenant.scope(), std::slice::from_ref(&project)).await?;
    Ok(Json(project_json(&project, starts.get(&project.id).copied())).into_response())
}

/// `DELETE /projects/{project_id}`. The project disappears at once; its
/// runs stay in the trace store, unreachable through it.
pub async fn delete(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(project_id): Path<String>,
) -> Result<Response, ApiError> {
    let id: ProjectId = path_id(&project_id, "project")?;
    if state
        .meta()
        .projects()
        .get(tenant.scope(), id)
        .await?
        .is_none()
    {
        return Err(ApiError::not_found("project"));
    }
    // Durable before the delete is acknowledged: a restored deployment
    // applies it again (ADR 0034).
    state
        .blob()
        .put_tombstone(
            tenant.scope().workspace_id(),
            &orrery_blob::Tombstone {
                kind: orrery_blob::TombstoneKind::Project,
                project_id: Some(id),
                trace_ids: Vec::new(),
                run_ids: Vec::new(),
                feedback_ids: Vec::new(),
                deleted_at: Timestamp::now(),
                hours: Vec::new(),
                created_before: None,
            },
        )
        .await
        .map_err(|_| ApiError::new(ErrorCode::Unavailable, "the blob store is unavailable"))?;
    if state.meta().projects().delete(tenant.scope(), id).await? {
        forget_project(&state, tenant.scope(), id);
        Ok(StatusCode::NO_CONTENT.into_response())
    } else {
        Err(ApiError::not_found("project"))
    }
}

/// Makes this process's ingest forget a deleted or renamed project, so
/// runs sent next never land in it or under its old name.
fn forget_project(state: &AppState, scope: &WorkspaceScope, id: ProjectId) {
    if let Some(ingest) = state.ingest() {
        ingest.forget_project(scope, id);
    }
}

/// The query of `GET /projects/{project_id}/stats`.
#[derive(Deserialize)]
pub struct StatsParams {
    from: Timestamp,
    to: Timestamp,
    #[serde(default)]
    interval: StatsInterval,
    #[serde(default = "yes")]
    root_only: bool,
}

const fn yes() -> bool {
    true
}

/// `GET /projects/{project_id}/stats`.
pub async fn stats(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(project_id): Path<String>,
    ApiQuery(params): ApiQuery<StatsParams>,
) -> Result<Response, ApiError> {
    let project = live_project(&state, tenant.scope(), &project_id).await?;
    let query = StatsQuery {
        from: params.from,
        to: params.to,
        interval: params.interval,
        root_only: params.root_only,
    };
    query.validate()?;
    let storage = state.storage();
    let range = TimeRange {
        from: query.from,
        to: query.to,
    };
    let (project_stats, rootless, feedback) = tokio::join!(
        storage.project_stats(tenant.scope(), project.id, &query),
        storage.project_rootless_counts(tenant.scope(), project.id, &query),
        storage.project_feedback_stats(tenant.scope(), project.id, Some(&range)),
    );
    let (mut project_stats, feedback) = (project_stats?, feedback?);
    project_stats.add_rootless(&rootless?);
    let Ok(Value::Object(mut body)) = serde_json::to_value(&project_stats) else {
        tracing::error!("project stats did not serialize to an object");
        return Err(ApiError::new(ErrorCode::Internal, "internal error"));
    };
    body.insert("feedback_stats".to_owned(), json!(feedback.runs));
    body.insert("project_feedback_stats".to_owned(), json!(feedback.project));
    Ok(Json(Value::Object(body)).into_response())
}
