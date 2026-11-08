//! Runs (`api/openapi.yaml`, tag Runs): queries over the merged run
//! state, run detail and full payload values.
//!
//! Run detail returns inline payloads (up to 64 KiB each) complete and
//! offloaded ones as previews with their size; `GET
//! /runs/{id}/payloads/{field}` returns any one of them complete, fetching
//! offloaded values from the blob store, and `GET
//! /runs/{id}/attachments/{name}` streams an attachment as a download.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse as _, Response};
use orrery_core::ids::{RunId, TraceId, WorkspaceScope};
use orrery_core::query::RunQuery;
use orrery_core::run::{Payload, PayloadField, RunDetail};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::auth::{Actor, Tenant};
use crate::error::ApiError;
use crate::state::AppState;
use crate::v1::extract::{ApiJson, ApiQuery, path_id};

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

/// The query of the run endpoints: the run's trace, when the caller
/// knows it.
#[derive(Deserialize)]
pub struct TraceHint {
    #[serde(default)]
    trace_id: Option<TraceId>,
}

/// The run of the path, or 404.
pub async fn stored_run(
    state: &AppState,
    scope: &WorkspaceScope,
    run_id: &str,
    hint: Option<TraceId>,
) -> Result<RunDetail, ApiError> {
    let id: RunId = path_id(run_id, "run")?;
    state
        .storage()
        .get_run(scope, id, hint)
        .await?
        .ok_or_else(|| ApiError::not_found("run"))
}

/// The `PayloadValue` schema.
fn payload_json(payload: &Payload) -> Value {
    match &payload.pointer {
        None => {
            let mut value = json!({"offloaded": false});
            if let Some(fields) = value.as_object_mut() {
                fields.insert(
                    "value".into(),
                    orrery_core::json::parse(&payload.text)
                        .unwrap_or_else(|_| Value::String(payload.text.clone())),
                );
            }
            value
        }
        Some(pointer) => json!({
            "preview": payload.text,
            "offloaded": true,
            "size_bytes": pointer.size_bytes(),
        }),
    }
}

/// A stored JSON object (`usage_details`, `attributes`), or `null`.
fn object_or_null(text: Option<&str>) -> Value {
    text.and_then(|text| orrery_core::json::parse(text).ok())
        .filter(Value::is_object)
        .unwrap_or(Value::Null)
}

/// The `RunDetail` schema.
pub fn detail_json(detail: &RunDetail) -> Result<Value, ApiError> {
    let internal = || ApiError::new(orrery_core::error::ErrorCode::Internal, "internal error");
    let Ok(Value::Object(mut run)) = serde_json::to_value(&detail.summary) else {
        tracing::error!("a run summary did not serialize to an object");
        return Err(internal());
    };
    for (field, payload) in [
        (PayloadField::Inputs, &detail.inputs),
        (PayloadField::Outputs, &detail.outputs),
        (PayloadField::Error, &detail.error),
        (PayloadField::Events, &detail.events),
        (PayloadField::Extra, &detail.extra),
        (PayloadField::Serialized, &detail.serialized),
    ] {
        if let Some(payload) = payload {
            run.insert(field.as_str().to_owned(), payload_json(payload));
        }
    }
    run.insert(
        "usage_details".to_owned(),
        object_or_null(detail.usage_details.as_deref()),
    );
    run.insert(
        "attributes".to_owned(),
        object_or_null(detail.attributes.as_deref()),
    );
    let links = detail
        .links
        .as_deref()
        .and_then(|text| orrery_core::json::parse(text).ok())
        .filter(Value::is_array)
        .unwrap_or_else(|| Value::Array(Vec::new()));
    run.insert("links".to_owned(), links);
    let attachments: Vec<Value> = detail
        .attachments
        .iter()
        .map(|a| {
            json!({
                "name": a.name,
                "content_type": a.content_type,
                "size_bytes": a.size_bytes,
                "blake3": a.blake3,
            })
        })
        .collect();
    run.insert("attachments".to_owned(), Value::Array(attachments));
    if let Some(trace) = detail.summary.trace_id.to_otel() {
        run.insert("otel_trace_id".to_owned(), Value::from(trace.to_hex()));
    }
    if let Some(span) = detail.summary.id.otel_span_id() {
        run.insert("otel_span_id".to_owned(), Value::from(span.to_hex()));
    }
    Ok(Value::Object(run))
}

/// A leased job's key reads nothing of a deleted trace (ADR 0034): not
/// found, like a run outside its grants once the rows are gone.
pub(crate) async fn refuse_fenced_job(
    state: &AppState,
    actor: &Actor,
    trace: TraceId,
) -> Result<(), ApiError> {
    if actor.job().is_some()
        && state
            .meta()
            .trace_deletions()
            .is_fenced(actor.scope(), trace)
            .await?
    {
        return Err(ApiError::not_found("run"));
    }
    Ok(())
}

/// A job key may read only the runs its grants name.
fn require_run(actor: &Actor, run_id: &str) -> Result<(), ApiError> {
    actor.require(|job| {
        run_id
            .parse::<RunId>()
            .is_ok_and(|id| job.grants.allows_run(id))
    })
}

/// `GET /runs/{run_id}`.
pub async fn get(
    State(state): State<AppState>,
    actor: Actor,
    Path(run_id): Path<String>,
    ApiQuery(hint): ApiQuery<TraceHint>,
) -> Result<Response, ApiError> {
    require_run(&actor, &run_id)?;
    let detail = stored_run(&state, actor.scope(), &run_id, hint.trace_id).await?;
    refuse_fenced_job(&state, &actor, detail.summary.trace_id).await?;
    Ok(Json(detail_json(&detail)?).into_response())
}

/// `GET /runs/{run_id}/payloads/{field}`: the complete JSON value.
pub async fn payload(
    State(state): State<AppState>,
    actor: Actor,
    Path((run_id, field)): Path<(String, String)>,
    ApiQuery(hint): ApiQuery<TraceHint>,
) -> Result<Response, ApiError> {
    require_run(&actor, &run_id)?;
    let tenant = actor.tenant();
    let field = PayloadField::ALL
        .into_iter()
        .find(|f| f.as_str() == field)
        .ok_or_else(|| ApiError::not_found("payload field"))?;
    let detail = stored_run(&state, tenant.scope(), &run_id, hint.trace_id).await?;
    refuse_fenced_job(&state, &actor, detail.summary.trace_id).await?;
    let payload = match field {
        PayloadField::Inputs => detail.inputs,
        PayloadField::Outputs => detail.outputs,
        PayloadField::Error => detail.error,
        PayloadField::Events => detail.events,
        PayloadField::Extra => detail.extra,
        PayloadField::Serialized => detail.serialized,
    }
    .ok_or_else(|| ApiError::not_found(&format!("{field} of the run")))?;
    // An offloaded payload is held while it is sent: reserved first.
    let mut reservation = state.read_budget().reservation();
    let text = match &payload.pointer {
        None => payload.text,
        Some(pointer) => {
            state
                .reserve_read(&mut reservation, pointer.size_bytes())
                .await
                .ok_or_else(|| {
                    ApiError::new(
                        orrery_core::error::ErrorCode::Overloaded,
                        "orrery is busy reading other runs' payloads; retry later",
                    )
                })?;
            state
                .blob()
                .fetch_payload(tenant.scope(), pointer)
                .await
                .map_err(|err| {
                    tracing::warn!(error = %err, "reading an offloaded payload failed");
                    ApiError::new(
                        orrery_core::error::HasErrorCode::error_code(&err),
                        "reading the offloaded payload failed",
                    )
                })?
        }
    };
    let mut response = text.into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    Ok(response)
}

/// `GET /runs/{run_id}/attachments/{name}`: the bytes, streamed from the
/// blob store as a download that browsers do not render.
pub async fn attachment(
    State(state): State<AppState>,
    tenant: Tenant,
    Path((run_id, name)): Path<(String, String)>,
    ApiQuery(hint): ApiQuery<TraceHint>,
) -> Result<Response, ApiError> {
    let detail = stored_run(&state, tenant.scope(), &run_id, hint.trace_id).await?;
    let attachment = detail
        .attachments
        .iter()
        .find(|a| a.name == name)
        .ok_or_else(|| ApiError::not_found("attachment"))?;
    let blob = state
        .blob()
        .open_attachment(tenant.scope(), &attachment.blob_key)
        .await
        .map_err(|err| match err {
            orrery_blob::BlobError::NotFound => ApiError::not_found("attachment"),
            err => {
                tracing::warn!(error = %err, "reading an attachment failed");
                ApiError::new(
                    orrery_core::error::HasErrorCode::error_code(&err),
                    "reading the attachment failed",
                )
            }
        })?;
    Ok(crate::attachments::download_response(
        blob,
        &attachment.content_type,
        "private, no-store",
    ))
}
