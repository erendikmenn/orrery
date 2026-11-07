//! Threads (`api/openapi.yaml`, tag Threads): a project's root runs
//! grouped by thread id (`docs/contracts/data-model.md` section 7).

use axum::Json;
use axum::extract::{Path, State};
use axum::response::{IntoResponse as _, Response};
use orrery_core::thread::{MAX_THREAD_ID_LEN, ThreadQuery, ThreadTurnsQuery};
use orrery_core::time::Timestamp;

use crate::auth::Tenant;
use crate::error::ApiError;
use crate::state::AppState;
use crate::v1::extract::{ApiJson, ApiQuery};
use crate::v1::projects::live_project;

/// `POST /projects/{project_id}/threads/query`: the threads with a turn
/// in the time range, most recently active first.
pub async fn query(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(project_id): Path<String>,
    ApiJson(query): ApiJson<ThreadQuery>,
) -> Result<Response, ApiError> {
    query.validate()?;
    let project = live_project(&state, tenant.scope(), &project_id).await?;
    let page = state
        .storage()
        .query_threads(tenant.scope(), project.id, &query)
        .await?;
    Ok(Json(page).into_response())
}

/// `GET /projects/{project_id}/threads/{thread_id}`: the thread's summary
/// and a page of its turns in start order.
pub async fn get(
    State(state): State<AppState>,
    tenant: Tenant,
    Path((project_id, thread_id)): Path<(String, String)>,
    ApiQuery(query): ApiQuery<ThreadTurnsQuery>,
) -> Result<Response, ApiError> {
    query.validate()?;
    let project = live_project(&state, tenant.scope(), &project_id).await?;
    if thread_id.is_empty() || thread_id.len() > MAX_THREAD_ID_LEN {
        return Err(ApiError::not_found("thread"));
    }
    let thread = state
        .storage()
        .get_thread(
            tenant.scope(),
            project.id,
            &thread_id,
            &query,
            Timestamp::now(),
        )
        .await?
        .ok_or_else(|| ApiError::not_found("thread"))?;
    Ok(Json(thread).into_response())
}
