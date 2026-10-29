//! Queue run membership and SDK run views.

use super::settings::{failed, id, invalid};
use crate::langsmith::{
    request::{LangSmithJson, QueryParams},
    runs::{self, RunSource, Selection},
};
use crate::{
    auth::{LangSmithApi, Tenant},
    error::LangSmithError,
    state::AppState,
    v1::annotations,
};
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse as _, Response},
};
use orrery_core::{
    error::ErrorCode,
    ids::{ProjectId, RunId, WorkspaceScope},
    run::PayloadField,
    time::Timestamp,
};
use orrery_ingest::budget::Reservation;
use orrery_meta::{AnnotationItem, AnnotationQueues, ItemFilter, MetaError};
use serde::Deserialize;
use serde_json::{Value, json};

/// SDK full lookup key. Proposed-example hints are accepted but not stored.
#[derive(Deserialize)]
pub struct RunKey {
    run_id: RunId,
    session_id: ProjectId,
    start_time: Timestamp,
}

async fn add(
    state: &AppState,
    tenant: &Tenant<LangSmithApi>,
    queue: &str,
    targets: Vec<annotations::items::Target>,
) -> Result<Response, LangSmithError> {
    let queue = id(queue)?;
    annotations::settings::live(state, tenant.scope(), queue)
        .await
        .map_err(failed)?;
    let targets = annotations::items::resolve(state, tenant.scope(), targets)
        .await
        .map_err(failed)?;
    annotations::items::add_resolved(state, tenant.scope(), queue, &targets)
        .await
        .map_err(failed)?;
    Ok(Json(json!({})).into_response())
}

/// `POST /annotation-queues/{queue_id}/runs`, a JSON array of ids.
pub async fn add_ids(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    Path(queue): Path<String>,
    LangSmithJson(ids): LangSmithJson<Vec<RunId>>,
) -> Result<Response, LangSmithError> {
    add(
        &state,
        &tenant,
        &queue,
        ids.into_iter()
            .map(annotations::items::Target::run)
            .collect(),
    )
    .await
}

/// `POST /annotation-queues/{queue_id}/runs/by-key`.
pub async fn add_keys(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    Path(queue): Path<String>,
    LangSmithJson(keys): LangSmithJson<Vec<RunKey>>,
) -> Result<Response, LangSmithError> {
    let targets = keys
        .into_iter()
        .map(|key| annotations::items::Target::Run {
            run_id: key.run_id,
            trace_id: None,
            project_id: Some(key.session_id),
            run_start_time: Some(key.start_time),
        })
        .collect();
    add(&state, &tenant, &queue, targets).await
}

async fn render(
    state: &AppState,
    scope: &WorkspaceScope,
    item: &AnnotationItem,
    base: Option<&url::Url>,
    reservation: &mut Reservation,
) -> Result<Value, LangSmithError> {
    let run = item
        .target
        .run_id
        .ok_or_else(|| LangSmithError::new(ErrorCode::NotFound, "queue run not found"))?;
    let detail = state
        .storage()
        .get_run(scope, run, item.target.trace_id)
        .await
        .map_err(|e| failed(crate::error::ApiError::from(e)))?
        .ok_or_else(|| LangSmithError::new(ErrorCode::NotFound, "run not found"))?;
    let bytes: u64 = PayloadField::ALL
        .into_iter()
        .filter_map(|field| runs::payload_of(&detail, field))
        .map(|payload| {
            payload.pointer.as_ref().map_or_else(
                || u64::try_from(payload.text.len()).unwrap_or(u64::MAX),
                orrery_core::run::BlobPointer::size_bytes,
            )
        })
        .fold(0_u64, u64::saturating_add);
    annotations::reserve(
        state,
        reservation,
        bytes.saturating_mul(crate::langsmith::query::PAYLOAD_EXPANSION),
    )
    .await
    .map_err(failed)?;
    let dotted_order = runs::dotted_order(state, scope, &detail.summary).await?;
    let source = RunSource {
        summary: &detail.summary,
        detail: Some(&detail),
        dotted_order,
    };
    let mut result = runs::run_json(state, scope, source, base, &Selection::all()).await?;
    if let Some(object) = result.as_object_mut() {
        object.insert("queue_run_id".to_owned(), json!(item.id));
        object.insert("added_at".to_owned(), json!(item.added_at));
        object.insert("last_reviewed_time".to_owned(), json!(item.reviewed_at));
    }
    Ok(result)
}

/// `GET /annotation-queues/{queue_id}/runs`.
pub async fn list(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    Path(queue): Path<String>,
    params: QueryParams,
    uri: Uri,
    headers: HeaderMap,
) -> Result<Response, LangSmithError> {
    let queue = id(&queue)?;
    annotations::settings::live(&state, tenant.scope(), queue)
        .await
        .map_err(failed)?;
    let limit = annotations::number(&params, "limit", 100).map_err(failed)?;
    if !(1..=100).contains(&limit) {
        return Err(invalid("limit must be 1 to 100"));
    }
    let status = params.get("status");
    if status.is_some_and(|s| !matches!(s, "needs_my_review" | "needs_others_review" | "completed"))
    {
        return Err(invalid("unknown queue run status"));
    }
    let filter = ItemFilter {
        runs_only: true,
        sdk_status: status.map(str::to_owned),
        reviewer: Some(annotations::caller(tenant.principal())),
        offset: annotations::number(&params, "offset", 0).map_err(failed)?,
        limit,
        ..ItemFilter::default()
    };
    let page = state
        .meta()
        .annotation_queues()
        .items(tenant.scope(), queue, &filter)
        .await
        .map_err(failed)?;
    let base = runs::request_base(&headers, &uri);
    let mut reservation = state.read_budget().reservation();
    let mut result = Vec::with_capacity(page.items.len());
    for item in page.items {
        result.push(
            render(
                &state,
                tenant.scope(),
                &item,
                base.as_ref(),
                &mut reservation,
            )
            .await?,
        );
    }
    Ok(Json(result).into_response())
}

/// `GET /annotation-queues/{queue_id}/run/{index}`, zero-based queue order.
pub async fn get(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    Path((queue, index)): Path<(String, String)>,
    uri: Uri,
    headers: HeaderMap,
) -> Result<Response, LangSmithError> {
    let queue = id(&queue)?;
    annotations::settings::live(&state, tenant.scope(), queue)
        .await
        .map_err(failed)?;
    let offset = index
        .parse::<u32>()
        .map_err(|_| invalid("index must be an unsigned integer"))?;
    let filter = ItemFilter {
        runs_only: true,
        offset,
        limit: 1,
        ..ItemFilter::default()
    };
    let item = state
        .meta()
        .annotation_queues()
        .items(tenant.scope(), queue, &filter)
        .await
        .map_err(failed)?
        .items
        .into_iter()
        .next()
        .ok_or_else(|| LangSmithError::new(ErrorCode::NotFound, "queue run not found"))?;
    let base = runs::request_base(&headers, &uri);
    let mut reservation = state.read_budget().reservation();
    Ok(Json(
        render(
            &state,
            tenant.scope(),
            &item,
            base.as_ref(),
            &mut reservation,
        )
        .await?,
    )
    .into_response())
}

/// `DELETE /annotation-queues/{queue_id}/runs/{id}`. Item ids take priority
/// over run ids when a caller deliberately makes those identities collide.
pub async fn delete(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    Path((queue, item)): Path<(String, String)>,
) -> Result<Response, LangSmithError> {
    let queue = id(&queue)?;
    let item = item
        .parse::<uuid::Uuid>()
        .map_err(|_| invalid("run id must be a UUID"))?;
    let (mut tx, _) = annotations::settings::locked(&state, tenant.scope(), queue)
        .await
        .map_err(failed)?;
    if !AnnotationQueues::remove_with(&mut tx, tenant.scope(), queue, item, true)
        .await
        .map_err(failed)?
    {
        return Err(LangSmithError::new(
            ErrorCode::NotFound,
            "queue run not found",
        ));
    }
    tx.commit().await.map_err(MetaError::from).map_err(failed)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}
