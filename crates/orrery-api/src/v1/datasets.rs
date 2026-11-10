//! Datasets, versions and tags (`api/openapi.yaml`, tag Datasets;
//! `docs/contracts/data-model.md` section 11).
//!
//! A dataset's `latest_version` is 0 until its first example write; its
//! `example_count` and `splits` describe the latest version and are kept
//! by every write, so reading them scans nothing. A delete is soft: the
//! name is free again and experiments keep their link.

use std::collections::HashMap;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse as _, Response};
use orrery_core::dataset::{DataType, check_tag};
use orrery_core::error::{ErrorCode, ValidationError};
use orrery_core::ids::{DatasetId, WorkspaceScope};
use orrery_core::page::{default_page_size, validate_limit};
use orrery_core::patch::{self, Patch};
use orrery_meta::{
    DATASET_NAME_CONSTRAINT, Dataset, DatasetFilter, DatasetSummary, DatasetUpdate, DatasetVersion,
    MetaError, NewDataset,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::auth::Tenant;
use crate::error::ApiError;
use crate::state::AppState;
use crate::v1::extract::{ApiJson, ApiQuery, check_name, path_id};

/// The `Dataset` schema.
pub fn dataset_json(dataset: &Dataset, summary: Option<&DatasetSummary>) -> Value {
    json!({
        "id": dataset.id,
        "name": dataset.name,
        "description": dataset.description,
        "data_type": dataset.data_type.as_str(),
        "inputs_schema": dataset.inputs_schema,
        "outputs_schema": dataset.outputs_schema,
        "metadata": Value::Object(dataset.metadata.clone()),
        "latest_version": dataset.latest_version,
        "example_count": dataset.example_count,
        "splits": summary.map_or_else(Vec::new, |s| s.splits.clone()),
        "experiment_count": summary.map_or(0, |s| s.experiment_count),
        "created_at": dataset.created_at,
        "modified_at": dataset.modified_at,
    })
}

/// The `DatasetVersion` schema.
pub fn version_json(version: &DatasetVersion) -> Value {
    json!({"version": version.version, "as_of": version.created_at, "tags": version.tags})
}

/// A live dataset of the workspace, or 404.
pub async fn live_dataset(
    state: &AppState,
    scope: &WorkspaceScope,
    dataset_id: &str,
) -> Result<Dataset, ApiError> {
    let id: DatasetId = path_id(dataset_id, "dataset")?;
    state
        .meta()
        .datasets()
        .get(scope, id)
        .await?
        .ok_or_else(|| ApiError::not_found("dataset"))
}

async fn datasets_json(
    state: &AppState,
    scope: &WorkspaceScope,
    datasets: &[Dataset],
) -> Result<Vec<Value>, ApiError> {
    let ids: Vec<DatasetId> = datasets.iter().map(|d| d.id).collect();
    let summaries: HashMap<DatasetId, DatasetSummary> =
        state.meta().datasets().summaries(scope, &ids).await?;
    Ok(datasets
        .iter()
        .map(|dataset| dataset_json(dataset, summaries.get(&dataset.id)))
        .collect())
}

async fn one_json(
    state: &AppState,
    scope: &WorkspaceScope,
    dataset: &Dataset,
) -> Result<Value, ApiError> {
    let json = datasets_json(state, scope, std::slice::from_ref(dataset)).await?;
    json.into_iter()
        .next()
        .ok_or_else(|| ApiError::new(ErrorCode::Internal, "internal error"))
}

fn name_taken(error: MetaError) -> ApiError {
    if error.violates(DATASET_NAME_CONSTRAINT) {
        ApiError::new(
            ErrorCode::Conflict,
            "a dataset of the workspace has this name",
        )
    } else {
        error.into()
    }
}

/// The query of `GET /datasets`.
#[derive(Deserialize)]
pub struct ListQuery {
    #[serde(default)]
    name_contains: Option<String>,
    #[serde(default)]
    cursor: Option<String>,
    #[serde(default = "default_page_size")]
    limit: u32,
}

/// `GET /datasets`.
pub async fn list(
    State(state): State<AppState>,
    tenant: Tenant,
    ApiQuery(query): ApiQuery<ListQuery>,
) -> Result<Response, ApiError> {
    let limit = validate_limit(query.limit)?;
    let filter = DatasetFilter {
        name_contains: query.name_contains,
        ..DatasetFilter::default()
    };
    let page = state
        .meta()
        .datasets()
        .list(tenant.scope(), &filter, limit, query.cursor.as_deref())
        .await?;
    let items = datasets_json(&state, tenant.scope(), &page.items).await?;
    Ok(Json(json!({"items": items, "next_cursor": page.next_cursor})).into_response())
}

/// `DatasetCreate`.
#[derive(Deserialize)]
pub struct DatasetCreate {
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    data_type: Option<DataType>,
    #[serde(default)]
    inputs_schema: Option<Map<String, Value>>,
    #[serde(default)]
    outputs_schema: Option<Map<String, Value>>,
    #[serde(default)]
    metadata: Option<Map<String, Value>>,
}

/// `POST /datasets`.
pub async fn create(
    State(state): State<AppState>,
    tenant: Tenant,
    ApiJson(body): ApiJson<DatasetCreate>,
) -> Result<Response, ApiError> {
    check_name("name", &body.name)?;
    let dataset = state
        .meta()
        .datasets()
        .create(
            tenant.scope(),
            NewDataset {
                name: body.name,
                description: body.description,
                data_type: body.data_type.unwrap_or_default(),
                inputs_schema: body.inputs_schema.map(Value::Object),
                outputs_schema: body.outputs_schema.map(Value::Object),
                transformations: None,
                metadata: body.metadata.unwrap_or_default(),
            },
        )
        .await
        .map_err(name_taken)?;
    let json = one_json(&state, tenant.scope(), &dataset).await?;
    Ok((StatusCode::CREATED, Json(json)).into_response())
}

/// `GET /datasets/{dataset_id}`.
pub async fn get(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(dataset_id): Path<String>,
) -> Result<Response, ApiError> {
    let dataset = live_dataset(&state, tenant.scope(), &dataset_id).await?;
    Ok(Json(one_json(&state, tenant.scope(), &dataset).await?).into_response())
}

/// `DatasetUpdate` (JSON Merge Patch).
#[derive(Deserialize)]
pub struct DatasetPatch {
    #[serde(default, deserialize_with = "patch::present")]
    name: Option<String>,
    #[serde(default, deserialize_with = "patch::deserialize")]
    description: Patch<String>,
    #[serde(default, deserialize_with = "patch::deserialize")]
    inputs_schema: Patch<Map<String, Value>>,
    #[serde(default, deserialize_with = "patch::deserialize")]
    outputs_schema: Patch<Map<String, Value>>,
    #[serde(default, deserialize_with = "patch::present")]
    metadata: Option<Map<String, Value>>,
}

fn schema_patch(patch: Patch<Map<String, Value>>) -> Patch<Value> {
    match patch {
        Patch::Unchanged => Patch::Unchanged,
        Patch::Clear => Patch::Clear,
        Patch::Set(map) => Patch::Set(Value::Object(map)),
    }
}

/// `PATCH /datasets/{dataset_id}`.
pub async fn update(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(dataset_id): Path<String>,
    ApiJson(body): ApiJson<DatasetPatch>,
) -> Result<Response, ApiError> {
    let id: DatasetId = path_id(&dataset_id, "dataset")?;
    if let Some(name) = &body.name {
        check_name("name", name)?;
    }
    let dataset = state
        .meta()
        .datasets()
        .update(
            tenant.scope(),
            id,
            DatasetUpdate {
                name: body.name,
                description: body.description,
                inputs_schema: schema_patch(body.inputs_schema),
                outputs_schema: schema_patch(body.outputs_schema),
                metadata: body.metadata,
            },
        )
        .await
        .map_err(name_taken)?
        .ok_or_else(|| ApiError::not_found("dataset"))?;
    Ok(Json(one_json(&state, tenant.scope(), &dataset).await?).into_response())
}

/// `DELETE /datasets/{dataset_id}`: a soft delete.
pub async fn delete(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(dataset_id): Path<String>,
) -> Result<Response, ApiError> {
    let id: DatasetId = path_id(&dataset_id, "dataset")?;
    if state.meta().datasets().delete(tenant.scope(), id).await? {
        Ok(StatusCode::NO_CONTENT.into_response())
    } else {
        Err(ApiError::not_found("dataset"))
    }
}

/// The query of `GET /datasets/{dataset_id}/versions`.
#[derive(Deserialize)]
pub struct VersionsQuery {
    #[serde(default)]
    cursor: Option<String>,
    #[serde(default = "default_page_size")]
    limit: u32,
}

/// `GET /datasets/{dataset_id}/versions`: newest first.
pub async fn versions(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(dataset_id): Path<String>,
    ApiQuery(query): ApiQuery<VersionsQuery>,
) -> Result<Response, ApiError> {
    let id: DatasetId = path_id(&dataset_id, "dataset")?;
    let limit = validate_limit(query.limit)?;
    let page = state
        .meta()
        .datasets()
        .versions(tenant.scope(), id, limit, query.cursor.as_deref())
        .await?
        .ok_or_else(|| ApiError::not_found("dataset"))?;
    let items: Vec<Value> = page.items.iter().map(version_json).collect();
    Ok(Json(json!({"items": items, "next_cursor": page.next_cursor})).into_response())
}

/// The body of `PUT /datasets/{dataset_id}/tags/{tag}`.
#[derive(Deserialize)]
pub struct TagPut {
    version: i64,
}

/// `PUT /datasets/{dataset_id}/tags/{tag}`.
pub async fn put_tag(
    State(state): State<AppState>,
    tenant: Tenant,
    Path((dataset_id, tag)): Path<(String, String)>,
    ApiJson(body): ApiJson<TagPut>,
) -> Result<Response, ApiError> {
    let id: DatasetId = path_id(&dataset_id, "dataset")?;
    check_tag("tag", &tag)?;
    if body.version < 1 {
        return Err(ApiError::invalid(&ValidationError::new(
            "version",
            "must be at least 1",
        )));
    }
    let datasets = state.meta().datasets();
    let version = datasets
        .put_tag(tenant.scope(), id, &tag, body.version)
        .await?;
    if let Some(version) = version {
        return Ok(Json(version_json(&version)).into_response());
    }
    datasets
        .get(tenant.scope(), id)
        .await?
        .ok_or_else(|| ApiError::not_found("dataset"))?;
    Err(ApiError::not_found("dataset version"))
}

/// `DELETE /datasets/{dataset_id}/tags/{tag}`.
pub async fn delete_tag(
    State(state): State<AppState>,
    tenant: Tenant,
    Path((dataset_id, tag)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let id: DatasetId = path_id(&dataset_id, "dataset")?;
    let datasets = state.meta().datasets();
    // A name no tag can have (a control character, NUL among them) names
    // no tag.
    if check_tag("tag", &tag).is_ok() && datasets.delete_tag(tenant.scope(), id, &tag).await? {
        return Ok(StatusCode::NO_CONTENT.into_response());
    }
    // Only on the failure path: name what is missing.
    datasets
        .get(tenant.scope(), id)
        .await?
        .ok_or_else(|| ApiError::not_found("dataset"))?;
    Err(ApiError::not_found("tag"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_schema_patch_keeps_what_it_sets() {
        let mut map = Map::new();
        map.insert("type".to_owned(), Value::String("object".to_owned()));
        assert_eq!(
            schema_patch(Patch::Set(map.clone())),
            Patch::Set(Value::Object(map))
        );
        assert_eq!(
            schema_patch(Patch::<Map<String, Value>>::Clear),
            Patch::<Value>::Clear
        );
    }
}
