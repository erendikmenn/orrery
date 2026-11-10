//! Feedback config management as sent by Python 0.14.13 and JS 0.11.2.

use super::request::{LangSmithJson, QueryParams};
use crate::{
    auth::{LangSmithApi, Tenant},
    error::{ApiError, LangSmithError},
    state::AppState,
};
use axum::{
    Json,
    extract::State,
    http::StatusCode,
    response::{IntoResponse as _, Response},
};
use orrery_core::{error::ErrorCode, feedback_config::FeedbackConfig};
use orrery_meta::{FeedbackConfigFilter, StoredFeedbackConfig};
use serde::Deserialize;
use serde_json::{Value, json};

fn invalid(message: impl Into<String>) -> LangSmithError {
    LangSmithError::new(ErrorCode::Unprocessable, message)
}

fn failed(error: impl Into<ApiError>) -> LangSmithError {
    let error = error.into();
    LangSmithError::new(error.code, error.message)
}

fn key(key: &str) -> Result<(), LangSmithError> {
    orrery_meta::annotations::check_text("feedback_key", key, 256, false)
        .map_err(|e| invalid(e.to_string()))
}

fn render(tenant: &Tenant<LangSmithApi>, stored: &StoredFeedbackConfig) -> Value {
    json!({
        "feedback_key": stored.feedback_key,
        "feedback_config": crate::v1::feedback::config_json(&stored.config),
        "tenant_id": tenant.workspace_id(),
        "modified_at": stored.modified_at,
        "is_lower_score_better": stored.is_lower_score_better,
        "is_enforced": true,
    })
}

/// Create/update shapes shared by both installed SDKs.
#[derive(Deserialize)]
pub struct Body {
    feedback_key: String,
    #[serde(default)]
    feedback_config: Option<Value>,
    #[serde(default)]
    is_lower_score_better: Option<bool>,
}

fn config(value: Option<&Value>) -> Result<Option<FeedbackConfig>, LangSmithError> {
    value
        .map(FeedbackConfig::from_json)
        .transpose()
        .map_err(|e| invalid(e.to_string()))
}

/// `POST /feedback-configs`: identical creates are idempotent; different
/// configs on the same key are 400. Explicit direction updates are atomic.
pub async fn create(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    LangSmithJson(body): LangSmithJson<Body>,
) -> Result<Response, LangSmithError> {
    key(&body.feedback_key)?;
    let config = config(body.feedback_config.as_ref())?
        .ok_or_else(|| invalid("feedback_config is required"))?;
    let stored = state
        .meta()
        .feedback_configs()
        .create_if_same(
            tenant.scope(),
            &body.feedback_key,
            &config,
            body.is_lower_score_better,
        )
        .await
        .map_err(failed)?
        .ok_or_else(|| {
            LangSmithError::new(
                ErrorCode::InvalidRequest,
                "the key already has a different feedback config",
            )
        })?;
    Ok(Json(render(&tenant, &stored)).into_response())
}

/// `PATCH /feedback-configs`: absent properties remain unchanged.
pub async fn update(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    LangSmithJson(body): LangSmithJson<Body>,
) -> Result<Response, LangSmithError> {
    key(&body.feedback_key)?;
    let config = config(body.feedback_config.as_ref())?;
    let stored = state
        .meta()
        .feedback_configs()
        .patch(
            tenant.scope(),
            &body.feedback_key,
            config.as_ref(),
            body.is_lower_score_better,
        )
        .await
        .map_err(failed)?
        .ok_or_else(|| LangSmithError::new(ErrorCode::NotFound, "feedback config not found"))?;
    Ok(Json(render(&tenant, &stored)).into_response())
}

/// `GET /feedback-configs`: repeated key filters and SDK offset pages.
pub async fn list(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    params: QueryParams,
) -> Result<Response, LangSmithError> {
    let limit = crate::v1::annotations::number(&params, "limit", 100).map_err(failed)?;
    if !(1..=100).contains(&limit) || params.all("key").len() > 100 {
        return Err(invalid("at most 100 keys; limit must be 1 to 100"));
    }
    let filter = FeedbackConfigFilter {
        keys: params.all("key"),
        key_contains: params.get("name_contains"),
        limit,
        offset: crate::v1::annotations::number(&params, "offset", 0).map_err(failed)?,
    };
    let rows = state
        .meta()
        .feedback_configs()
        .list(tenant.scope(), &filter)
        .await
        .map_err(failed)?;
    Ok(Json(rows.iter().map(|r| render(&tenant, r)).collect::<Vec<_>>()).into_response())
}

/// `DELETE /feedback-configs?feedback_key=...`: a rubric keeps its config.
pub async fn delete(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    params: QueryParams,
) -> Result<Response, LangSmithError> {
    let name = params
        .get("feedback_key")
        .ok_or_else(|| invalid("feedback_key is required"))?;
    key(name)?;
    if !state
        .meta()
        .feedback_configs()
        .delete(tenant.scope(), name)
        .await
        .map_err(failed)?
    {
        return Err(LangSmithError::new(
            ErrorCode::NotFound,
            "feedback config not found",
        ));
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_feedback_key_needs_text_of_at_most_256_bytes() {
        assert!(key("correctness").is_ok());
        assert!(key(&"k".repeat(256)).is_ok());
        assert!(key("").is_err());
        assert!(key(&"k".repeat(257)).is_err());
    }
}
