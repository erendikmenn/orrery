//! The SDK annotation queue management endpoints.

use crate::langsmith::request::{LangSmithJson, QueryParams};
use crate::{
    auth::{LangSmithApi, Tenant},
    error::{ApiError, LangSmithError},
    state::AppState,
    v1::annotations,
};
use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse as _, Response},
};
use orrery_core::{
    error::ErrorCode,
    ids::AnnotationQueueId,
    patch::{self, Patch},
};
use orrery_meta::{
    AnnotationQueue, AnnotationQueues, MetaError, QueueFilter, QueueSettings, RubricItem,
};
use serde::Deserialize;
use serde_json::{Value, json};

pub(super) fn failed(error: impl Into<ApiError>) -> LangSmithError {
    let error = error.into();
    let code = if error.code == ErrorCode::InvalidRequest {
        ErrorCode::Unprocessable
    } else {
        error.code
    };
    LangSmithError::new(code, error.message)
}
pub(super) fn invalid(message: impl Into<String>) -> LangSmithError {
    LangSmithError::new(ErrorCode::Unprocessable, message)
}
pub(super) fn id(text: &str) -> Result<AnnotationQueueId, LangSmithError> {
    text.parse().map_err(|_| invalid("queue_id must be a UUID"))
}

fn render(tenant: &Tenant<LangSmithApi>, queue: &AnnotationQueue) -> Value {
    json!({
        "id": queue.id,
        "tenant_id": tenant.workspace_id(),
        "name": queue.settings.name,
        "description": queue.settings.description,
        "rubric_instructions": queue.settings.rubric_instructions,
        "rubric_items": queue.settings.rubric_items,
        "created_at": queue.created_at,
        "updated_at": queue.updated_at,
        "queue_type": "single",
        "reservation_minutes": f64::from(queue.settings.reservation_seconds) / 60.0,
    })
}

// SDK schemas make is_required nullable; the stored/native model is boolean.
fn normalize_required_flags(items: &mut Value) {
    if let Some(items) = items.as_array_mut() {
        for item in items {
            if let Some(required) = item.get_mut("is_required")
                && required.is_null()
            {
                *required = Value::Bool(false);
            }
        }
    }
}

fn sdk_settings<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<QueueSettings, D::Error> {
    let mut value = Value::deserialize(deserializer)?;
    if let Some(items) = value.get_mut("rubric_items") {
        normalize_required_flags(items);
    }
    serde_json::from_value(value).map_err(serde::de::Error::custom)
}

fn sdk_rubric_items<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<RubricItem>>, D::Error> {
    let mut value = Value::deserialize(deserializer)?;
    normalize_required_flags(&mut value);
    serde_json::from_value(value).map_err(serde::de::Error::custom)
}

/// SDK create shape (the SDK generates its id).
#[derive(Deserialize)]
pub struct Create {
    #[serde(default)]
    id: Option<AnnotationQueueId>,
    #[serde(flatten, deserialize_with = "sdk_settings")]
    settings: QueueSettings,
}

/// `POST /annotation-queues`.
pub async fn create(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    LangSmithJson(body): LangSmithJson<Create>,
) -> Result<Response, LangSmithError> {
    body.settings
        .validate()
        .map_err(|e| invalid(e.to_string()))?;
    let id = body.id.unwrap_or_else(AnnotationQueueId::new_v7);
    let result = state
        .meta()
        .annotation_queues()
        .create(tenant.scope(), id, &body.settings)
        .await;
    let queue = match result {
        Err(error) if error.violates("annotation_queues_pkey") => {
            if state
                .meta()
                .annotation_queues()
                .get(tenant.scope(), id)
                .await
                .map_err(failed)?
                .is_none()
            {
                return Err(LangSmithError::new(
                    ErrorCode::NotFound,
                    "annotation queue not found",
                ));
            }
            return Err(failed(error));
        }
        result => result.map_err(failed)?,
    };
    Ok(Json(render(&tenant, &queue)).into_response())
}

/// `GET /annotation-queues` with repeated ids, exact/substr names and offsets.
pub async fn list(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    params: QueryParams,
) -> Result<Response, LangSmithError> {
    let limit = annotations::number(&params, "limit", 100).map_err(failed)?;
    if !(1..=100).contains(&limit) || params.all("ids").len() > 100 {
        return Err(invalid("limit and ids must be bounded by 100"));
    }
    let ids = params
        .all("ids")
        .iter()
        .map(|v| id(v))
        .collect::<Result<Vec<_>, _>>()?;
    let filter = QueueFilter {
        ids,
        name: params.get("name").map(str::to_owned),
        name_contains: params.get("name_contains").map(str::to_owned),
        offset: annotations::number(&params, "offset", 0).map_err(failed)?,
        limit,
        ..QueueFilter::default()
    };
    let mut reservation = state.read_budget().reservation();
    annotations::reserve(&state, &mut reservation, u64::from(limit + 1) * 131_072)
        .await
        .map_err(failed)?;
    let page = state
        .meta()
        .annotation_queues()
        .list(tenant.scope(), &filter)
        .await
        .map_err(failed)?;
    Ok(Json(
        page.items
            .iter()
            .map(|q| render(&tenant, q))
            .collect::<Vec<_>>(),
    )
    .into_response())
}

/// `GET /annotation-queues/{queue_id}`.
pub async fn get(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    Path(queue): Path<String>,
) -> Result<Response, LangSmithError> {
    let queue = annotations::settings::live(&state, tenant.scope(), id(&queue)?)
        .await
        .map_err(failed)?;
    Ok(Json(render(&tenant, &queue)).into_response())
}

/// SDK PATCH fields; null clears nullable instructions and description.
#[derive(Deserialize)]
pub struct Update {
    #[serde(default)]
    name: Option<String>,
    #[serde(default, deserialize_with = "patch::deserialize")]
    description: Patch<String>,
    #[serde(default, deserialize_with = "patch::deserialize")]
    rubric_instructions: Patch<String>,
    #[serde(default, deserialize_with = "sdk_rubric_items")]
    rubric_items: Option<Vec<RubricItem>>,
}

/// `PATCH /annotation-queues/{queue_id}`, merged under the queue lock.
pub async fn update(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    Path(queue): Path<String>,
    LangSmithJson(body): LangSmithJson<Update>,
) -> Result<Response, LangSmithError> {
    let id = id(&queue)?;
    let (mut tx, mut queue) = annotations::settings::locked(&state, tenant.scope(), id)
        .await
        .map_err(failed)?;
    if let Some(name) = body.name {
        queue.settings.name = name;
    }
    body.description.apply_to(&mut queue.settings.description);
    body.rubric_instructions
        .apply_to(&mut queue.settings.rubric_instructions);
    if let Some(items) = body.rubric_items {
        queue.settings.rubric_items = items;
    }
    queue
        .settings
        .validate()
        .map_err(|e| invalid(e.to_string()))?;
    let queue = AnnotationQueues::replace_with(&mut tx, tenant.scope(), id, &queue.settings)
        .await
        .map_err(failed)?
        .ok_or_else(|| LangSmithError::new(ErrorCode::NotFound, "annotation queue not found"))?;
    tx.commit().await.map_err(MetaError::from).map_err(failed)?;
    Ok(Json(render(&tenant, &queue)).into_response())
}

/// `DELETE /annotation-queues/{queue_id}`.
pub async fn delete(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    Path(queue): Path<String>,
) -> Result<Response, LangSmithError> {
    if !state
        .meta()
        .annotation_queues()
        .delete(tenant.scope(), id(&queue)?)
        .await
        .map_err(failed)?
    {
        return Err(LangSmithError::new(
            ErrorCode::NotFound,
            "annotation queue not found",
        ));
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `GET /annotation-queues/{queue_id}/size`: pending items, as the JS SDK reads it.
pub async fn size(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    Path(queue): Path<String>,
) -> Result<Response, LangSmithError> {
    let queue = annotations::settings::live(&state, tenant.scope(), id(&queue)?)
        .await
        .map_err(failed)?;
    Ok(Json(json!({"size":queue.item_counts.pending})).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sdk_null_required_flags_default_to_false_on_create_and_update() {
        let rubric = json!([
            {"feedback_key":"nullable","is_required":null},
            {"feedback_key":"omitted"},
            {"feedback_key":"required","is_required":true}
        ]);
        let create: Create = serde_json::from_value(json!({
            "name":"sdk", "rubric_items":rubric
        }))
        .expect("SDK create");
        let update: Update =
            serde_json::from_value(json!({"rubric_items":rubric})).expect("SDK update");
        let items = update.rubric_items.expect("rubric");
        assert_eq!(create.settings.rubric_items, items);
        assert_eq!(
            items
                .iter()
                .map(|item| item.is_required)
                .collect::<Vec<_>>(),
            [false, false, true]
        );
        assert!(
            serde_json::from_value::<QueueSettings>(json!({
                "name":"native", "rubric_items":rubric
            }))
            .is_err(),
            "native boolean contract remains strict"
        );
    }
}
