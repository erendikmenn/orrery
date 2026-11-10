//! Dataset examples (`api/openapi.yaml`, tag Examples;
//! `docs/contracts/data-model.md` section 11).
//!
//! Reads select a version by number (`version`), tag (`tag`) or time
//! (`as_of`, the newest version created at or before it), the latest by
//! default. Every write is one new dataset version, all or nothing,
//! through the same write path as LangSmith's endpoints
//! ([`crate::datasets::write`]): creates follow the same id rules (409),
//! and examples made from runs copy the runs' merged inputs, outputs and
//! attachments.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse as _, Response};
use orrery_core::dataset::VersionRef;
use orrery_core::error::{ErrorCode, ValidationError};
use orrery_core::ids::{DatasetId, ExampleId, RunId, TraceId, WorkspaceScope};
use orrery_core::page::{DEFAULT_PAGE_SIZE, validate_limit};
use orrery_core::patch::{self, Patch};
use orrery_core::time::Timestamp;
use orrery_meta::{Example, ExampleFilter, ExamplePaging, ResolvedVersion, WrittenVersion};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::auth::{Actor, Tenant};
use crate::datasets::render::{self, Values};
use crate::datasets::write::{self, Draft, DraftCreate, DraftUpdate, SPLIT_METADATA_KEY, Upload};
use crate::error::ApiError;
use crate::langsmith::request::QueryParams;
use crate::state::AppState;
use crate::v1::datasets::live_dataset;
use crate::v1::extract::{ApiJson, path_id};

/// The most examples one create names.
pub const MAX_EXAMPLES_PER_REQUEST: usize = 1_000;

fn invalid(field: &str, message: &str) -> ApiError {
    ApiError::invalid(&ValidationError::new(field, message))
}

/// The version a read names: at most one of `version`, `tag` and `as_of`.
fn version_ref(params: &QueryParams) -> Result<VersionRef, ApiError> {
    let version = params
        .get("version")
        .map(|text| match text.parse::<i64>() {
            Ok(n) if n >= 1 => Ok(VersionRef::Number(n)),
            _ => Err(invalid("version", "must be a number of at least 1")),
        })
        .transpose()?;
    let tag = params.get("tag").map(|tag| VersionRef::Tag(tag.to_owned()));
    let as_of = params
        .get("as_of")
        .map(|text| {
            Timestamp::parse(text)
                .map(VersionRef::AsOf)
                .map_err(|_| invalid("as_of", "must be an RFC 3339 timestamp"))
        })
        .transpose()?;
    let mut given = [version, tag, as_of].into_iter().flatten();
    let at = given.next().unwrap_or_default();
    if given.next().is_some() {
        return Err(invalid(
            "version",
            "at most one of version, tag and as_of may be given",
        ));
    }
    Ok(at)
}

/// The version `at` names in `dataset`: 404 for an unknown version or
/// tag, and "dataset not found" when the dataset itself is not a live
/// dataset of the workspace (as every other dataset route says).
async fn resolve(
    state: &AppState,
    scope: &WorkspaceScope,
    dataset: DatasetId,
    at: &VersionRef,
) -> Result<ResolvedVersion, ApiError> {
    let datasets = state.meta().datasets();
    if let Some(version) = datasets.resolve(scope, dataset, at).await? {
        return Ok(version);
    }
    // Only on the failure path: name what is missing.
    if datasets.get(scope, dataset).await?.is_none() {
        return Err(ApiError::not_found("dataset"));
    }
    Err(ApiError::not_found("dataset version"))
}

/// `Example`s with their values.
async fn examples_json(
    state: &AppState,
    scope: &WorkspaceScope,
    examples: Vec<Example>,
) -> Result<Vec<Value>, ApiError> {
    let mut reservation = state.read_budget().reservation();
    let loaded = render::load(state, scope, examples, Values::BOTH, &mut reservation)
        .await
        .map_err(crate::datasets::Failure::api)?;
    Ok(loaded.iter().map(render::api_example).collect())
}

/// `GET /datasets/{dataset_id}/examples`.
pub async fn list(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(dataset_id): Path<String>,
    params: QueryParams,
) -> Result<Response, ApiError> {
    let scope = *tenant.scope();
    let dataset = live_dataset(&state, &scope, &dataset_id).await?;
    let at = version_ref(&params)?;
    let limit: u32 = params
        .get("limit")
        .map(|text| {
            text.parse()
                .map_err(|_| invalid("limit", "must be a number"))
        })
        .transpose()?
        .unwrap_or(DEFAULT_PAGE_SIZE);
    let limit = validate_limit(limit)?;
    let splits = params.all("split").to_vec();
    let version = resolve(&state, &scope, dataset.id, &at).await?;
    let page = state
        .meta()
        .examples()
        .list(
            &scope,
            dataset.id,
            (version.version, version.latest),
            &ExampleFilter {
                splits: (!splits.is_empty()).then_some(splits),
                ..ExampleFilter::default()
            },
            ExamplePaging::Cursor {
                cursor: params.get("cursor"),
                limit,
            },
        )
        .await?;
    let items = examples_json(&state, &scope, page.items).await?;
    let mut body = json!({
        "version": version.version,
        "next_cursor": page.next_cursor,
    });
    if let Some(fields) = body.as_object_mut() {
        fields.insert("items".into(), Value::Array(items));
    }
    Ok(Json(body).into_response())
}

/// `ExampleWriteResult`.
fn write_result(written: &[WrittenVersion]) -> Result<Value, ApiError> {
    let version = written
        .first()
        .ok_or_else(|| ApiError::new(ErrorCode::Internal, "internal error"))?;
    Ok(json!({
        "version": version.version,
        "as_of": version.created_at,
        "example_ids": version.example_ids,
    }))
}

/// One write of `drafts` to `dataset`.
async fn write(
    state: &AppState,
    scope: WorkspaceScope,
    dataset: DatasetId,
    drafts: Vec<Draft>,
) -> Result<Vec<WrittenVersion>, ApiError> {
    let mut reservation = state.read_budget().reservation();
    write::commit(
        state,
        Upload::new(scope),
        vec![(dataset, drafts)],
        &mut reservation,
    )
    .await
    .map_err(crate::datasets::Failure::api)
}

/// `ExampleCreate`.
#[derive(Deserialize)]
pub struct ExampleCreate {
    #[serde(default)]
    id: Option<ExampleId>,
    #[serde(deserialize_with = "orrery_core::json::deserialize_object")]
    inputs: Map<String, Value>,
    #[serde(
        default,
        deserialize_with = "orrery_core::json::deserialize_optional_object"
    )]
    outputs: Option<Map<String, Value>>,
    #[serde(default)]
    metadata: Option<Map<String, Value>>,
    #[serde(default)]
    splits: Option<Vec<String>>,
    #[serde(default)]
    source_run_id: Option<RunId>,
}

/// The body of `POST /datasets/{dataset_id}/examples`.
#[derive(Deserialize)]
pub struct ExamplesCreate {
    examples: Vec<ExampleCreate>,
}

fn check_count(field: &str, count: usize) -> Result<(), ApiError> {
    if count == 0 || count > MAX_EXAMPLES_PER_REQUEST {
        return Err(invalid(
            field,
            &format!("must hold 1 to {MAX_EXAMPLES_PER_REQUEST} items"),
        ));
    }
    Ok(())
}

/// Splits as the orrery API takes them: a list names at least one
/// (`ExampleCreate.splits` has `minItems: 1`), and so does the
/// `metadata.dataset_split` a write gives instead of `splits`.
fn named_splits(
    splits: Option<Vec<String>>,
    metadata: Option<&Map<String, Value>>,
) -> Result<Option<Vec<String>>, ApiError> {
    const NAMES_ONE: &str = "must name at least one split";
    match &splits {
        Some(names) if names.is_empty() => Err(invalid("splits", NAMES_ONE)),
        None if metadata
            .and_then(|metadata| metadata.get(SPLIT_METADATA_KEY))
            .and_then(Value::as_array)
            .is_some_and(Vec::is_empty) =>
        {
            Err(invalid("metadata.dataset_split", NAMES_ONE))
        }
        _ => Ok(splits),
    }
}

/// `POST /datasets/{dataset_id}/examples`: one new version.
pub async fn create(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(dataset_id): Path<String>,
    ApiJson(body): ApiJson<ExamplesCreate>,
) -> Result<Response, ApiError> {
    let dataset = live_dataset(&state, tenant.scope(), &dataset_id).await?;
    check_count("examples", body.examples.len())?;
    let drafts = body
        .examples
        .into_iter()
        .map(|example| {
            let mut draft = DraftCreate::new(example.id.unwrap_or_else(ExampleId::new_v7));
            draft.inputs = Some(Value::Object(example.inputs));
            draft.outputs = example.outputs.map(Value::Object);
            draft.split = named_splits(example.splits, example.metadata.as_ref())?;
            draft.metadata = example.metadata.unwrap_or_default();
            draft.source_run_id = example.source_run_id;
            Ok(Draft::Create(draft))
        })
        .collect::<Result<Vec<_>, ApiError>>()?;
    let written = write(&state, *tenant.scope(), dataset.id, drafts).await?;
    Ok((StatusCode::CREATED, Json(write_result(&written)?)).into_response())
}

/// A run named by `ExamplesFromRuns`.
#[derive(Deserialize)]
pub struct RunRef {
    run_id: RunId,
    #[serde(default)]
    trace_id: Option<TraceId>,
}

/// `ExamplesFromRuns`.
#[derive(Deserialize)]
pub struct ExamplesFromRuns {
    runs: Vec<RunRef>,
    #[serde(default = "yes")]
    use_outputs_as_reference: bool,
    #[serde(default)]
    splits: Option<Vec<String>>,
}

const fn yes() -> bool {
    true
}

/// `POST /datasets/{dataset_id}/examples/from-runs`: one example per run,
/// with the run's merged inputs (and outputs) and attachments.
pub async fn from_runs(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(dataset_id): Path<String>,
    ApiJson(body): ApiJson<ExamplesFromRuns>,
) -> Result<Response, ApiError> {
    let dataset = live_dataset(&state, tenant.scope(), &dataset_id).await?;
    check_count("runs", body.runs.len())?;
    let splits = named_splits(body.splits, None)?;
    let drafts = body
        .runs
        .into_iter()
        .map(|run| {
            let mut draft = DraftCreate::new(ExampleId::new_v7());
            draft.source_run_id = Some(run.run_id);
            draft.source_trace_id = run.trace_id;
            draft.use_source_run_io = true;
            if !body.use_outputs_as_reference {
                // An explicit null: the run's outputs are not copied.
                draft.outputs = Some(Value::Null);
            }
            draft.split.clone_from(&splits);
            Draft::Create(draft)
        })
        .collect();
    let written = write(&state, *tenant.scope(), dataset.id, drafts).await?;
    Ok((StatusCode::CREATED, Json(write_result(&written)?)).into_response())
}

/// The ids of `GET`, `PATCH` and `DELETE` on an example.
fn ids(dataset_id: &str, example_id: &str) -> Result<(DatasetId, ExampleId), ApiError> {
    Ok((
        path_id(dataset_id, "dataset")?,
        path_id(example_id, "example")?,
    ))
}

/// Example `id` of `dataset` as of `at`, or 404.
async fn example_at(
    state: &AppState,
    scope: &WorkspaceScope,
    (dataset, id): (DatasetId, ExampleId),
    at: &VersionRef,
) -> Result<Example, ApiError> {
    let version = resolve(state, scope, dataset, at).await?;
    state
        .meta()
        .examples()
        .get(scope, dataset, id, version.version, version.latest)
        .await?
        .ok_or_else(|| ApiError::not_found("example"))
}

async fn example_json(
    state: &AppState,
    scope: &WorkspaceScope,
    example: Example,
) -> Result<Value, ApiError> {
    examples_json(state, scope, vec![example])
        .await?
        .into_iter()
        .next()
        .ok_or_else(|| ApiError::not_found("example"))
}

/// `GET /datasets/{dataset_id}/examples/{example_id}`. A job key may
/// read only the examples its grants name.
pub async fn get(
    State(state): State<AppState>,
    actor: Actor,
    Path((dataset_id, example_id)): Path<(String, String)>,
    params: QueryParams,
) -> Result<Response, ApiError> {
    actor.require(|job| {
        ids(&dataset_id, &example_id)
            .is_ok_and(|(dataset, example)| job.grants.allows_example(dataset, example))
    })?;
    let tenant = actor.tenant();
    let ids = ids(&dataset_id, &example_id)?;
    let at = version_ref(&params)?;
    let example = example_at(&state, tenant.scope(), ids, &at).await?;
    Ok(Json(example_json(&state, tenant.scope(), example).await?).into_response())
}

/// `ExampleUpdate` (JSON Merge Patch).
#[derive(Deserialize)]
pub struct ExamplePatch {
    #[serde(
        default,
        deserialize_with = "orrery_core::json::deserialize_present_object"
    )]
    inputs: Option<Map<String, Value>>,
    #[serde(
        default,
        deserialize_with = "orrery_core::json::deserialize_patch_object"
    )]
    outputs: Patch<Map<String, Value>>,
    #[serde(default, deserialize_with = "patch::present")]
    metadata: Option<Map<String, Value>>,
    #[serde(default, deserialize_with = "patch::present")]
    splits: Option<Vec<String>>,
}

/// The live example `id` of `dataset` (of the workspace), or 404.
async fn live_example(
    state: &AppState,
    scope: &WorkspaceScope,
    (dataset, id): (DatasetId, ExampleId),
) -> Result<(), ApiError> {
    example_at(state, scope, (dataset, id), &VersionRef::Latest)
        .await
        .map(|_| ())
}

/// `PATCH /datasets/{dataset_id}/examples/{example_id}`: a new version.
pub async fn update(
    State(state): State<AppState>,
    tenant: Tenant,
    Path((dataset_id, example_id)): Path<(String, String)>,
    ApiJson(body): ApiJson<ExamplePatch>,
) -> Result<Response, ApiError> {
    let scope = *tenant.scope();
    let (dataset, id) = ids(&dataset_id, &example_id)?;
    live_example(&state, &scope, (dataset, id)).await?;
    let mut draft = DraftUpdate::new(id);
    draft.inputs = body.inputs.map(Value::Object);
    draft.outputs = match body.outputs {
        Patch::Unchanged => Patch::Unchanged,
        Patch::Clear => Patch::Clear,
        Patch::Set(map) => Patch::Set(Value::Object(map)),
    };
    draft.split = named_splits(body.splits, body.metadata.as_ref())?;
    draft.metadata = body.metadata;
    let written = write(&state, scope, dataset, vec![Draft::Update(draft)]).await?;
    let version = written
        .first()
        .ok_or_else(|| ApiError::new(ErrorCode::Internal, "internal error"))?
        .version;
    let example = example_at(&state, &scope, (dataset, id), &VersionRef::Number(version)).await?;
    Ok(Json(example_json(&state, &scope, example).await?).into_response())
}

/// `DELETE /datasets/{dataset_id}/examples/{example_id}`: a new version
/// without the example.
pub async fn delete(
    State(state): State<AppState>,
    tenant: Tenant,
    Path((dataset_id, example_id)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let scope = *tenant.scope();
    let (dataset, id) = ids(&dataset_id, &example_id)?;
    live_example(&state, &scope, (dataset, id)).await?;
    write(&state, scope, dataset, vec![Draft::Delete(id)]).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `GET /datasets/{dataset_id}/examples/{example_id}/attachments/{name}`:
/// the attachment as a download.
pub async fn attachment(
    State(state): State<AppState>,
    tenant: Tenant,
    Path((dataset_id, example_id, name)): Path<(String, String, String)>,
    params: QueryParams,
) -> Result<Response, ApiError> {
    let ids = ids(&dataset_id, &example_id)?;
    let at = version_ref(&params)?;
    let example = example_at(&state, tenant.scope(), ids, &at).await?;
    let attachment = example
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bulk_write_names_1_to_1000_examples() {
        assert!(check_count("examples", 1).is_ok());
        assert!(check_count("examples", MAX_EXAMPLES_PER_REQUEST).is_ok());
        assert!(check_count("examples", 0).is_err());
        assert!(check_count("examples", MAX_EXAMPLES_PER_REQUEST + 1).is_err());
    }

    #[test]
    fn a_run_is_used_as_the_reference_unless_told_otherwise() {
        assert!(yes());
    }
}
