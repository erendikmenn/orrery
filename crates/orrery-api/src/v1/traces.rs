//! Trace trees (`api/openapi.yaml`, tag Traces).

use axum::Json;
use axum::extract::{Path, State};
use axum::response::{IntoResponse as _, Response};
use orrery_core::ids::TraceId;

use crate::auth::Actor;
use crate::error::ApiError;
use crate::state::AppState;
use crate::v1::extract::path_id;

/// `GET /traces/{trace_id}`: every run of the trace as a payload-free
/// skeleton in `dotted_order` order, with placeholders for parents that
/// have not arrived (at most 50,000 runs; `run_count` counts them all).
pub async fn get(
    State(state): State<AppState>,
    actor: Actor,
    Path(trace_id): Path<String>,
) -> Result<Response, ApiError> {
    // A job key may read only the traces its grants name.
    actor.require(|job| {
        trace_id
            .parse::<TraceId>()
            .is_ok_and(|id| job.grants.allows_trace(id))
    })?;
    let id: TraceId = path_id(&trace_id, "trace")?;
    let tree = state
        .storage()
        .get_trace(actor.scope(), id)
        .await?
        .ok_or_else(|| ApiError::not_found("trace"))?;
    Ok(Json(tree).into_response())
}
