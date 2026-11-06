//! Workspaces (`api/openapi.yaml`, tag Workspaces).
//!
//! An API key sees only its own workspace; the local user (local mode)
//! every workspace of the default organization, and only it may create
//! workspaces (`docs/architecture.md` section 7). A workspace the caller
//! cannot act in is answered 404, like one that does not exist.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse as _, Response};
use orrery_core::error::ErrorCode;
use orrery_core::ids::WorkspaceId;
use orrery_core::patch;
use orrery_meta::{WORKSPACE_NAME_CONSTRAINT, Workspace};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::auth::{Principal, Tenant};
use crate::error::ApiError;
use crate::state::AppState;
use crate::v1::extract::{ApiJson, check_name, path_id};

/// The `Workspace` schema.
fn workspace_json(workspace: &Workspace) -> Value {
    json!({
        "id": workspace.id,
        "organization_id": workspace.organization_id,
        "name": workspace.name,
        "created_at": workspace.created_at,
    })
}

/// A name conflict, or another store error.
fn name_taken(error: orrery_meta::MetaError) -> ApiError {
    if error.violates(WORKSPACE_NAME_CONSTRAINT) {
        ApiError::new(
            ErrorCode::Conflict,
            "a workspace of the organization has this name",
        )
    } else {
        error.into()
    }
}

/// `GET /workspaces`.
pub async fn list(State(state): State<AppState>, tenant: Tenant) -> Result<Response, ApiError> {
    let workspaces = match tenant.principal() {
        Principal::Local { organization_id } => {
            state
                .meta()
                .workspaces()
                .list_in_organization(organization_id)
                .await?
        }
        Principal::ApiKey { .. } | Principal::Job { .. } => state
            .meta()
            .workspaces()
            .get(tenant.scope())
            .await?
            .into_iter()
            .collect(),
    };
    let items: Vec<Value> = workspaces.iter().map(workspace_json).collect();
    Ok(Json(json!({ "items": items })).into_response())
}

/// `WorkspaceCreate`.
#[derive(Deserialize)]
pub struct WorkspaceCreate {
    name: String,
}

/// `POST /workspaces`: local mode only.
pub async fn create(
    State(state): State<AppState>,
    tenant: Tenant,
    ApiJson(body): ApiJson<WorkspaceCreate>,
) -> Result<Response, ApiError> {
    let Principal::Local { organization_id } = tenant.principal() else {
        return Err(ApiError::new(
            ErrorCode::Forbidden,
            "API keys cannot create workspaces; use `orrery admin create-workspace`",
        ));
    };
    check_name("name", &body.name)?;
    let workspace = state
        .meta()
        .workspaces()
        .create(organization_id, &body.name)
        .await
        .map_err(name_taken)?;
    Ok((StatusCode::CREATED, Json(workspace_json(&workspace))).into_response())
}

/// The tenant acting in the workspace of the path.
async fn in_workspace(
    state: &AppState,
    tenant: &Tenant,
    workspace_id: &str,
) -> Result<Tenant, ApiError> {
    let id: WorkspaceId = path_id(workspace_id, "workspace")?;
    state
        .auth()
        .switch_workspace(tenant, id)
        .await?
        .ok_or_else(|| ApiError::not_found("workspace"))
}

/// `GET /workspaces/{workspace_id}`.
pub async fn get(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(workspace_id): Path<String>,
) -> Result<Response, ApiError> {
    let tenant = in_workspace(&state, &tenant, &workspace_id).await?;
    let workspace = state
        .meta()
        .workspaces()
        .get(tenant.scope())
        .await?
        .ok_or_else(|| ApiError::not_found("workspace"))?;
    Ok(Json(workspace_json(&workspace)).into_response())
}

/// `WorkspaceUpdate`.
#[derive(Deserialize)]
pub struct WorkspaceUpdate {
    #[serde(default, deserialize_with = "patch::present")]
    name: Option<String>,
}

/// `PATCH /workspaces/{workspace_id}`: renames it.
pub async fn update(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(workspace_id): Path<String>,
    ApiJson(body): ApiJson<WorkspaceUpdate>,
) -> Result<Response, ApiError> {
    let tenant = in_workspace(&state, &tenant, &workspace_id).await?;
    let workspaces = state.meta().workspaces();
    let workspace = match &body.name {
        Some(name) => {
            check_name("name", name)?;
            workspaces
                .rename(tenant.scope(), name)
                .await
                .map_err(name_taken)?
        }
        None => workspaces.get(tenant.scope()).await?,
    };
    let workspace = workspace.ok_or_else(|| ApiError::not_found("workspace"))?;
    Ok(Json(workspace_json(&workspace)).into_response())
}
