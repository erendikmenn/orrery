//! Native annotation queue CRUD and shared queue locking.

use crate::v1::extract::{ApiJson, path_id};
use crate::{auth::Tenant, error::ApiError, langsmith::request::QueryParams, state::AppState};
use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse as _, Response},
};
use orrery_core::ids::{AnnotationQueueId, WorkspaceScope};
use orrery_core::page::{default_page_size, validate_limit};
use orrery_meta::{
    AnnotationQueue, AnnotationQueues, MetaError, QueueFilter, QueueSettings, Transaction,
};

/// A queue in the workspace, or 404.
pub(crate) async fn live(
    state: &AppState,
    scope: &WorkspaceScope,
    id: AnnotationQueueId,
) -> Result<AnnotationQueue, ApiError> {
    state
        .meta()
        .annotation_queues()
        .get(scope, id)
        .await?
        .ok_or_else(|| ApiError::not_found("annotation queue"))
}

/// Queue lock shared by settings, reservation, item and review mutations.
pub(crate) async fn locked(
    state: &AppState,
    scope: &WorkspaceScope,
    id: AnnotationQueueId,
) -> Result<(Transaction<'static>, AnnotationQueue), ApiError> {
    let mut tx = state.meta().pool().begin().await.map_err(MetaError::from)?;
    if !AnnotationQueues::lock_with(&mut tx, scope, id).await? {
        return Err(ApiError::not_found("annotation queue"));
    }
    let queue = AnnotationQueues::get_with(&mut tx, scope, id)
        .await?
        .ok_or_else(|| ApiError::not_found("annotation queue"))?;
    Ok((tx, queue))
}

/// `POST /annotation-queues`.
pub async fn create(
    State(state): State<AppState>,
    tenant: Tenant,
    ApiJson(body): ApiJson<QueueSettings>,
) -> Result<Response, ApiError> {
    body.validate()?;
    let queue = state
        .meta()
        .annotation_queues()
        .create(tenant.scope(), AnnotationQueueId::new_v7(), &body)
        .await?;
    Ok((StatusCode::CREATED, Json(queue)).into_response())
}

/// `GET /annotation-queues`.
pub async fn list(
    State(state): State<AppState>,
    tenant: Tenant,
    params: QueryParams,
) -> Result<Response, ApiError> {
    let limit = super::number(&params, "limit", default_page_size())?;
    validate_limit(limit)?;
    let filter = QueueFilter {
        cursor: params.get("cursor").map(str::to_owned),
        limit,
        ..QueueFilter::default()
    };
    let mut reservation = state.read_budget().reservation();
    super::reserve(&state, &mut reservation, u64::from(limit + 1) * 131_072).await?;
    Ok(Json(
        state
            .meta()
            .annotation_queues()
            .list(tenant.scope(), &filter)
            .await?,
    )
    .into_response())
}

/// `GET /annotation-queues/{queue_id}`, including progress.
pub async fn get(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    Ok(
        Json(live(&state, tenant.scope(), path_id(&id, "annotation queue")?).await?)
            .into_response(),
    )
}

/// `PUT /annotation-queues/{queue_id}`.
pub async fn replace(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<QueueSettings>,
) -> Result<Response, ApiError> {
    let id = path_id(&id, "annotation queue")?;
    body.validate()?;
    let (mut tx, _) = locked(&state, tenant.scope(), id).await?;
    let queue = AnnotationQueues::replace_with(&mut tx, tenant.scope(), id, &body)
        .await?
        .ok_or_else(|| ApiError::not_found("annotation queue"))?;
    tx.commit().await.map_err(MetaError::from)?;
    Ok(Json(queue).into_response())
}

/// `DELETE /annotation-queues/{queue_id}`; feedback is retained.
pub async fn delete(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let id = path_id(&id, "annotation queue")?;
    if !state
        .meta()
        .annotation_queues()
        .delete(tenant.scope(), id)
        .await?
    {
        return Err(ApiError::not_found("annotation queue"));
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}
