//! The LangSmith ingest endpoints (`docs/contracts/langsmith-compat.md`
//! sections 4.4 to 4.6): thin adapters onto
//! [`orrery_ingest::LangSmithIngest`].
//!
//! Each handler authenticates the request (`x-api-key`, `X-Tenant-Id`)
//! before reading its body, hands the body to ingest as a stream, and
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
use orrery_ingest::{IngestError, LangSmithIngest, RequestInfo};
use serde_json::json;

use crate::auth::{LangSmithApi, Tenant};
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

fn request_info<'a>(
    tenant: &Tenant<LangSmithApi>,
    uri: &'a OriginalUri,
    headers: &'a HeaderMap,
) -> RequestInfo<'a> {
    RequestInfo {
        scope: *tenant.scope(),
        path: uri.path(),
        content_type: header(headers, header::CONTENT_TYPE),
        content_encoding: header(headers, header::CONTENT_ENCODING),
        content_length: header(headers, header::CONTENT_LENGTH).and_then(|v| v.parse().ok()),
    }
}

fn ingest(state: &AppState) -> Option<&LangSmithIngest> {
    state.ingest()
}

/// `POST /langsmith/runs/multipart`.
pub async fn multipart(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    uri: OriginalUri,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let Some(ingest) = ingest(&state) else {
        return not_served();
    };
    let info = request_info(&tenant, &uri, &headers);
    match ingest.multipart(info, body.into_data_stream()).await {
        Ok(_) => accepted(),
        Err(err) => failed(&err),
    }
}

/// `POST /langsmith/runs/batch`.
pub async fn batch(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    uri: OriginalUri,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let Some(ingest) = ingest(&state) else {
        return not_served();
    };
    let info = request_info(&tenant, &uri, &headers);
    match ingest.batch(info, body.into_data_stream()).await {
        Ok(_) => accepted(),
        Err(err) => failed(&err),
    }
}

/// `POST /langsmith/runs`.
pub async fn create_run(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    uri: OriginalUri,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let Some(ingest) = ingest(&state) else {
        return not_served();
    };
    let info = request_info(&tenant, &uri, &headers);
    match ingest.create_run(info, body.into_data_stream()).await {
        Ok(()) => accepted(),
        Err(err) => failed(&err),
    }
}

/// `PATCH /langsmith/runs/{run_id}`.
pub async fn update_run(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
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
    let info = request_info(&tenant, &uri, &headers);
    match ingest
        .update_run(info, run_id, body.into_data_stream())
        .await
    {
        Ok(()) => accepted(),
        Err(err) => failed(&err),
    }
}
