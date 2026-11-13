//! Jobs (`api/openapi.yaml`, tag Jobs), for users and the UI: list, read,
//! retry and cancel the workspace's jobs. Jobs are created by orrery
//! itself (rules, the experiment runner, credential checks).

use axum::Json;
use axum::extract::{Path, State};
use axum::response::{IntoResponse as _, Response};
use orrery_core::error::{ErrorCode, HasErrorCode as _, ValidationError};
use orrery_core::ids::{JobId, ProjectId, RuleId};
use orrery_core::job::{JobKind, JobStatus};
use orrery_core::page::{DEFAULT_PAGE_SIZE, validate_limit};
use orrery_queue::{Job, JobFilter, QueueError};
use serde_json::{Value, json};

use crate::auth::Tenant;
use crate::error::ApiError;
use crate::langsmith::request::QueryParams;
use crate::state::AppState;
use crate::v1::extract::path_id;

/// The `Job` schema.
pub fn job_json(job: &Job) -> Value {
    json!({
        "id": job.id,
        "workspace_id": job.workspace_id,
        "kind": job.kind.as_str(),
        "payload": job.payload,
        "status": job.status.as_str(),
        "priority": job.priority.as_str(),
        "attempts": job.attempts,
        "charged_attempts": job.charged_attempts(),
        "requeues": job.requeues,
        "max_attempts": job.max_attempts,
        "run_after": job.run_after,
        "locked_until": job.locked_until,
        "first_leased_at": job.first_leased_at,
        "idempotency_key": job.idempotency_key,
        "last_error": job.last_error,
        "result": job.result,
        "usage": {
            "prompt_tokens": job.usage.prompt_tokens,
            "completion_tokens": job.usage.completion_tokens,
            "llm_calls": job.usage.llm_calls,
        },
        "rule_id": job.rule_id,
        "experiment_id": job.experiment_id,
        "created_at": job.created_at,
        "updated_at": job.updated_at,
        "finished_at": job.finished_at,
    })
}

/// A queue error in the API's shape: 404 for a job of no workspace's,
/// 409 for a state that does not allow the change.
pub fn queue_error(error: QueueError) -> ApiError {
    match error {
        QueueError::NotFound => ApiError::not_found("job"),
        QueueError::LeaseLost => {
            ApiError::new(ErrorCode::Conflict, "the lease is no longer current")
        }
        QueueError::Conflict(message) => ApiError::new(ErrorCode::Conflict, message),
        QueueError::Invalid(error) => ApiError::invalid(&error),
        QueueError::Store(error) => error.into(),
        QueueError::RateLimited { .. } => ApiError::new(
            ErrorCode::Overloaded,
            "the credential's rate limit is exhausted; retry later",
        ),
        other => {
            let code = other.error_code();
            tracing::error!(error = %other, "a queue operation failed");
            ApiError::new(code, "internal error")
        }
    }
}

fn invalid(field: &str, message: &str) -> ApiError {
    ApiError::invalid(&ValidationError::new(field, message))
}

/// The filter of `GET /jobs`.
fn filter(params: &QueryParams) -> Result<JobFilter, ApiError> {
    let kinds = params
        .all("kind")
        .iter()
        .map(|kind| JobKind::new(kind).map_err(|_| invalid("kind", "is not a job kind")))
        .collect::<Result<Vec<_>, _>>()?;
    let statuses = params
        .all("status")
        .iter()
        .map(|status| {
            JobStatus::parse(status).ok_or_else(|| invalid("status", "is not a job status"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let rule_id = params
        .get("rule_id")
        .map(|id| {
            id.parse::<RuleId>()
                .map_err(|_| invalid("rule_id", "must be a UUID"))
        })
        .transpose()?;
    let experiment_id = params
        .get("experiment_id")
        .map(|id| {
            id.parse::<ProjectId>()
                .map_err(|_| invalid("experiment_id", "must be a UUID"))
        })
        .transpose()?;
    Ok(JobFilter {
        kinds,
        statuses,
        rule_id,
        experiment_id,
    })
}

/// `GET /jobs`: the workspace's jobs, newest first.
pub async fn list(
    State(state): State<AppState>,
    tenant: Tenant,
    params: QueryParams,
) -> Result<Response, ApiError> {
    let filter = filter(&params)?;
    let limit: u32 = params
        .get("limit")
        .map(|text| {
            text.parse()
                .map_err(|_| invalid("limit", "must be a number"))
        })
        .transpose()?
        .unwrap_or(DEFAULT_PAGE_SIZE);
    let limit = validate_limit(limit)?;
    let page = state
        .queue()
        .list(tenant.scope(), &filter, limit, params.get("cursor"))
        .await
        .map_err(|error| match error {
            QueueError::Store(orrery_meta::MetaError::InvalidCursor) => {
                invalid("cursor", "is not a cursor of this list")
            }
            QueueError::Store(orrery_meta::MetaError::CursorVersionUnsupported) => {
                ApiError::cursor_version_unsupported()
            }
            other => queue_error(other),
        })?;
    let items: Vec<Value> = page.items.iter().map(job_json).collect();
    Ok(Json(json!({ "items": items, "next_cursor": page.next_cursor })).into_response())
}

/// `GET /jobs/{job_id}`.
pub async fn get(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(job_id): Path<String>,
) -> Result<Response, ApiError> {
    let id: JobId = path_id(&job_id, "job")?;
    let job = state
        .queue()
        .get(tenant.scope(), id)
        .await
        .map_err(queue_error)?
        .ok_or_else(|| ApiError::not_found("job"))?;
    Ok(Json(job_json(&job)).into_response())
}

/// `POST /jobs/{job_id}/retry`: a failed or cancelled job, queued again.
pub async fn retry(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(job_id): Path<String>,
) -> Result<Response, ApiError> {
    let id: JobId = path_id(&job_id, "job")?;
    let existing = state
        .queue()
        .get(tenant.scope(), id)
        .await
        .map_err(queue_error)?;
    if existing.as_ref().is_some_and(|job| job.runner_owned) {
        return Err(ApiError::new(
            ErrorCode::Conflict,
            "retry failed items through the experiment",
        ));
    }
    let job = state
        .queue()
        .retry(tenant.scope(), id)
        .await
        .map_err(queue_error)?;
    tracing::info!(job = %job.id, kind = %job.kind, "job queued again by a user");
    Ok(Json(job_json(&job)).into_response())
}

/// `POST /jobs/{job_id}/cancel`: a queued or leased job, cancelled.
pub async fn cancel(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(job_id): Path<String>,
) -> Result<Response, ApiError> {
    let id: JobId = path_id(&job_id, "job")?;
    let job = state
        .queue()
        .cancel(tenant.scope(), id)
        .await
        .map_err(queue_error)?;
    tracing::info!(job = %job.id, kind = %job.kind, "job cancelled by a user");
    Ok(Json(job_json(&job)).into_response())
}
