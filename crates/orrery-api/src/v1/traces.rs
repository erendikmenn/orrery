//! Trace trees and summaries (`api/openapi.yaml`, tag Traces).

use axum::Json;
use axum::extract::{Path, State};
use axum::response::{IntoResponse as _, Response};
use orrery_core::ids::{RunId, TraceId};
use orrery_core::time::Timestamp;
use orrery_core::trace::{RootState, TraceQuery, TraceTree};
use serde::Serialize;

use crate::auth::{Actor, Tenant};
use crate::error::ApiError;
use crate::state::AppState;
use crate::v1::extract::{ApiJson, path_id};

/// `POST /traces/query`: one summary per trace whose head lies in up to 50
/// projects and a start-time range (`docs/contracts/data-model.md` section
/// 5.7). A rootless trace's outcome fields are null, and run reads do not
/// change.
pub async fn query(
    State(state): State<AppState>,
    tenant: Tenant,
    ApiJson(query): ApiJson<TraceQuery>,
) -> Result<Response, ApiError> {
    query.validate()?;
    let page = state
        .storage()
        .query_traces(tenant.scope(), &query, Timestamp::now())
        .await?;
    Ok(Json(page).into_response())
}

/// The `TraceTree` schema: a tree and what the whole trace says of it,
/// which a tree's cap never decides.
#[derive(Serialize)]
struct TraceBody {
    #[serde(flatten)]
    tree: TraceTree,
    head_run_id: RunId,
    root_state: RootState,
    remote_parent: bool,
}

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
    crate::v1::runs::refuse_fenced_job(&state, &actor, id).await?;
    let storage = state.storage();
    let tree = storage
        .get_trace(actor.scope(), id)
        .await?
        .ok_or_else(|| ApiError::not_found("trace"))?;
    let facts = storage
        .trace_facts(actor.scope(), &[id], Timestamp::now())
        .await?
        .remove(&id)
        .ok_or_else(|| ApiError::not_found("trace"))?;
    Ok(Json(TraceBody {
        tree,
        head_run_id: facts.head.run_id,
        root_state: facts.root_state,
        remote_parent: facts.remote_parent,
    })
    .into_response())
}

/// `TraceDeleteRequest`: traces of one project.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TraceDeleteRequest {
    project_id: String,
    trace_ids: Vec<String>,
}

/// The `TraceDeletion` schema.
fn deletion_json(deletion: &orrery_meta::TraceDeletion) -> serde_json::Value {
    serde_json::json!({
        "id": deletion.id,
        "status": deletion.status,
        "project_id": deletion.project_id,
        "trace_count": deletion.trace_ids.len(),
        "passes": deletion.passes,
        "created_at": deletion.created_at,
        "finished_at": deletion.finished_at,
    })
}

/// `POST /traces/delete`: an admin principal fences traces of a project;
/// the rows go in the background (202).
pub async fn delete(
    State(state): State<AppState>,
    tenant: crate::auth::Tenant,
    ApiJson(body): ApiJson<TraceDeleteRequest>,
) -> Result<axum::response::Response, ApiError> {
    tenant.require_admin()?;
    let project: orrery_core::ids::ProjectId = body.project_id.parse().map_err(|_| {
        ApiError::invalid(&orrery_core::error::ValidationError::new(
            "project_id",
            "must be a UUID",
        ))
    })?;
    let traces = body
        .trace_ids
        .iter()
        .map(|id| {
            id.parse().map_err(|_| {
                ApiError::invalid(&orrery_core::error::ValidationError::new(
                    "trace_ids",
                    "must hold UUIDs",
                ))
            })
        })
        .collect::<Result<Vec<TraceId>, ApiError>>()?;
    let deleted = crate::deletion::delete_traces(
        &state,
        tenant.scope(),
        project,
        traces,
        &crate::v1::annotations::caller(tenant.principal()),
    )
    .await?;
    Ok((
        axum::http::StatusCode::ACCEPTED,
        Json(deletion_json(&deleted.deletion)),
    )
        .into_response())
}

/// `GET /trace-deletions/{deletion_id}`: how a deletion is going.
pub async fn deletion(
    State(state): State<AppState>,
    tenant: crate::auth::Tenant,
    axum::extract::Path(deletion_id): axum::extract::Path<String>,
) -> Result<axum::response::Response, ApiError> {
    let id: uuid::Uuid = path_id(&deletion_id, "trace deletion")?;
    let deletion = state
        .meta()
        .trace_deletions()
        .get(tenant.scope(), id)
        .await?
        .ok_or_else(|| ApiError::not_found("trace deletion"))?;
    Ok(Json(deletion_json(&deletion)).into_response())
}
