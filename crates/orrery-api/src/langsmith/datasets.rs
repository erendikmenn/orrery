//! Datasets (`docs/contracts/langsmith-compat.md` section 7.1):
//! `POST /datasets`, `GET /datasets`, `GET`, `PATCH` and `DELETE
//! /datasets/{id}`, `PUT /datasets/{id}/tags`, `GET /datasets/{id}/versions`
//! and `GET /datasets/{id}/version`, in the processes that serve the API.
//!
//! A dataset's `metadata` is the create's `extra.metadata`; `tenant_id` is
//! its workspace. Lists use LangSmith's offset pages (at most 100) and
//! answer an empty array, never 404. A deleted dataset's name is free
//! again and nothing reads it.

use std::collections::HashMap;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse as _, Response};
use orrery_core::dataset::{DataType, VersionRef, check_tag, parse_time};
use orrery_core::error::ErrorCode;
use orrery_core::ids::{DatasetId, WorkspaceScope};
use orrery_core::patch::Patch;
use orrery_meta::{
    DATASET_NAME_CONSTRAINT, Dataset, DatasetFilter, DatasetSummary, DatasetUpdate, DatasetVersion,
    MetaError, NewDataset,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::auth::{LangSmithApi, Tenant};
use crate::datasets::Failure;
use crate::error::LangSmithError;
use crate::langsmith::request::{LangSmithJson, QueryParams, invalid};
use crate::state::AppState;

/// The largest page of `GET /datasets` and `GET /datasets/{id}/versions`.
pub const MAX_PAGE: u32 = 100;
/// The largest `offset` of a list.
pub const MAX_OFFSET: u64 = 1_000_000;
/// The longest dataset name.
const MAX_NAME_BYTES: usize = 1_024;

/// The LangSmith `Dataset` of a stored dataset.
pub fn dataset_json(dataset: &Dataset, summary: Option<&DatasetSummary>) -> Value {
    json!({
        "id": dataset.id,
        "name": dataset.name,
        "description": dataset.description,
        "data_type": dataset.data_type.as_str(),
        "created_at": dataset.created_at,
        "modified_at": dataset.modified_at,
        "example_count": dataset.example_count,
        "session_count": summary.map_or(0, |s| s.experiment_count),
        "last_session_start_time": summary.and_then(|s| s.last_experiment_start),
        "inputs_schema_definition": dataset.inputs_schema,
        "outputs_schema_definition": dataset.outputs_schema,
        "transformations": dataset.transformations,
        "metadata": Value::Object(dataset.metadata.clone()),
        "tenant_id": dataset.workspace_id,
    })
}

/// The LangSmith `DatasetVersion` of a version.
pub fn version_json(version: &DatasetVersion) -> Value {
    json!({"tags": version.tags, "as_of": version.created_at})
}

fn name_taken(error: MetaError) -> LangSmithError {
    if error.violates(DATASET_NAME_CONSTRAINT) {
        LangSmithError::new(ErrorCode::Conflict, "Dataset already exists")
    } else {
        Failure::from(error).langsmith()
    }
}

fn not_found() -> LangSmithError {
    LangSmithError::new(ErrorCode::NotFound, "Dataset not found")
}

/// A dataset id from the path or query: 422 when it is not a UUID.
pub fn dataset_id(text: &str) -> Result<DatasetId, LangSmithError> {
    text.parse()
        .map_err(|_| invalid("dataset_id", "must be a UUID"))
}

fn check_name(name: &str) -> Result<(), LangSmithError> {
    if name.is_empty() || name.len() > MAX_NAME_BYTES || name.contains('\0') {
        return Err(invalid(
            "name",
            "must be 1 to 1024 bytes without NUL characters",
        ));
    }
    Ok(())
}

fn data_type(text: &str) -> Result<DataType, LangSmithError> {
    DataType::parse(text).ok_or_else(|| invalid("data_type", "must be kv, llm or chat"))
}

/// A JSON schema: an object (or nothing).
fn schema(field: &str, value: Option<Value>) -> Result<Option<Value>, LangSmithError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(map)) => Ok(Some(Value::Object(map))),
        Some(_) => Err(invalid(field, "must be a JSON object")),
    }
}

/// The live dataset `id` of the workspace, or 404.
pub async fn live_dataset(
    state: &AppState,
    scope: &WorkspaceScope,
    id: DatasetId,
) -> Result<Dataset, LangSmithError> {
    state
        .meta()
        .datasets()
        .get(scope, id)
        .await
        .map_err(|e| Failure::from(e).langsmith())?
        .ok_or_else(not_found)
}

/// The `Dataset`s of `datasets`, with their experiments.
async fn datasets_json(
    state: &AppState,
    scope: &WorkspaceScope,
    datasets: &[Dataset],
) -> Result<Vec<Value>, LangSmithError> {
    let ids: Vec<DatasetId> = datasets.iter().map(|d| d.id).collect();
    let summaries: HashMap<DatasetId, DatasetSummary> = state
        .meta()
        .datasets()
        .summaries(scope, &ids)
        .await
        .map_err(|e| Failure::from(e).langsmith())?;
    Ok(datasets
        .iter()
        .map(|dataset| dataset_json(dataset, summaries.get(&dataset.id)))
        .collect())
}

/// The body of `POST /datasets`.
#[derive(Deserialize)]
pub struct DatasetCreate {
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    data_type: Option<String>,
    #[serde(default)]
    inputs_schema_definition: Option<Value>,
    #[serde(default)]
    outputs_schema_definition: Option<Value>,
    #[serde(default)]
    transformations: Option<Value>,
    #[serde(default)]
    extra: Option<Map<String, Value>>,
}

/// `POST /datasets`.
pub async fn create(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    LangSmithJson(body): LangSmithJson<DatasetCreate>,
) -> Result<Response, LangSmithError> {
    check_name(&body.name)?;
    let metadata = match body.extra.as_ref().and_then(|extra| extra.get("metadata")) {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(metadata)) => metadata.clone(),
        Some(_) => return Err(invalid("extra.metadata", "must be a JSON object")),
    };
    let dataset = NewDataset {
        name: body.name,
        description: body.description,
        data_type: body
            .data_type
            .as_deref()
            .map(data_type)
            .transpose()?
            .unwrap_or_default(),
        inputs_schema: schema("inputs_schema_definition", body.inputs_schema_definition)?,
        outputs_schema: schema("outputs_schema_definition", body.outputs_schema_definition)?,
        transformations: body.transformations.filter(|value| !value.is_null()),
        metadata,
    };
    let dataset = state
        .meta()
        .datasets()
        .create(tenant.scope(), dataset)
        .await
        .map_err(name_taken)?;
    Ok(Json(dataset_json(&dataset, None)).into_response())
}

/// `GET /datasets/{dataset_id}`.
pub async fn read(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    Path(id): Path<String>,
) -> Result<Response, LangSmithError> {
    let dataset = live_dataset(&state, tenant.scope(), dataset_id(&id)?).await?;
    let json = datasets_json(&state, tenant.scope(), std::slice::from_ref(&dataset)).await?;
    Ok(Json(json.into_iter().next().unwrap_or(Value::Null)).into_response())
}

/// `limit` (1 to [`MAX_PAGE`]) and `offset` (at most [`MAX_OFFSET`]).
pub fn page(params: &QueryParams) -> Result<(u64, u32), LangSmithError> {
    let limit: u32 = params
        .parsed("limit", "must be a number from 1 to 100")?
        .unwrap_or(MAX_PAGE);
    if !(1..=MAX_PAGE).contains(&limit) {
        return Err(invalid("limit", "must be a number from 1 to 100"));
    }
    let offset: u64 = params
        .parsed("offset", "must be a number from 0 to 1000000")?
        .unwrap_or(0);
    if offset > MAX_OFFSET {
        return Err(invalid("offset", "must be a number from 0 to 1000000"));
    }
    Ok((offset, limit))
}

/// A JSON object of a query parameter.
pub fn object_param(
    params: &QueryParams,
    key: &str,
) -> Result<Option<Map<String, Value>>, LangSmithError> {
    match params.get(key) {
        None => Ok(None),
        Some(text) => match orrery_ingest::json::parse(text.as_bytes()) {
            Ok(Value::Object(map)) => Ok(Some(map)),
            _ => Err(invalid(key, "must be a JSON object")),
        },
    }
}

/// `GET /datasets?...`: a page of datasets, newest first.
pub async fn list(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    params: QueryParams,
) -> Result<Response, LangSmithError> {
    let (offset, limit) = page(&params)?;
    let ids = params
        .all("id")
        .iter()
        .map(|id| dataset_id(id))
        .collect::<Result<Vec<_>, _>>()?;
    let filter = DatasetFilter {
        ids: (!ids.is_empty()).then_some(ids),
        name: params.get("name").map(str::to_owned),
        name_contains: params.get("name_contains").map(str::to_owned),
        data_type: params.get("data_type").map(data_type).transpose()?,
        metadata: object_param(&params, "metadata")?,
    };
    let datasets = state
        .meta()
        .datasets()
        .list_offset(tenant.scope(), &filter, offset, limit)
        .await
        .map_err(|e| Failure::from(e).langsmith())?;
    let json = datasets_json(&state, tenant.scope(), &datasets).await?;
    Ok(Json(Value::Array(json)).into_response())
}

/// The body of `PATCH /datasets/{id}`; `null` fields are ignored.
#[derive(Deserialize)]
pub struct DatasetPatch {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    inputs_schema_definition: Option<Value>,
    #[serde(default)]
    outputs_schema_definition: Option<Value>,
    #[serde(default)]
    metadata: Option<Map<String, Value>>,
}

/// `PATCH /datasets/{dataset_id}`.
pub async fn update(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    Path(id): Path<String>,
    LangSmithJson(body): LangSmithJson<DatasetPatch>,
) -> Result<Response, LangSmithError> {
    let id = dataset_id(&id)?;
    if let Some(name) = &body.name {
        check_name(name)?;
    }
    let set = |value: Option<Value>| value.map_or(Patch::Unchanged, Patch::Set);
    let update = DatasetUpdate {
        name: body.name,
        description: body.description.map_or(Patch::Unchanged, Patch::Set),
        inputs_schema: set(schema(
            "inputs_schema_definition",
            body.inputs_schema_definition,
        )?),
        outputs_schema: set(schema(
            "outputs_schema_definition",
            body.outputs_schema_definition,
        )?),
        metadata: body.metadata,
    };
    let dataset = state
        .meta()
        .datasets()
        .update(tenant.scope(), id, update)
        .await
        .map_err(name_taken)?
        .ok_or_else(not_found)?;
    let json = datasets_json(&state, tenant.scope(), std::slice::from_ref(&dataset)).await?;
    Ok(Json(json.into_iter().next().unwrap_or(Value::Null)).into_response())
}

/// `DELETE /datasets/{dataset_id}`: a soft delete.
pub async fn delete(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    Path(id): Path<String>,
) -> Result<Response, LangSmithError> {
    let id = dataset_id(&id)?;
    let deleted = state
        .meta()
        .datasets()
        .delete(tenant.scope(), id)
        .await
        .map_err(|e| Failure::from(e).langsmith())?;
    if deleted {
        Ok(StatusCode::NO_CONTENT.into_response())
    } else {
        Err(not_found())
    }
}

/// The body of `PUT /datasets/{id}/tags`.
#[derive(Deserialize)]
pub struct TagPut {
    as_of: String,
    tag: String,
}

/// `PUT /datasets/{dataset_id}/tags`: points `tag` at the newest version
/// created at or before `as_of`.
pub async fn put_tag(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    Path(id): Path<String>,
    LangSmithJson(body): LangSmithJson<TagPut>,
) -> Result<Response, LangSmithError> {
    let id = dataset_id(&id)?;
    check_tag("tag", &body.tag).map_err(|e| Failure::from(e).langsmith())?;
    let as_of =
        parse_time(&body.as_of).ok_or_else(|| invalid("as_of", "must be an RFC 3339 timestamp"))?;
    let datasets = state.meta().datasets();
    let resolved = datasets
        .resolve(tenant.scope(), id, &VersionRef::AsOf(as_of))
        .await
        .map_err(|e| Failure::from(e).langsmith())?
        .ok_or_else(not_found)?;
    if resolved.version == 0 {
        return Err(LangSmithError::new(
            ErrorCode::InvalidRequest,
            "as_of: the dataset has no version created at or before it",
        ));
    }
    let version = datasets
        .put_tag(tenant.scope(), id, &body.tag, resolved.version)
        .await
        .map_err(|e| Failure::from(e).langsmith())?
        .ok_or_else(not_found)?;
    Ok(Json(version_json(&version)).into_response())
}

/// `GET /datasets/{dataset_id}/versions?search=&limit=&offset=`.
pub async fn versions(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    Path(id): Path<String>,
    params: QueryParams,
) -> Result<Response, LangSmithError> {
    let id = dataset_id(&id)?;
    let (offset, limit) = page(&params)?;
    let search = params.get("search").filter(|text| !text.is_empty());
    let versions = state
        .meta()
        .datasets()
        .versions_offset(tenant.scope(), id, search, offset, limit)
        .await
        .map_err(|e| Failure::from(e).langsmith())?
        .ok_or_else(not_found)?;
    let json: Vec<Value> = versions.iter().map(version_json).collect();
    Ok(Json(Value::Array(json)).into_response())
}

/// `GET /datasets/{dataset_id}/version?as_of=` or `?tag=`.
pub async fn version(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    Path(id): Path<String>,
    params: QueryParams,
) -> Result<Response, LangSmithError> {
    let id = dataset_id(&id)?;
    let at = match (params.get("as_of"), params.get("tag")) {
        (Some(as_of), None) => VersionRef::AsOf(
            parse_time(as_of).ok_or_else(|| invalid("as_of", "must be an RFC 3339 timestamp"))?,
        ),
        (None, Some(tag)) => VersionRef::Tag(tag.to_owned()),
        _ => return Err(invalid("as_of", "exactly one of as_of and tag is required")),
    };
    let datasets = state.meta().datasets();
    live_dataset(&state, tenant.scope(), id).await?;
    let resolved = datasets
        .resolve(tenant.scope(), id, &at)
        .await
        .map_err(|e| Failure::from(e).langsmith())?
        .filter(|resolved| resolved.version > 0)
        .ok_or_else(|| LangSmithError::new(ErrorCode::NotFound, "Dataset version not found"))?;
    let version = datasets
        .version(tenant.scope(), id, resolved.version)
        .await
        .map_err(|e| Failure::from(e).langsmith())?
        .ok_or_else(|| LangSmithError::new(ErrorCode::NotFound, "Dataset version not found"))?;
    Ok(Json(version_json(&version)).into_response())
}
