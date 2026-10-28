//! Feedback configs (`api/openapi.yaml`, tag Feedback configs): how the
//! feedback of a key is read and which feedback it accepts
//! (`docs/contracts/data-model.md` section 10). Feedback on a key with a
//! config must fit it; the first feedback of a key that carries a config
//! also sets it.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse as _, Response};
use orrery_core::error::{ErrorCode, ValidationError};
use orrery_core::feedback::MAX_KEY_LEN;
use orrery_core::feedback_config::FeedbackConfig;
use orrery_meta::{
    FEEDBACK_CONFIG_IN_USE_CONSTRAINT, FeedbackConfigFilter, MAX_FEEDBACK_CONFIGS_PAGE,
    StoredFeedbackConfig,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::auth::Tenant;
use crate::error::ApiError;
use crate::state::AppState;
use crate::v1::extract::ApiJson;
use crate::v1::feedback::config_json;

/// The `FeedbackConfig` schema.
fn stored_json(stored: &StoredFeedbackConfig) -> Value {
    json!({
        "feedback_key": stored.feedback_key,
        "config": config_json(&stored.config),
        "is_lower_score_better": stored.is_lower_score_better,
        "created_at": stored.created_at,
        "modified_at": stored.modified_at,
    })
}

/// A feedback key from the path: 1 to [`MAX_KEY_LEN`] bytes without NUL
/// (which Postgres text cannot hold).
fn key_of(key: &str) -> Result<&str, ApiError> {
    if key.is_empty() || key.len() > MAX_KEY_LEN || key.contains('\0') {
        return Err(ApiError::invalid(&ValidationError::new(
            "feedback_key",
            format!("must be 1 to {MAX_KEY_LEN} bytes without NUL characters"),
        )));
    }
    Ok(key)
}

/// `GET /feedback-configs`: every config of the workspace, by key.
pub async fn list(State(state): State<AppState>, tenant: Tenant) -> Result<Response, ApiError> {
    let configs = state
        .meta()
        .feedback_configs()
        .list(
            tenant.scope(),
            &FeedbackConfigFilter {
                limit: MAX_FEEDBACK_CONFIGS_PAGE,
                ..FeedbackConfigFilter::default()
            },
        )
        .await?;
    let items: Vec<Value> = configs.iter().map(stored_json).collect();
    Ok(Json(json!({"items": items})).into_response())
}

/// `FeedbackConfigWrite`.
#[derive(Deserialize)]
pub struct FeedbackConfigWrite {
    config: Value,
    #[serde(default)]
    is_lower_score_better: bool,
}

/// `PUT /feedback-configs/{feedback_key}`: creates or replaces the config.
/// Feedback stored before keeps its values.
pub async fn put(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(key): Path<String>,
    ApiJson(body): ApiJson<FeedbackConfigWrite>,
) -> Result<Response, ApiError> {
    let key = key_of(&key)?;
    let config = FeedbackConfig::from_json(&body.config)
        .map_err(|e| ApiError::invalid(&e.within("config")))?;
    let stored = state
        .meta()
        .feedback_configs()
        .put(tenant.scope(), key, &config, body.is_lower_score_better)
        .await?;
    tracing::info!("feedback config set");
    Ok(Json(stored_json(&stored)).into_response())
}

/// `DELETE /feedback-configs/{feedback_key}`: 409 while an annotation
/// queue's rubric uses it.
pub async fn delete(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(key): Path<String>,
) -> Result<Response, ApiError> {
    let key = key_of(&key)?;
    let deleted = state
        .meta()
        .feedback_configs()
        .delete(tenant.scope(), key)
        .await
        .map_err(|err| {
            if err.violates(FEEDBACK_CONFIG_IN_USE_CONSTRAINT) {
                ApiError::new(
                    ErrorCode::Conflict,
                    "an annotation queue's rubric uses the feedback config",
                )
            } else {
                ApiError::from(err)
            }
        })?;
    if !deleted {
        return Err(ApiError::not_found("feedback config"));
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_checked() {
        assert!(key_of("correctness").is_ok());
        for bad in [
            String::new(),
            "a\0b".to_owned(),
            "k".repeat(MAX_KEY_LEN + 1),
        ] {
            assert_eq!(key_of(&bad).unwrap_err().code, ErrorCode::InvalidRequest);
        }
    }
}
