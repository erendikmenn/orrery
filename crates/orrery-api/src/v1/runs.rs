//! Runs (`api/openapi.yaml`, tag Runs): queries over the merged run state.

use axum::Json;
use axum::extract::State;
use axum::response::{IntoResponse as _, Response};
use orrery_core::query::RunQuery;

use crate::auth::Tenant;
use crate::error::ApiError;
use crate::state::AppState;
use crate::v1::extract::ApiJson;

/// `POST /runs/query`: filters, full-text search, sort and cursor pages
/// over the runs of up to 50 projects within a start-time range, with
/// payload previews.
pub async fn query(
    State(state): State<AppState>,
    tenant: Tenant,
    ApiJson(query): ApiJson<RunQuery>,
) -> Result<Response, ApiError> {
    query.validate()?;
    let page = state.storage().query_runs(tenant.scope(), &query).await?;
    Ok(Json(page).into_response())
}
