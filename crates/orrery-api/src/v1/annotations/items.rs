//! Adding canonical run/thread identities and reserving review items.

use super::settings;
use crate::v1::extract::{ApiJson, OptionalJson, path_id};
use crate::{auth::Tenant, error::ApiError, langsmith::request::QueryParams, state::AppState};
use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse as _, Response},
};
use orrery_core::{
    error::ValidationError,
    ids::{AnnotationQueueId, ProjectId, RunId, TraceId, WorkspaceScope},
    page::{default_page_size, validate_limit},
    query::RunQuery,
    time::Timestamp,
};
use orrery_meta::{AnnotationItem, AnnotationQueues, ItemFilter, ItemTarget, MetaError};
use serde::Deserialize;
use serde_json::json;

/// Client-supplied targets. Run hints never replace the stored identity.
#[derive(Clone, Deserialize)]
#[serde(tag = "target_kind", rename_all = "snake_case")]
pub enum Target {
    /// Run to look up in this workspace.
    Run {
        run_id: RunId,
        #[serde(default)]
        trace_id: Option<TraceId>,
        #[serde(default)]
        project_id: Option<ProjectId>,
        #[serde(default)]
        run_start_time: Option<Timestamp>,
    },
    /// Thread, identified within a live project.
    Thread {
        project_id: ProjectId,
        thread_id: String,
    },
}

impl Target {
    /// A bare run id, as both SDKs send it.
    pub(crate) const fn run(run_id: RunId) -> Self {
        Self::Run {
            run_id,
            trace_id: None,
            project_id: None,
            run_start_time: None,
        }
    }
}

/// Exactly one source: explicit targets, bare run ids, or a bounded run query.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Add {
    #[serde(default)]
    items: Option<Vec<Target>>,
    #[serde(default)]
    run_ids: Option<Vec<RunId>>,
    #[serde(default)]
    run_filter: Option<RunQuery>,
    #[serde(default = "max_items")]
    max_items: u32,
}
const fn max_items() -> u32 {
    1000
}

/// Resolves all references before adding any item.
pub(crate) async fn resolve(
    state: &AppState,
    scope: &WorkspaceScope,
    targets: Vec<Target>,
) -> Result<Vec<ItemTarget>, ApiError> {
    if targets.is_empty() || targets.len() > 1000 {
        return Err(ValidationError::new("items", "must contain 1 to 1000 targets").into());
    }
    let mut result = Vec::with_capacity(targets.len());
    for target in targets {
        let target = match target {
            Target::Run {
                run_id,
                trace_id,
                project_id,
                run_start_time,
            } => {
                let run = state
                    .storage()
                    .get_run(scope, run_id, trace_id)
                    .await?
                    .ok_or_else(|| ApiError::not_found("run"))?;
                let stored = run.summary;
                if project_id.is_some_and(|id| id != stored.project_id)
                    || run_start_time.is_some_and(|time| time != stored.start_time)
                {
                    return Err(ApiError::not_found("run"));
                }
                if state
                    .meta()
                    .projects()
                    .get(scope, stored.project_id)
                    .await?
                    .is_none()
                {
                    return Err(ApiError::not_found("project"));
                }
                ItemTarget {
                    target_kind: "run".to_owned(),
                    project_id: stored.project_id,
                    run_id: Some(stored.id),
                    trace_id: Some(stored.trace_id),
                    run_start_time: Some(stored.start_time),
                    thread_id: None,
                }
            }
            Target::Thread {
                project_id,
                thread_id,
            } => {
                orrery_meta::annotations::check_text("thread_id", &thread_id, 1024, false)?;
                if state
                    .meta()
                    .projects()
                    .get(scope, project_id)
                    .await?
                    .is_none()
                {
                    return Err(ApiError::not_found("project"));
                }
                ItemTarget {
                    target_kind: "thread".to_owned(),
                    project_id,
                    run_id: None,
                    trace_id: None,
                    run_start_time: None,
                    thread_id: Some(thread_id),
                }
            }
        };
        result.push(target);
    }
    Ok(result)
}

async fn filtered(
    state: &AppState,
    scope: &WorkspaceScope,
    mut query: RunQuery,
    max: u32,
) -> Result<Vec<ItemTarget>, ApiError> {
    query.validate()?;
    // A cross-workspace project is 404, even if the filter would match no runs.
    for id in &query.project_ids {
        if state.meta().projects().get(scope, *id).await?.is_none() {
            return Err(ApiError::not_found("project"));
        }
    }
    let mut result = Vec::new();
    loop {
        let remaining = max.saturating_sub(u32::try_from(result.len()).unwrap_or(max));
        if remaining == 0 {
            break;
        }
        query.limit = remaining.min(200);
        query.include_feedback_stats = false;
        let page = state.storage().query_runs(scope, &query).await?;
        for run in page.items {
            result.push(ItemTarget {
                target_kind: "run".to_owned(),
                project_id: run.project_id,
                run_id: Some(run.id),
                trace_id: Some(run.trace_id),
                run_start_time: Some(run.start_time),
                thread_id: None,
            });
        }
        query.cursor = page.next_cursor;
        if query.cursor.is_none() {
            break;
        }
    }
    Ok(result)
}

/// Adds canonical identities under the queue lock, also used by SDK routes.
pub(crate) async fn add_resolved(
    state: &AppState,
    scope: &WorkspaceScope,
    id: AnnotationQueueId,
    targets: &[ItemTarget],
) -> Result<Vec<AnnotationItem>, ApiError> {
    let (mut tx, _) = settings::locked(state, scope, id).await?;
    let items = AnnotationQueues::add_with(&mut tx, scope, id, targets).await?;
    tx.commit().await.map_err(MetaError::from)?;
    Ok(items)
}

/// `POST /annotation-queues/{queue_id}/items`.
pub async fn add(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<Add>,
) -> Result<Response, ApiError> {
    let id = path_id(&id, "annotation queue")?;
    settings::live(&state, tenant.scope(), id).await?;
    if u8::from(body.items.is_some())
        + u8::from(body.run_ids.is_some())
        + u8::from(body.run_filter.is_some())
        != 1
        || !(1..=1000).contains(&body.max_items)
    {
        return Err(ValidationError::new(
            "body",
            "provide exactly one of items, run_ids or run_filter; max_items must be 1 to 1000",
        )
        .into());
    }
    let targets = if let Some(query) = body.run_filter {
        filtered(&state, tenant.scope(), query, body.max_items).await?
    } else {
        let targets = body.items.unwrap_or_else(|| {
            body.run_ids
                .unwrap_or_default()
                .into_iter()
                .map(Target::run)
                .collect()
        });
        resolve(&state, tenant.scope(), targets).await?
    };
    let items = add_resolved(&state, tenant.scope(), id, &targets).await?;
    Ok((StatusCode::CREATED, Json(json!({"items":items}))).into_response())
}

/// `GET /annotation-queues/{queue_id}/items`.
pub async fn list(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(id): Path<String>,
    params: QueryParams,
) -> Result<Response, ApiError> {
    let id = path_id(&id, "annotation queue")?;
    settings::live(&state, tenant.scope(), id).await?;
    let status = params.get("status");
    if status.is_some_and(|s| !matches!(s, "pending" | "completed" | "skipped")) {
        return Err(ValidationError::new("status", "must be pending, completed or skipped").into());
    }
    let limit = validate_limit(super::number(&params, "limit", default_page_size())?)?;
    let filter = ItemFilter {
        status: status.map(str::to_owned),
        cursor: params.get("cursor").map(str::to_owned),
        limit,
        ..ItemFilter::default()
    };
    Ok(Json(
        state
            .meta()
            .annotation_queues()
            .items(tenant.scope(), id, &filter)
            .await?,
    )
    .into_response())
}

/// Optional reviewer on a reservation request.
#[derive(Default, Deserialize)]
pub struct Reviewer {
    #[serde(default)]
    reviewer: Option<String>,
}

pub(crate) fn reviewer(tenant: &Tenant, name: Option<String>) -> Result<String, ApiError> {
    let name = name.unwrap_or_else(|| super::caller(tenant.principal()));
    orrery_meta::annotations::check_text("reviewer", &name, 256, false)?;
    Ok(name)
}

/// `POST /annotation-queues/{queue_id}/items/next`.
pub async fn next(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(id): Path<String>,
    OptionalJson(body): OptionalJson<Reviewer>,
) -> Result<Response, ApiError> {
    let id = path_id(&id, "annotation queue")?;
    let reviewer = reviewer(&tenant, body.unwrap_or_default().reviewer)?;
    let (mut tx, queue) = settings::locked(&state, tenant.scope(), id).await?;
    let item = AnnotationQueues::next_with(
        &mut tx,
        tenant.scope(),
        id,
        &reviewer,
        queue.settings.reservation_seconds,
    )
    .await?;
    tx.commit().await.map_err(MetaError::from)?;
    Ok(item.map_or_else(
        || StatusCode::NO_CONTENT.into_response(),
        |item| Json(item).into_response(),
    ))
}

/// `DELETE /annotation-queues/{queue_id}/items/{item_id}`.
pub async fn remove(
    State(state): State<AppState>,
    tenant: Tenant,
    Path((queue, item)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let queue = path_id(&queue, "annotation queue")?;
    let item: orrery_core::ids::AnnotationItemId = path_id(&item, "annotation item")?;
    let (mut tx, _) = settings::locked(&state, tenant.scope(), queue).await?;
    if !AnnotationQueues::remove_with(&mut tx, tenant.scope(), queue, item.as_uuid(), false).await?
    {
        return Err(ApiError::not_found("annotation item"));
    }
    tx.commit().await.map_err(MetaError::from)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}
