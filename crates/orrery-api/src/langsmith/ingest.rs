//! The LangSmith ingest endpoints (`docs/contracts/langsmith-compat.md`
//! sections 4.4 to 4.6): thin adapters onto
//! [`orrery_ingest::Ingest`].
//!
//! Each handler authenticates the request (`x-api-key`, `X-Tenant-Id`;
//! a leased job's key may write its own trace only) before reading its
//! body, hands the body to ingest as a stream, and
//! answers **202** `{}` once the request is durable and visible. Errors
//! use the LangSmith shape `{"detail": ...}` with the contract's status:
//! never 404 or 409 from the batch endpoints, 409 for `POST /runs` of a
//! created run, 404 for `PATCH /runs/{id}` of an unknown run without
//! identity, 429/503 with `Retry-After` under backpressure.

use axum::Json;
use axum::body::Body;
use axum::extract::{OriginalUri, Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use orrery_core::error::{ErrorCode, HasErrorCode as _};
use orrery_core::ids::RunId;
use orrery_ingest::{Ingest, IngestError, RequestInfo};
use serde_json::json;

use crate::auth::{Actor, LangSmithApi, Tenant};
use crate::error::LangSmithError;
use crate::state::AppState;

/// The answer to an acknowledged write.
fn accepted() -> Response {
    (StatusCode::ACCEPTED, Json(json!({}))).into_response()
}

fn not_served() -> Response {
    LangSmithError::new(
        ErrorCode::Unavailable,
        "this orrery process does not serve LangSmith ingest",
    )
    .into_response()
}

fn failed(err: &IngestError) -> Response {
    let code = err.error_code();
    if matches!(code, ErrorCode::Internal | ErrorCode::Unavailable) {
        tracing::warn!(error = %err, "a LangSmith ingest request failed");
    } else {
        tracing::debug!(error = %err, "a LangSmith ingest request was refused");
    }
    LangSmithError::new(code, err.to_string()).into_response()
}

fn header(headers: &HeaderMap, name: header::HeaderName) -> Option<&str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

/// The request as ingest sees it. A job key may write only the trace its
/// grants name (403 when it has none).
fn request_info<'a>(
    actor: &'a Actor<LangSmithApi>,
    uri: &'a OriginalUri,
    headers: &'a HeaderMap,
) -> Result<RequestInfo<'a>, LangSmithError> {
    let job_trace = match actor.job() {
        None => None,
        Some(job) => Some(job.grants.trace.as_ref().ok_or_else(|| {
            LangSmithError::new(
                ErrorCode::Forbidden,
                "the job key does not allow writing runs",
            )
        })?),
    };
    Ok(RequestInfo {
        scope: *actor.scope(),
        job_trace,
        path: uri.path(),
        content_type: header(headers, header::CONTENT_TYPE),
        content_encoding: header(headers, header::CONTENT_ENCODING),
        content_length: header(headers, header::CONTENT_LENGTH).and_then(|v| v.parse().ok()),
    })
}

fn ingest(state: &AppState) -> Option<&Ingest> {
    state.ingest()
}

/// `POST /langsmith/runs/multipart`.
pub async fn multipart(
    State(state): State<AppState>,
    actor: Actor<LangSmithApi>,
    uri: OriginalUri,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let Some(ingest) = ingest(&state) else {
        return not_served();
    };
    let info = match request_info(&actor, &uri, &headers) {
        Ok(info) => info,
        Err(error) => return error.into_response(),
    };
    match ingest.multipart(info, body.into_data_stream()).await {
        Ok(_) => accepted(),
        Err(err) => failed(&err),
    }
}

/// `POST /langsmith/runs/batch`.
pub async fn batch(
    State(state): State<AppState>,
    actor: Actor<LangSmithApi>,
    uri: OriginalUri,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let Some(ingest) = ingest(&state) else {
        return not_served();
    };
    let info = match request_info(&actor, &uri, &headers) {
        Ok(info) => info,
        Err(error) => return error.into_response(),
    };
    match ingest.batch(info, body.into_data_stream()).await {
        Ok(_) => accepted(),
        Err(err) => failed(&err),
    }
}

/// `POST /langsmith/runs`.
pub async fn create_run(
    State(state): State<AppState>,
    actor: Actor<LangSmithApi>,
    uri: OriginalUri,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let Some(ingest) = ingest(&state) else {
        return not_served();
    };
    let info = match request_info(&actor, &uri, &headers) {
        Ok(info) => info,
        Err(error) => return error.into_response(),
    };
    match ingest.create_run(info, body.into_data_stream()).await {
        Ok(()) => accepted(),
        Err(err) => failed(&err),
    }
}

/// `PATCH /langsmith/runs/{run_id}`.
pub async fn update_run(
    State(state): State<AppState>,
    actor: Actor<LangSmithApi>,
    Path(run_id): Path<String>,
    uri: OriginalUri,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let Some(ingest) = ingest(&state) else {
        return not_served();
    };
    let Ok(run_id) = run_id.parse::<RunId>() else {
        return LangSmithError::new(ErrorCode::Unprocessable, "run_id must be a UUID")
            .into_response();
    };
    let info = match request_info(&actor, &uri, &headers) {
        Ok(info) => info,
        Err(error) => return error.into_response(),
    };
    match ingest
        .update_run(info, run_id, body.into_data_stream())
        .await
    {
        Ok(()) => accepted(),
        Err(err) => failed(&err),
    }
}

/// `POST /runs/delete`'s body: LangSmith's spec states these two fields.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunsDelete {
    session_id: orrery_core::ids::ProjectId,
    trace_ids: Vec<orrery_core::ids::TraceId>,
}

/// LangSmith's `POST /runs/delete`: an admin principal deletes traces of a
/// session, answered 200 with an empty object. The rows go in the
/// background (`docs/contracts/data-model.md` section 4.4).
pub async fn delete_runs(
    axum::extract::State(state): axum::extract::State<AppState>,
    tenant: Tenant<LangSmithApi>,
    crate::langsmith::request::LangSmithJson(body): crate::langsmith::request::LangSmithJson<
        RunsDelete,
    >,
) -> Result<Response, LangSmithError> {
    if !tenant.is_admin() {
        return Err(LangSmithError::new(
            ErrorCode::Forbidden,
            "this operation needs an admin API key",
        ));
    }
    let requested_by = crate::v1::annotations::caller(tenant.principal());
    crate::deletion::delete_traces(
        &state,
        tenant.scope(),
        body.session_id,
        body.trace_ids,
        &requested_by,
    )
    .await
    .map_err(|err| LangSmithError::new(err.code, err.message))?;
    Ok(axum::Json(serde_json::json!({})).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_process_without_ingest_answers_that_it_is_unavailable() {
        assert_eq!(not_served().status(), StatusCode::SERVICE_UNAVAILABLE);
    }
}
