//! Examples (`docs/contracts/langsmith-compat.md` section 7.2), in the
//! processes that serve the API:
//!
//! - `POST` and `PATCH /v1/platform/datasets/{dataset_id}/examples`:
//!   multipart creates and updates ([`crate::datasets::multipart`]), one
//!   dataset version per request, all or nothing;
//! - `GET /examples/{id}?as_of=` and `GET /examples?...`: examples as of
//!   a version (a time or a tag), with absolute signed `attachment_urls`;
//! - `DELETE /examples/{id}` and `DELETE /examples?example_ids=...`.

use std::collections::BTreeMap;

use axum::Json;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Uri};
use axum::response::{IntoResponse as _, Response};
use orrery_core::dataset::VersionRef;
use orrery_core::error::ErrorCode;
use orrery_core::ids::{DatasetId, ExampleId, WorkspaceScope};
use orrery_ingest::budget::Reservation;
use orrery_meta::{
    ExampleFilter, ExamplePaging, MAX_EXAMPLE_LOOKUP, ResolvedVersion, WrittenVersion,
};
use serde_json::{Value, json};
use url::Url;

use crate::auth::{LangSmithApi, Tenant};
use crate::datasets::Failure;
use crate::datasets::multipart::{self, Kind};
use crate::datasets::render::{self, Selection};
use crate::datasets::write::{self, Draft, Upload};
use crate::error::LangSmithError;
use crate::langsmith::datasets::{dataset_id, live_dataset, object_param, page};
use crate::langsmith::request::{QueryParams, invalid};
use crate::langsmith::runs::request_base;
use crate::state::AppState;

fn not_found() -> LangSmithError {
    LangSmithError::new(ErrorCode::NotFound, "Example not found")
}

/// An example id from the path: 422 when it is not a UUID.
fn example_id(text: &str) -> Result<ExampleId, LangSmithError> {
    text.parse()
        .map_err(|_| invalid("example_id", "must be a UUID"))
}

/// The answer to a multipart write: `UpsertExamplesResponse`.
fn upsert_response(written: &[WrittenVersion]) -> Value {
    let ids: Vec<ExampleId> = written
        .iter()
        .flat_map(|version| version.example_ids.iter().copied())
        .collect();
    let as_of = written.iter().map(|version| version.created_at).max();
    json!({"example_ids": ids, "count": ids.len(), "as_of": as_of})
}

/// A multipart write of `kind` to `dataset_id`.
async fn multipart_write(
    state: &AppState,
    scope: WorkspaceScope,
    (dataset_id, kind): (DatasetId, Kind),
    headers: &HeaderMap,
    body: Body,
) -> Result<Vec<WrittenVersion>, LangSmithError> {
    // An unknown dataset is refused before its body is read.
    live_dataset(state, &scope, dataset_id).await?;
    let mut reservation = state.read_budget().reservation();
    let mut upload = Upload::new(scope);
    let drafts = match multipart::read(
        state.blob(),
        &mut upload,
        (dataset_id, kind),
        headers,
        body,
        &mut reservation,
    )
    .await
    {
        Ok(drafts) => drafts,
        Err(failure) => {
            upload.discard(state).await;
            return Err(failure.langsmith());
        }
    };
    write::commit(state, upload, vec![(dataset_id, drafts)], &mut reservation)
        .await
        .map_err(Failure::langsmith)
}

/// `POST /v1/platform/datasets/{dataset_id}/examples`.
pub async fn create_multipart(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, LangSmithError> {
    let id = dataset_id(&id)?;
    let written =
        multipart_write(&state, *tenant.scope(), (id, Kind::Create), &headers, body).await?;
    Ok(Json(upsert_response(&written)).into_response())
}

/// `PATCH /v1/platform/datasets/{dataset_id}/examples`.
pub async fn update_multipart(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, LangSmithError> {
    let id = dataset_id(&id)?;
    let written =
        multipart_write(&state, *tenant.scope(), (id, Kind::Update), &headers, body).await?;
    Ok(Json(upsert_response(&written)).into_response())
}

/// The version `as_of` (a time or a tag; the newest when absent) names in
/// `dataset_id`: 404 for an unknown dataset or tag.
async fn resolve(
    state: &AppState,
    scope: &WorkspaceScope,
    dataset_id: DatasetId,
    as_of: Option<&str>,
) -> Result<ResolvedVersion, LangSmithError> {
    let at = as_of.map_or(VersionRef::Latest, VersionRef::parse_as_of);
    state
        .meta()
        .datasets()
        .resolve(scope, dataset_id, &at)
        .await
        .map_err(|e| Failure::from(e).langsmith())?
        .ok_or_else(|| match at {
            VersionRef::Tag(_) => LangSmithError::new(ErrorCode::NotFound, "Dataset tag not found"),
            _ => LangSmithError::new(ErrorCode::NotFound, "Dataset not found"),
        })
}

/// One example as of a version, rendered with every field.
async fn read_one(
    state: &AppState,
    scope: &WorkspaceScope,
    id: ExampleId,
    as_of: Option<&str>,
    base: Option<&Url>,
) -> Result<Value, LangSmithError> {
    let examples = state.meta().examples();
    let dataset = examples
        .dataset_of(scope, id)
        .await
        .map_err(|e| Failure::from(e).langsmith())?
        .ok_or_else(not_found)?;
    let version = resolve(state, scope, dataset, as_of).await?;
    let example = examples
        .get(scope, dataset, id, version.version, version.latest)
        .await
        .map_err(|e| Failure::from(e).langsmith())?
        .ok_or_else(not_found)?;
    let mut reservation = state.read_budget().reservation();
    let loaded = render::load(
        state,
        scope,
        vec![example],
        render::Values::BOTH,
        &mut reservation,
    )
    .await
    .map_err(Failure::langsmith)?;
    let loaded = loaded.into_iter().next().ok_or_else(not_found)?;
    Ok(render::langsmith_example(
        state,
        scope,
        &loaded,
        base,
        &Selection::all(),
    ))
}

/// `GET /examples/{example_id}?as_of=`.
pub async fn read(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    Path(id): Path<String>,
    params: QueryParams,
    uri: Uri,
    headers: HeaderMap,
) -> Result<Response, LangSmithError> {
    let id = example_id(&id)?;
    let base = request_base(&headers, &uri);
    let example = read_one(
        &state,
        tenant.scope(),
        id,
        params.get("as_of").filter(|text| !text.is_empty()),
        base.as_ref(),
    )
    .await?;
    Ok(Json(example).into_response())
}

/// The examples a list names: a dataset as of a version, or ids across
/// datasets.
enum Scope {
    Dataset(DatasetId, ResolvedVersion),
    Ids(Option<orrery_core::time::Timestamp>),
}

/// `GET /examples?dataset=&id=&as_of=&splits=&metadata=&select=&...`.
pub async fn list(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    params: QueryParams,
    uri: Uri,
    headers: HeaderMap,
) -> Result<Response, LangSmithError> {
    let scope = *tenant.scope();
    let (offset, limit) = page(&params)?;
    if params.get("filter").is_some_and(|text| !text.is_empty()) {
        return Err(invalid("filter", "is not supported by orrery"));
    }
    let ids = params
        .all("id")
        .iter()
        .map(|id| example_id(id))
        .collect::<Result<Vec<_>, _>>()?;
    if ids.len() > MAX_EXAMPLE_LOOKUP {
        return Err(invalid("id", "names at most 1000 examples"));
    }
    let splits: Vec<String> = params.all("splits").to_vec();
    let select: Vec<String> = params.all("select").to_vec();
    let selection = Selection::of(
        &select,
        params.flag("exclude_default_fields")?.unwrap_or(false),
    )
    .map_err(Failure::langsmith)?;
    let filter = ExampleFilter {
        ids: (!ids.is_empty()).then_some(ids),
        splits: (!splits.is_empty()).then_some(splits),
        metadata: object_param(&params, "metadata")?,
    };
    let as_of = params.get("as_of").filter(|text| !text.is_empty());
    let target = match params.get("dataset").filter(|text| !text.is_empty()) {
        Some(dataset) => {
            let dataset = dataset_id(dataset)?;
            Scope::Dataset(dataset, resolve(&state, &scope, dataset, as_of).await?)
        }
        None if filter.ids.is_some() => match as_of.map(VersionRef::parse_as_of) {
            None | Some(VersionRef::Latest) => Scope::Ids(None),
            Some(VersionRef::AsOf(at)) => Scope::Ids(Some(at)),
            Some(_) => {
                return Err(invalid(
                    "as_of",
                    "must be a time when examples are named by id without a dataset",
                ));
            }
        },
        None => return Err(invalid("dataset", "dataset or id is required")),
    };
    let examples = state.meta().examples();
    let found = match target {
        Scope::Dataset(dataset, version) => examples
            .list(
                &scope,
                dataset,
                (version.version, version.latest),
                &filter,
                ExamplePaging::Offset { offset, limit },
            )
            .await
            .map(|page| page.items),
        Scope::Ids(at) => {
            examples
                .list_by_ids(&scope, at, &filter, offset, limit)
                .await
        }
    }
    .map_err(|e| Failure::from(e).langsmith())?;
    let mut reservation = state.read_budget().reservation();
    let loaded = render::load(&state, &scope, found, selection.values(), &mut reservation)
        .await
        .map_err(Failure::langsmith)?;
    let base = request_base(&headers, &uri);
    let json: Vec<Value> = loaded
        .iter()
        .map(|loaded| render::langsmith_example(&state, &scope, loaded, base.as_ref(), &selection))
        .collect();
    Ok(Json(Value::Array(json)).into_response())
}

/// Deletes `ids`: one version per dataset they belong to, all or
/// nothing; 404 when one is not a live example.
async fn delete_examples(
    state: &AppState,
    scope: WorkspaceScope,
    ids: &[ExampleId],
) -> Result<(), LangSmithError> {
    let owners = state
        .meta()
        .examples()
        .datasets_of(&scope, ids)
        .await
        .map_err(|e| Failure::from(e).langsmith())?;
    let mut writes: BTreeMap<DatasetId, Vec<Draft>> = BTreeMap::new();
    for id in ids {
        let dataset = owners.get(id).ok_or_else(not_found)?;
        writes.entry(*dataset).or_default().push(Draft::Delete(*id));
    }
    let mut reservation: Reservation = state.read_budget().reservation();
    write::commit(
        state,
        Upload::new(scope),
        writes.into_iter().collect(),
        &mut reservation,
    )
    .await
    .map_err(Failure::langsmith)?;
    Ok(())
}

/// `DELETE /examples/{example_id}`.
pub async fn delete(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    Path(id): Path<String>,
) -> Result<Response, LangSmithError> {
    let id = example_id(&id)?;
    delete_examples(&state, *tenant.scope(), &[id]).await?;
    Ok(Json(json!({})).into_response())
}

/// `DELETE /examples?example_ids=...`.
pub async fn delete_many(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    params: QueryParams,
) -> Result<Response, LangSmithError> {
    let mut ids = params
        .all("example_ids")
        .iter()
        .map(|id| example_id(id))
        .collect::<Result<Vec<_>, _>>()?;
    ids.sort_unstable();
    ids.dedup();
    if ids.is_empty() || ids.len() > MAX_EXAMPLE_LOOKUP {
        return Err(invalid("example_ids", "must name 1 to 1000 examples"));
    }
    delete_examples(&state, *tenant.scope(), &ids).await?;
    Ok(Json(json!({})).into_response())
}
