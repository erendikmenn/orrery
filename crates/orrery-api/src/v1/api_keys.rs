//! API keys (`api/openapi.yaml`, tag API keys) of the caller's workspace.
//!
//! A key is returned in full once, when it is created; lists show its
//! prefix and metadata only. Revoking a key makes this process forget its
//! cached record at once; other processes refuse it within the key
//! cache's lifetime (10 seconds, `docs/architecture.md` section 7).
//!
//! A key is a `member` or an `admin` (ADR 0034). Any key of the workspace
//! creates and revokes member keys; only an admin principal (an admin key
//! or the local user) creates or revokes an admin key, so a member key
//! cannot raise itself to admin.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse as _, Response};
use orrery_core::error::ValidationError;
use orrery_core::ids::ApiKeyId;
use orrery_core::time::Timestamp;
use orrery_meta::{ApiKeyRecord, ApiKeyRole};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::auth::Tenant;
use crate::error::ApiError;
use crate::state::AppState;
use crate::v1::extract::{ApiJson, check_name, path_id};

/// The `ApiKey` schema.
fn key_json(record: &ApiKeyRecord) -> Value {
    json!({
        "id": record.id,
        "name": record.name,
        "prefix": record.prefix,
        "created_at": record.created_at,
        "last_used_at": record.last_used_at,
        "expires_at": record.expires_at,
        "revoked_at": record.revoked_at,
        "role": record.role.as_str(),
    })
}

/// `GET /api-keys`: every key of the workspace, revoked ones included,
/// newest first.
pub async fn list(State(state): State<AppState>, tenant: Tenant) -> Result<Response, ApiError> {
    let keys = state.meta().api_keys().list(tenant.scope()).await?;
    let items: Vec<Value> = keys.iter().map(key_json).collect();
    Ok(Json(json!({ "items": items })).into_response())
}

/// `ApiKeyCreate`.
#[derive(Deserialize)]
pub struct ApiKeyCreate {
    name: String,
    #[serde(default)]
    expires_at: Option<Timestamp>,
    #[serde(default)]
    role: Option<String>,
}

/// `POST /api-keys`: a new key of the workspace, returned in full once.
pub async fn create(
    State(state): State<AppState>,
    tenant: Tenant,
    ApiJson(body): ApiJson<ApiKeyCreate>,
) -> Result<Response, ApiError> {
    check_name("name", &body.name)?;
    if body.expires_at.is_some_and(|at| at <= Timestamp::now()) {
        return Err(ApiError::invalid(&ValidationError::new(
            "expires_at",
            "must be in the future",
        )));
    }
    let role = match body.role.as_deref() {
        None => ApiKeyRole::Member,
        Some(text) => ApiKeyRole::parse(text).ok_or_else(|| {
            ApiError::invalid(&ValidationError::new("role", "must be member or admin"))
        })?,
    };
    if role == ApiKeyRole::Admin {
        tenant.require_admin()?;
    }
    let created = state
        .meta()
        .api_keys()
        .create_with_role(tenant.scope(), &body.name, body.expires_at, role)
        .await?;
    let mut key = key_json(&created.record);
    if let Value::Object(fields) = &mut key {
        fields.insert("key".to_owned(), Value::from(created.key.expose().as_str()));
    }
    tracing::info!(prefix = %created.record.prefix, role = %role, "API key created");
    Ok((StatusCode::CREATED, Json(key)).into_response())
}

/// `DELETE /api-keys/{api_key_id}`: revokes the key; an admin key only
/// for an admin principal. A key's role never changes, so reading it
/// before the revocation cannot race.
pub async fn revoke(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(api_key_id): Path<String>,
) -> Result<Response, ApiError> {
    let id: ApiKeyId = path_id(&api_key_id, "API key")?;
    let existing = state
        .meta()
        .api_keys()
        .get(tenant.scope(), id)
        .await?
        .ok_or_else(|| ApiError::not_found("API key"))?;
    if existing.role == ApiKeyRole::Admin {
        tenant.require_admin()?;
    }
    let record = state
        .meta()
        .api_keys()
        .revoke(tenant.scope(), id)
        .await?
        .ok_or_else(|| ApiError::not_found("API key"))?;
    state.auth().forget_key(&record.prefix);
    tracing::info!(prefix = %record.prefix, "API key revoked");
    Ok(StatusCode::NO_CONTENT.into_response())
}
