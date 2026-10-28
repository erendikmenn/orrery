//! Trace trees (`api/openapi.yaml`, tag Traces).

use axum::Json;
use axum::extract::{Path, State};
use axum::response::{IntoResponse as _, Response};
use orrery_core::ids::TraceId;

use crate::auth::Tenant;
use crate::error::ApiError;
use crate::state::AppState;
use crate::v1::extract::path_id;

/// `GET /traces/{trace_id}`: every run of the trace as a payload-free
/// skeleton in `dotted_order` order, with placeholders for parents that
/// have not arrived (at most 50,000 runs; `run_count` counts them all).
pub async fn get(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(trace_id): Path<String>,
) -> Result<Response, ApiError> {
    let id: TraceId = path_id(&trace_id, "trace")?;
    let tree = state
        .storage()
        .get_trace(tenant.scope(), id)
        .await?
        .ok_or_else(|| ApiError::not_found("trace"))?;
    Ok(Json(tree).into_response())
}
