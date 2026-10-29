//! Reading stored examples back for either API.
//!
//! Inputs and outputs are canonical JSON text in Postgres or, over
//! 64 KiB, in the blob store. A read reserves what the values of a page
//! will take (the text and the JSON it becomes) from the process-wide
//! read budget before it fetches and parses them, so concurrent reads of
//! large examples cannot exhaust the process; no room within a few
//! seconds is a 429.

use futures_util::StreamExt as _;
use orrery_core::ids::WorkspaceScope;
use orrery_ingest::budget::Reservation;
use orrery_meta::{Example, ExampleValue};
use serde_json::{Map, Value, json};
use url::Url;

use crate::attachments::signed_attachment_url;
use crate::datasets::Failure;
use crate::datasets::write::SPLIT_METADATA_KEY;
use crate::state::AppState;

/// What a value takes in memory per byte of its text, parsed.
const EXPANSION: u64 = 3;
/// Offloaded values fetched at once.
const FETCH_CONCURRENCY: usize = 8;

/// Which values a read loads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Values {
    /// Load the inputs.
    pub inputs: bool,
    /// Load the outputs.
    pub outputs: bool,
}

impl Values {
    /// Inputs and outputs.
    pub const BOTH: Self = Self {
        inputs: true,
        outputs: true,
    };
}

/// What an attachment's entry in `attachment_urls` takes, at most (its
/// name, a signed URL and the content type).
const ATTACHMENT_URL_BYTES: u64 = 8 * 1024;

/// An example with its values loaded.
#[derive(Clone, Debug, PartialEq)]
pub struct Loaded {
    /// The stored example.
    pub example: Example,
    /// Its inputs, when loaded.
    pub inputs: Option<Value>,
    /// Its outputs, when loaded and present.
    pub outputs: Option<Value>,
}

fn size(value: &ExampleValue) -> u64 {
    match value {
        ExampleValue::Inline(text) => u64::try_from(text.len()).unwrap_or(u64::MAX),
        ExampleValue::Offloaded(pointer) => pointer.size_bytes(),
    }
}

/// The JSON of a stored value, fetching an offloaded one.
async fn value_of(
    state: &AppState,
    scope: &WorkspaceScope,
    value: &ExampleValue,
) -> Result<Value, Failure> {
    let text = match value {
        ExampleValue::Inline(text) => std::borrow::Cow::Borrowed(text.as_str()),
        ExampleValue::Offloaded(pointer) => {
            std::borrow::Cow::Owned(state.blob().fetch_payload(scope, pointer).await?)
        }
    };
    orrery_core::json::parse(&text).map_err(|err| {
        tracing::error!(error = %err, "a stored example value is not JSON");
        Failure::new(orrery_core::error::ErrorCode::Internal, "internal error")
    })
}

/// Loads the `values` of `examples`, reserving their memory in
/// `reservation` first.
pub async fn load(
    state: &AppState,
    scope: &WorkspaceScope,
    examples: Vec<Example>,
    values: Values,
    reservation: &mut Reservation,
) -> Result<Vec<Loaded>, Failure> {
    let bytes: u64 = examples
        .iter()
        .map(|example| {
            let inputs = if values.inputs {
                size(&example.inputs)
            } else {
                0
            };
            let outputs = match (&example.outputs, values.outputs) {
                (Some(outputs), true) => size(outputs),
                _ => 0,
            };
            // Its attachments' signed URLs, when they are returned.
            let urls = u64::try_from(example.attachments.len())
                .unwrap_or(u64::MAX)
                .saturating_mul(ATTACHMENT_URL_BYTES);
            inputs.saturating_add(outputs).saturating_add(urls)
        })
        .fold(0_u64, u64::saturating_add);
    state
        .reserve_read(reservation, bytes.saturating_mul(EXPANSION))
        .await
        .ok_or_else(Failure::busy)?;
    let loaded: Vec<Result<Loaded, Failure>> = futures_util::stream::iter(examples)
        .map(|example| async move {
            let inputs = if values.inputs {
                Some(value_of(state, scope, &example.inputs).await?)
            } else {
                None
            };
            let outputs = match (&example.outputs, values.outputs) {
                (Some(outputs), true) => Some(value_of(state, scope, outputs).await?),
                _ => None,
            };
            Ok(Loaded {
                example,
                inputs,
                outputs,
            })
        })
        .buffered(FETCH_CONCURRENCY)
        .collect()
        .await;
    loaded.into_iter().collect()
}

/// LangSmith's `attachment_urls`: `{"attachment.<name>": {presigned_url,
/// mime_type}}`, absolute self-authorizing URLs
/// (`docs/contracts/langsmith-compat.md` section 7.3); empty in a process
/// without a URL signing key or a base URL.
pub fn attachment_urls(
    state: &AppState,
    scope: &WorkspaceScope,
    example: &Example,
    base: Option<&Url>,
) -> Value {
    let mut urls = Map::new();
    if let Some(base) = state.public_url().or(base) {
        for attachment in &example.attachments {
            if let Some(url) = signed_attachment_url(
                state,
                base,
                scope,
                &attachment.blob_key,
                &attachment.content_type,
            ) {
                urls.insert(
                    format!("attachment.{}", attachment.name),
                    json!({"presigned_url": url, "mime_type": attachment.content_type}),
                );
            }
        }
    }
    Value::Object(urls)
}

/// The fields of a LangSmith `Example` a read returns besides `id`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selection {
    fields: Vec<String>,
}

/// The fields LangSmith returns when a list selects none.
pub const DEFAULT_FIELDS: [&str; 7] = [
    "created_at",
    "modified_at",
    "dataset_id",
    "source_run_id",
    "metadata",
    "inputs",
    "outputs",
];

/// Every field of a LangSmith `Example` (`name` is accepted and never
/// returned: orrery's examples have no names).
pub const KNOWN_FIELDS: [&str; 10] = [
    "id",
    "created_at",
    "modified_at",
    "name",
    "dataset_id",
    "source_run_id",
    "metadata",
    "inputs",
    "outputs",
    "attachment_urls",
];

impl Selection {
    /// Every field, `attachment_urls` included (`GET /examples/{id}`).
    pub fn all() -> Self {
        Self {
            fields: KNOWN_FIELDS.iter().map(|f| (*f).to_owned()).collect(),
        }
    }

    /// The fields of a list: `select` added to the defaults, or only
    /// `select` with `exclude_default_fields`.
    pub fn of(select: &[String], exclude_defaults: bool) -> Result<Self, Failure> {
        if select.iter().any(|f| !KNOWN_FIELDS.contains(&f.as_str())) {
            return Err(Failure::invalid(
                "select",
                format!(
                    "names a field an example does not have (fields: {})",
                    KNOWN_FIELDS.join(", ")
                ),
            ));
        }
        let mut fields: Vec<String> = if exclude_defaults {
            Vec::new()
        } else {
            DEFAULT_FIELDS.iter().map(|f| (*f).to_owned()).collect()
        };
        for field in select {
            if !fields.contains(field) {
                fields.push(field.clone());
            }
        }
        Ok(Self { fields })
    }

    /// Whether the read returns `field`.
    pub fn wants(&self, field: &str) -> bool {
        field == "id" || self.fields.iter().any(|f| f == field)
    }

    /// The values the read needs loaded.
    pub fn values(&self) -> Values {
        Values {
            inputs: self.wants("inputs"),
            outputs: self.wants("outputs"),
        }
    }
}

/// An example's metadata with its splits under `dataset_split`.
fn metadata_with_splits(example: &Example) -> Value {
    let mut metadata = example.metadata.clone();
    metadata.insert(SPLIT_METADATA_KEY.to_owned(), json!(example.splits));
    Value::Object(metadata)
}

/// A LangSmith `Example` with the selected fields.
pub fn langsmith_example(
    state: &AppState,
    scope: &WorkspaceScope,
    loaded: &Loaded,
    base: Option<&Url>,
    selection: &Selection,
) -> Value {
    let example = &loaded.example;
    let mut out = Map::new();
    let mut put = |field: &str, value: Value| {
        if selection.wants(field) {
            out.insert(field.to_owned(), value);
        }
    };
    put("id", json!(example.id));
    put("dataset_id", json!(example.dataset_id));
    put("inputs", loaded.inputs.clone().unwrap_or_else(|| json!({})));
    put("outputs", loaded.outputs.clone().unwrap_or(Value::Null));
    put("metadata", metadata_with_splits(example));
    put("created_at", json!(example.created_at));
    put("modified_at", json!(example.modified_at));
    put("source_run_id", json!(example.source_run_id));
    if selection.wants("attachment_urls") {
        put(
            "attachment_urls",
            attachment_urls(state, scope, example, base),
        );
    }
    Value::Object(out)
}

/// The orrery API's `Example`.
pub fn api_example(loaded: &Loaded) -> Value {
    let example = &loaded.example;
    let attachments: Vec<Value> = example
        .attachments
        .iter()
        .map(|attachment| {
            json!({
                "name": attachment.name,
                "content_type": attachment.content_type,
                "size_bytes": attachment.size_bytes,
                "blake3": attachment.blake3,
            })
        })
        .collect();
    let mut value = json!({
        "id": example.id,
        "dataset_id": example.dataset_id,
        "metadata": example.metadata,
        "splits": example.splits,
        "source_run_id": example.source_run_id,
        "attachments": attachments,
        "version": example.version,
        "created_at": example.created_at,
        "modified_at": example.modified_at,
    });
    if let Some(fields) = value.as_object_mut() {
        fields.insert(
            "inputs".into(),
            loaded.inputs.clone().unwrap_or_else(|| json!({})),
        );
        fields.insert(
            "outputs".into(),
            loaded.outputs.clone().unwrap_or(Value::Null),
        );
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selections_default_like_langsmith() {
        let defaults = Selection::of(&[], false).unwrap();
        assert!(defaults.wants("id"));
        assert!(defaults.wants("inputs"));
        assert!(!defaults.wants("attachment_urls"));
        let attached = Selection::of(&["attachment_urls".to_owned()], false).unwrap();
        assert!(attached.wants("attachment_urls") && attached.wants("metadata"));
        let only = Selection::of(&["outputs".to_owned()], true).unwrap();
        assert!(only.wants("id") && only.wants("outputs"));
        assert!(!only.wants("inputs"));
        assert_eq!(
            only.values(),
            Values {
                inputs: false,
                outputs: true
            }
        );
        assert!(Selection::of(&["secret".to_owned()], false).is_err());
        assert!(Selection::all().wants("attachment_urls"));
    }
}
