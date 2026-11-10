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
use orrery_core::redaction::{RedactionPolicy, default_redacted};
use orrery_meta::{StoredRedactionPolicy, WORKSPACE_NAME_CONSTRAINT, Workspace};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::auth::{Principal, Tenant};
use crate::error::ApiError;
use crate::state::AppState;
use crate::v1::annotations::caller;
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

/// The `RedactionPolicy` schema: a workspace that never set one has
/// revision 0 and the defaults.
fn redaction_policy_json(stored: Option<&StoredRedactionPolicy>) -> Value {
    let default = RedactionPolicy::default();
    let policy = stored.map_or(&default, |s| &s.policy);
    let mut effective: Vec<String> = policy.effective().iter().cloned().collect();
    effective.sort();
    json!({
        "revision": stored.map_or(0, |s| s.revision),
        "default_redacted": default_redacted(),
        "keep_keys": policy.keep_keys,
        "drop_keys": policy.drop_keys,
        "effective_keys": effective,
        "changed_by": stored.map(|s| s.changed_by.as_str()),
        "updated_at": stored.map(|s| s.created_at),
    })
}

/// `GET /workspaces/{workspace_id}/redaction-policy`.
pub async fn redaction_policy(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(workspace_id): Path<String>,
) -> Result<Response, ApiError> {
    let tenant = in_workspace(&state, &tenant, &workspace_id).await?;
    let stored = state
        .meta()
        .redaction_policies()
        .current(tenant.scope())
        .await?;
    Ok(Json(redaction_policy_json(stored.as_ref())).into_response())
}

/// `RedactionPolicyUpdate`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RedactionPolicyUpdate {
    keep_keys: Vec<String>,
    drop_keys: Vec<String>,
}

/// `PUT /workspaces/{workspace_id}/redaction-policy`: a new revision, for
/// an admin principal only.
pub async fn set_redaction_policy(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(workspace_id): Path<String>,
    ApiJson(body): ApiJson<RedactionPolicyUpdate>,
) -> Result<Response, ApiError> {
    let tenant = in_workspace(&state, &tenant, &workspace_id).await?;
    tenant.require_admin()?;
    let policy = RedactionPolicy::new(body.keep_keys, body.drop_keys)
        .map_err(|err| ApiError::invalid(&err))?;
    let stored = state
        .meta()
        .redaction_policies()
        .set(tenant.scope(), &policy, &caller(tenant.principal()))
        .await?;
    if let Some(ingest) = state.ingest() {
        ingest.forget_redaction_policy(tenant.scope().workspace_id());
    }
    tracing::info!(
        workspace = %tenant.scope().workspace_id(),
        revision = stored.revision,
        "redaction policy changed"
    );
    Ok(Json(redaction_policy_json(Some(&stored))).into_response())
}
