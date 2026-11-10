//! LangSmith's legacy JSON example writes
//! (`docs/contracts/langsmith-compat.md` section 7.2): `POST /examples`,
//! `POST /examples/bulk`, `PATCH /examples/{id}` and
//! `PATCH /examples/bulk`.
//!
//! Python uses them for the life of a client whose `/info` failed once
//! (it then caches defaults without `dataset_examples_multipart_enabled`).
//! They are thin adapters onto the multipart write path: the same drafts,
//! the same checks, one dataset version per request, all or nothing. A
//! request's examples belong to one dataset. Bodies are JSON of at most
//! [`MAX_BODY_BYTES`], decoded leniently and held within the read budget.

use std::collections::BTreeMap;

use axum::Json;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Uri, header};
use axum::response::{IntoResponse as _, Response};
use orrery_core::error::ErrorCode;
use orrery_core::ids::{DatasetId, ExampleId, RunId, WorkspaceScope};
use orrery_core::patch::Patch;
use orrery_ingest::body::{BodyLimits, ContentEncoding, decode_to_bytes, read_raw};
use orrery_ingest::budget::Reservation;
use orrery_ingest::shape::{JSON_VALUE_BYTES, json_values};
use orrery_meta::{
    ExampleFilter, ExamplePaging, MAX_EXAMPLE_LOOKUP, MAX_EXAMPLES_PER_WRITE, WrittenVersion,
};
use serde_json::{Map, Value, json};
use url::Url;

use crate::auth::{LangSmithApi, Tenant};
use crate::datasets::Failure;
use crate::datasets::render::{self, Selection};
use crate::datasets::write::{self, Draft, DraftCreate, DraftUpdate, Upload, split_names};
use crate::error::LangSmithError;
use crate::langsmith::runs::request_base;
use crate::state::AppState;

/// The largest body of a legacy write.
pub const MAX_BODY_BYTES: usize = 64 * 1024 * 1024;

/// Reads a JSON body (identity, gzip or zstd) within the read budget.
async fn read_body(
    headers: &HeaderMap,
    body: Body,
    reservation: &mut Reservation,
) -> Result<Value, Failure> {
    let encoding = headers
        .get(header::CONTENT_ENCODING)
        .map(|value| {
            value
                .to_str()
                .map_err(|_| orrery_ingest::IngestError::UnsupportedEncoding)
        })
        .transpose()?;
    let encoding = ContentEncoding::from_header(encoding)?;
    let limits = BodyLimits {
        max_body_bytes: MAX_BODY_BYTES,
        max_decoded_bytes: MAX_BODY_BYTES,
        ..BodyLimits::default()
    };
    let length = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse().ok());
    let raw = read_raw(body.into_data_stream(), length, limits, reservation).await?;
    let held = raw.len();
    let decoded = decode_to_bytes(raw, encoding, limits, reservation, held).await?;
    let values = json_values(&decoded).saturating_mul(JSON_VALUE_BYTES);
    reservation
        .ensure(reservation.reserved().saturating_add(values))
        .await?;
    orrery_ingest::json::parse(&decoded).map_err(|err| Failure::invalid("body", err.to_string()))
}

fn object(value: Value, field: &str) -> Result<Map<String, Value>, Failure> {
    match value {
        Value::Object(map) => Ok(map),
        _ => Err(Failure::invalid(field, "must be a JSON object")),
    }
}

fn uuid_field<T: std::str::FromStr>(
    map: &Map<String, Value>,
    field: &str,
) -> Result<Option<T>, Failure> {
    match map.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => text
            .parse()
            .map(Some)
            .map_err(|_| Failure::invalid(field, "must be a UUID")),
        Some(_) => Err(Failure::invalid(field, "must be a UUID")),
    }
}

/// An object field (`null` and absent are `None`).
fn object_field(map: &Map<String, Value>, field: &str) -> Result<Option<Value>, Failure> {
    match map.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(inner)) => Ok(Some(Value::Object(inner.clone()))),
        Some(_) => Err(Failure::invalid(field, "must be a JSON object")),
    }
}

/// The create of one legacy example body, and its dataset.
fn create_of(map: &Map<String, Value>) -> Result<(DatasetId, DraftCreate), Failure> {
    let dataset: DatasetId = uuid_field(map, "dataset_id")?
        .ok_or_else(|| Failure::invalid("dataset_id", "is required"))?;
    let id = uuid_field(map, "id")?.unwrap_or_else(ExampleId::new_v7);
    let mut draft = DraftCreate::new(id);
    draft.created_at = match map.get("created_at") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(
            orrery_core::dataset::parse_time(text)
                .ok_or_else(|| Failure::invalid("created_at", "must be an RFC 3339 timestamp"))?,
        ),
        Some(_) => {
            return Err(Failure::invalid(
                "created_at",
                "must be an RFC 3339 timestamp",
            ));
        }
    };
    draft.inputs = object_field(map, "inputs")?;
    draft.outputs = object_field(map, "outputs")?;
    draft.metadata = match object_field(map, "metadata")? {
        Some(Value::Object(metadata)) => metadata,
        _ => Map::new(),
    };
    draft.split = split_names("split", map.get("split"))?;
    draft.source_run_id = uuid_field::<RunId>(map, "source_run_id")?;
    draft.use_source_run_io = match map.get("use_source_run_io") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(_) => return Err(Failure::invalid("use_source_run_io", "must be a boolean")),
    };
    draft.source_attachments = split_names(
        "use_source_run_attachments",
        map.get("use_source_run_attachments"),
    )?
    .unwrap_or_default();
    Ok((dataset, draft))
}

/// The update of one legacy example body (`null` fields are ignored),
/// and the dataset it names, if any.
fn update_of(
    id: ExampleId,
    map: &Map<String, Value>,
) -> Result<(Option<DatasetId>, DraftUpdate), Failure> {
    let mut draft = DraftUpdate::new(id);
    draft.inputs = object_field(map, "inputs")?;
    draft.outputs = object_field(map, "outputs")?.map_or(Patch::Unchanged, Patch::Set);
    draft.metadata = match object_field(map, "metadata")? {
        Some(Value::Object(metadata)) => Some(metadata),
        _ => None,
    };
    draft.split = split_names("split", map.get("split"))?;
    draft.kept = match map.get("attachments_operations") {
        None | Some(Value::Null) => None,
        Some(operations) => Some(crate::datasets::multipart::kept_attachments(
            operations.clone(),
        )?),
    };
    Ok((uuid_field(map, "dataset_id")?, draft))
}

/// The examples `ids` of `dataset_id` at `version`, in the order of `ids`.
async fn read_back(
    state: &AppState,
    scope: &WorkspaceScope,
    written: &WrittenVersion,
    base: Option<&Url>,
    reservation: &mut Reservation,
) -> Result<Vec<Value>, Failure> {
    let mut by_id: BTreeMap<ExampleId, Value> = BTreeMap::new();
    for ids in written.example_ids.chunks(MAX_EXAMPLE_LOOKUP) {
        let page = state
            .meta()
            .examples()
            .list(
                scope,
                written.dataset_id,
                (written.version, false),
                &ExampleFilter {
                    ids: Some(ids.to_vec()),
                    ..ExampleFilter::default()
                },
                ExamplePaging::Offset {
                    offset: 0,
                    limit: u32::try_from(ids.len()).unwrap_or(u32::MAX),
                },
            )
            .await?;
        let loaded =
            render::load(state, scope, page.items, render::Values::BOTH, reservation).await?;
        for loaded in &loaded {
            by_id.insert(
                loaded.example.id,
                render::langsmith_example(state, scope, loaded, base, &Selection::all()),
            );
        }
    }
    Ok(written
        .example_ids
        .iter()
        .filter_map(|id| by_id.remove(id))
        .collect())
}

/// One write of `drafts` to `dataset`.
async fn write_one(
    state: &AppState,
    scope: WorkspaceScope,
    dataset: DatasetId,
    drafts: Vec<Draft>,
    reservation: &mut Reservation,
) -> Result<WrittenVersion, Failure> {
    let written = write::commit(
        state,
        Upload::new(scope),
        vec![(dataset, drafts)],
        reservation,
    )
    .await?;
    written
        .into_iter()
        .next()
        .ok_or_else(|| Failure::new(ErrorCode::Internal, "internal error"))
}

/// The one dataset all of `datasets` name.
fn one_dataset(datasets: impl IntoIterator<Item = DatasetId>) -> Result<DatasetId, Failure> {
    let mut datasets = datasets.into_iter();
    let first = datasets
        .next()
        .ok_or_else(|| Failure::invalid("body", "names no example"))?;
    if datasets.any(|other| other != first) {
        return Err(Failure::invalid(
            "dataset_id",
            "every example of a request must belong to one dataset",
        ));
    }
    Ok(first)
}

/// `POST /examples`: one example; answers it.
pub async fn create(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, LangSmithError> {
    let scope = *tenant.scope();
    let mut reservation = state.read_budget().reservation();
    let result = async {
        let body = object(read_body(&headers, body, &mut reservation).await?, "body")?;
        let (dataset, draft) = create_of(&body)?;
        let written = write_one(
            &state,
            scope,
            dataset,
            vec![Draft::Create(draft)],
            &mut reservation,
        )
        .await?;
        let base = request_base(&headers, &uri);
        read_back(&state, &scope, &written, base.as_ref(), &mut reservation).await
    };
    let mut examples = result.await.map_err(Failure::langsmith)?;
    Ok(Json(examples.pop().unwrap_or(Value::Null)).into_response())
}

/// `POST /examples/bulk`: examples of one dataset; answers them.
pub async fn create_bulk(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, LangSmithError> {
    let scope = *tenant.scope();
    let mut reservation = state.read_budget().reservation();
    let result = async {
        let Value::Array(items) = read_body(&headers, body, &mut reservation).await? else {
            return Err(Failure::invalid("body", "must be a JSON array"));
        };
        if items.len() > MAX_EXAMPLES_PER_WRITE {
            return Err(Failure::new(
                ErrorCode::PayloadTooLarge,
                format!("a request creates at most {MAX_EXAMPLES_PER_WRITE} examples"),
            ));
        }
        let mut datasets = Vec::with_capacity(items.len());
        let mut drafts = Vec::with_capacity(items.len());
        for item in items {
            let (dataset, draft) = create_of(&object(item, "body")?)?;
            datasets.push(dataset);
            drafts.push(Draft::Create(draft));
        }
        let dataset = one_dataset(datasets)?;
        let written = write_one(&state, scope, dataset, drafts, &mut reservation).await?;
        let base = request_base(&headers, &uri);
        read_back(&state, &scope, &written, base.as_ref(), &mut reservation).await
    };
    let examples = result.await.map_err(Failure::langsmith)?;
    Ok(Json(Value::Array(examples)).into_response())
}

/// The updates of `items` (`(id, body)`), checked to belong to one
/// dataset, which they may name but not change.
async fn updates(
    state: &AppState,
    scope: &WorkspaceScope,
    items: Vec<(ExampleId, Map<String, Value>)>,
) -> Result<(DatasetId, Vec<Draft>), Failure> {
    let ids: Vec<ExampleId> = items.iter().map(|(id, _)| *id).collect();
    let mut owners = std::collections::HashMap::new();
    for chunk in ids.chunks(MAX_EXAMPLE_LOOKUP) {
        owners.extend(state.meta().examples().datasets_of(scope, chunk).await?);
    }
    let mut datasets = Vec::with_capacity(items.len());
    let mut drafts = Vec::with_capacity(items.len());
    for (id, map) in items {
        let owner = *owners
            .get(&id)
            .ok_or_else(|| Failure::new(ErrorCode::NotFound, format!("example {id} not found")))?;
        let (named, draft) = update_of(id, &map)?;
        if named.is_some_and(|named| named != owner) {
            return Err(Failure::new(
                ErrorCode::Conflict,
                format!("example {id} belongs to another dataset (examples do not move)"),
            ));
        }
        datasets.push(owner);
        drafts.push(Draft::Update(draft));
    }
    Ok((one_dataset(datasets)?, drafts))
}

/// `PATCH /examples/{example_id}`: answers the updated example.
pub async fn update(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    Path(id): Path<String>,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, LangSmithError> {
    let id: ExampleId = id
        .parse()
        .map_err(|_| crate::langsmith::request::invalid("example_id", "must be a UUID"))?;
    let scope = *tenant.scope();
    let mut reservation = state.read_budget().reservation();
    let result = async {
        let body = object(read_body(&headers, body, &mut reservation).await?, "body")?;
        let (dataset, drafts) = updates(&state, &scope, vec![(id, body)]).await?;
        let written = write_one(&state, scope, dataset, drafts, &mut reservation).await?;
        let base = request_base(&headers, &uri);
        read_back(&state, &scope, &written, base.as_ref(), &mut reservation).await
    };
    let mut examples = result.await.map_err(Failure::langsmith)?;
    Ok(Json(examples.pop().unwrap_or(Value::Null)).into_response())
}

/// `PATCH /examples/bulk`: answers `{example_ids, count, as_of, message}`.
pub async fn update_bulk(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, LangSmithError> {
    let scope = *tenant.scope();
    let mut reservation = state.read_budget().reservation();
    let result = async {
        let Value::Array(items) = read_body(&headers, body, &mut reservation).await? else {
            return Err(Failure::invalid("body", "must be a JSON array"));
        };
        if items.len() > MAX_EXAMPLES_PER_WRITE {
            return Err(Failure::new(
                ErrorCode::PayloadTooLarge,
                format!("a request updates at most {MAX_EXAMPLES_PER_WRITE} examples"),
            ));
        }
        let items = items
            .into_iter()
            .map(|item| {
                let map = object(item, "body")?;
                let id = uuid_field::<ExampleId>(&map, "id")?
                    .ok_or_else(|| Failure::invalid("id", "is required"))?;
                Ok((id, map))
            })
            .collect::<Result<Vec<_>, Failure>>()?;
        let (dataset, drafts) = updates(&state, &scope, items).await?;
        write_one(&state, scope, dataset, drafts, &mut reservation).await
    };
    let written = result.await.map_err(Failure::langsmith)?;
    let count = written.example_ids.len();
    Ok(Json(json!({
        "message": format!("{count} examples updated"),
        "example_ids": written.example_ids,
        "count": count,
        "as_of": written.created_at,
    }))
    .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(value: &Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    #[test]
    fn an_update_keeps_the_metadata_it_names() {
        let id = ExampleId::new_v7();
        let (_, update) = update_of(id, &map(&json!({"metadata": {"m": 1}}))).unwrap();
        assert_eq!(update.metadata, Some(map(&json!({"m": 1}))));
        let (_, update) = update_of(id, &map(&json!({}))).unwrap();
        assert_eq!(update.metadata, None);
    }

    #[test]
    fn python_bodies_become_drafts() {
        let dataset = DatasetId::new_v7();
        let id = ExampleId::new_v7();
        // create_example's body (dump_model by alias, None dropped).
        let (named, create) = create_of(&map(&json!({
            "id": id.to_string(), "created_at": "2026-10-28T10:00:00.123456+00:00",
            "inputs": {"q": 1}, "outputs": {"a": 2}, "metadata": {"m": 1}, "split": "train",
            "use_source_run_io": false, "dataset_id": dataset.to_string(),
        })))
        .unwrap();
        assert_eq!(named, dataset);
        assert_eq!(create.id, id);
        assert_eq!(create.outputs, Some(json!({"a": 2})));
        assert_eq!(create.split, Some(vec!["train".to_owned()]));
        assert!(create_of(&map(&json!({"inputs": {}}))).is_err());
        assert!(create_of(&map(&json!({"dataset_id": "x"}))).is_err());

        let (named, update) = update_of(
            id,
            &map(
                &json!({"id": id.to_string(), "outputs": null, "inputs": {"q": 2},
                         "attachments_operations": {"retain": ["a"], "rename": {}}}),
            ),
        )
        .unwrap();
        assert_eq!(named, None);
        assert_eq!(update.outputs, Patch::Unchanged);
        assert_eq!(update.inputs, Some(json!({"q": 2})));
        assert_eq!(update.kept.unwrap().retain, ["a"]);
    }

    #[test]
    fn a_request_names_one_dataset() {
        let (a, b) = (DatasetId::new_v7(), DatasetId::new_v7());
        assert_eq!(one_dataset([a, a]).unwrap(), a);
        assert!(one_dataset([a, b]).is_err());
        assert!(one_dataset([]).is_err());
    }
}
