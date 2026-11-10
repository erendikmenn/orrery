//! Runs in the LangSmith `Run` shape (`docs/contracts/langsmith-compat.md`
//! section 9): `GET /langsmith/runs/{run_id}`, and the rows of
//! `POST /langsmith/runs/query` ([`crate::langsmith::query`]).
//!
//! Payloads are returned in full (offloaded ones fetched from the blob
//! store), attachments as absolute, self-authorizing `s3_urls`
//! (section 7.3). The SDK validates every run with pydantic, so the
//! fields it requires are never `null`: a run whose create has not
//! arrived reads with `name` `""` and `run_type` `"chain"`, `inputs` is
//! an object, and a run that stores no `dotted_order` (an OTLP run, a
//! manual child of an unknown parent) gets one derived from its trace.

use std::collections::HashSet;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Uri, header};
use axum::response::{IntoResponse as _, Response};
use orrery_core::dotted_order::DottedOrder;
use orrery_core::error::{ErrorCode, HasErrorCode as _};
use orrery_core::ids::{RunId, WorkspaceScope};
use orrery_core::run::{Payload, PayloadField, RunDetail, RunSummary};
use orrery_core::time::Timestamp;
use orrery_core::usage::{CountPolicy, Usd};
use serde_json::{Map, Value, json};
use url::Url;

use crate::attachments::signed_attachment_url;
use crate::auth::{LangSmithApi, Tenant};
use crate::error::LangSmithError;
use crate::state::AppState;

/// The fields every `Run` carries, whatever was selected: pydantic
/// requires them (`dotted_order` defaults to `""`, but the SDK reads it).
const REQUIRED: [&str; 6] = [
    "id",
    "name",
    "run_type",
    "start_time",
    "trace_id",
    "dotted_order",
];

/// The `Run` fields read from the full run state rather than the list
/// state: payloads, attachments and usage details.
const DETAIL_FIELDS: [&str; 11] = [
    "inputs",
    "outputs",
    "error",
    "events",
    "extra",
    "serialized",
    "s3_urls",
    "prompt_token_details",
    "completion_token_details",
    "prompt_cost_details",
    "completion_cost_details",
];

/// Which `Run` fields a response carries: the `select` of a runs query,
/// or every field.
#[derive(Clone, Debug, Default)]
pub struct Selection(Option<HashSet<String>>);

impl Selection {
    /// Every field.
    pub const fn all() -> Self {
        Self(None)
    }

    /// The fields of `select` (plus the required ones).
    pub fn of(select: &[String]) -> Self {
        Self(Some(select.iter().cloned().collect()))
    }

    /// Whether the response carries `field`.
    pub fn wants(&self, field: &str) -> bool {
        REQUIRED.contains(&field) || self.0.as_ref().is_none_or(|set| set.contains(field))
    }

    /// Whether a field needs the full run state.
    pub fn needs_detail(&self) -> bool {
        DETAIL_FIELDS.iter().any(|field| self.wants(field))
    }

    /// The selected payload fields.
    pub fn payloads(&self) -> impl Iterator<Item = PayloadField> + '_ {
        PayloadField::ALL
            .into_iter()
            .filter(|field| self.wants(field.as_str()))
    }
}

/// The scheme and host the request reached, for attachment URLs when
/// `ORRERY_PUBLIC_URL` is not set: the `Host` header, else the request
/// target's authority (HTTP/2 sends `:authority`, which hyper keeps in
/// the URI instead of a `Host` header). Only the request target supplies
/// the scheme; deployments behind TLS proxies configure `ORRERY_PUBLIC_URL`.
pub fn request_base(headers: &HeaderMap, uri: &Uri) -> Option<Url> {
    let host = match headers.get(header::HOST) {
        Some(value) => value.to_str().ok()?,
        None => uri.authority()?.as_str(),
    };
    let scheme = if uri.scheme_str() == Some("https") {
        "https"
    } else {
        "http"
    };
    Url::parse(&format!("{scheme}://{host}"))
        .ok()
        .filter(|url| {
            url.path() == "/"
                && url.query().is_none()
                && url.username().is_empty()
                && url.password().is_none()
        })
}

/// The payload of `field` in `detail`.
pub fn payload_of(detail: &RunDetail, field: PayloadField) -> Option<&Payload> {
    match field {
        PayloadField::Inputs => detail.inputs.as_ref(),
        PayloadField::Outputs => detail.outputs.as_ref(),
        PayloadField::Error => detail.error.as_ref(),
        PayloadField::Events => detail.events.as_ref(),
        PayloadField::Extra => detail.extra.as_ref(),
        PayloadField::Serialized => detail.serialized.as_ref(),
    }
}

/// The JSON value of a stored payload, fetching an offloaded one.
async fn payload_value(
    state: &AppState,
    scope: &WorkspaceScope,
    payload: Option<&Payload>,
) -> Result<Option<Value>, LangSmithError> {
    let Some(payload) = payload else {
        return Ok(None);
    };
    let text = match &payload.pointer {
        None => std::borrow::Cow::Borrowed(payload.text.as_str()),
        Some(pointer) => {
            let full = state
                .blob()
                .fetch_payload(scope, pointer)
                .await
                .map_err(|err| {
                    tracing::warn!(error = %err, "reading an offloaded payload failed");
                    LangSmithError::new(err.error_code(), "reading an offloaded payload failed")
                })?;
            std::borrow::Cow::Owned(full)
        }
    };
    // Stored payloads are canonical JSON (nested up to the depth ingest
    // accepts); anything else is returned as the text it is.
    Ok(Some(
        orrery_core::json::parse(&text).unwrap_or_else(|_| Value::String(text.into_owned())),
    ))
}

/// The run's `dotted_order`: stored, else derived from its trace's tree,
/// else `""`.
pub(crate) async fn dotted_order(
    state: &AppState,
    scope: &WorkspaceScope,
    summary: &RunSummary,
) -> Result<String, LangSmithError> {
    if let Some(stored) = &summary.dotted_order {
        return Ok(stored.clone());
    }
    let tree = state
        .storage()
        .get_trace(scope, summary.trace_id)
        .await
        .map_err(|err| LangSmithError::new(err.error_code(), "reading the run's trace failed"))?;
    Ok(tree
        .and_then(|tree| {
            tree.runs
                .into_iter()
                .find(|run| run.id == summary.id && !run.placeholder)
                .map(|run| run.dotted_order)
        })
        .unwrap_or_default())
}

/// The integer entries of a usage details object (`input_token_details`).
/// Stored tokens keep the producer's spelling, so a count such as `3.0` or
/// `1E+003` is read as the integer it is.
fn token_details(details: Option<&Value>, key: &str) -> Value {
    let Some(Value::Object(map)) = details.and_then(|d| d.get(key)) else {
        return Value::Null;
    };
    let ints: Map<String, Value> = map
        .iter()
        .filter_map(|(name, value)| {
            let count = CountPolicy::Exact.langsmith(Some(value)).map(Value::from);
            let int = count.or_else(|| value.is_i64().then(|| value.clone()))?;
            Some((name.clone(), int))
        })
        .collect();
    Value::Object(ints)
}

/// The numeric entries of a usage details object (`input_cost_details`).
fn cost_details(details: Option<&Value>, key: &str) -> Value {
    let Some(Value::Object(map)) = details.and_then(|d| d.get(key)) else {
        return Value::Null;
    };
    let numbers: Map<String, Value> = map
        .iter()
        .filter(|(_, value)| value.is_number())
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    Value::Object(numbers)
}

/// `{"attachment.<name>": {presigned_url, mime_type}}`.
fn s3_urls(
    state: &AppState,
    scope: &WorkspaceScope,
    detail: &RunDetail,
    base: Option<&Url>,
) -> Value {
    let mut urls = Map::new();
    let base = state.public_url().or(base);
    if let Some(base) = base {
        for attachment in &detail.attachments {
            let url = signed_attachment_url(
                state,
                base,
                scope,
                &attachment.blob_key,
                &attachment.content_type,
            );
            if let Some(url) = url {
                urls.insert(
                    format!("attachment.{}", attachment.name),
                    json!({"presigned_url": url, "mime_type": attachment.content_type}),
                );
            }
        }
    }
    Value::Object(urls)
}

/// Where a `Run` is read from.
pub struct RunSource<'a> {
    /// The list state (always).
    pub summary: &'a RunSummary,
    /// The full state, when the selection needs it.
    pub detail: Option<&'a RunDetail>,
    /// The stored or derived `dotted_order`.
    pub dotted_order: String,
}

/// The `Run` fields of the list state.
fn list_fields(summary: &RunSummary, dotted: String, put: &mut impl FnMut(&str, Value)) {
    let parent_run_ids: Vec<String> = match DottedOrder::parse(&dotted) {
        Ok(parsed) => parsed
            .ancestors()
            .iter()
            .map(|segment| segment.run_id.to_string())
            .collect(),
        Err(_) => summary
            .parent_run_id
            .iter()
            .map(ToString::to_string)
            .collect(),
    };
    put("id", Value::from(summary.id.to_string()));
    put("name", Value::from(summary.name.as_deref().unwrap_or("")));
    put(
        "run_type",
        Value::from(summary.run_type.as_ref().map_or("chain", |t| t.as_str())),
    );
    put("start_time", Value::from(summary.start_time.to_rfc3339()));
    put(
        "end_time",
        json!(summary.end_time.map(Timestamp::to_rfc3339)),
    );
    put("tags", json!(summary.tags));
    put("trace_id", Value::from(summary.trace_id.to_string()));
    put("dotted_order", Value::from(dotted));
    put(
        "parent_run_id",
        json!(summary.parent_run_id.map(|id| id.to_string())),
    );
    put("parent_run_ids", json!(parent_run_ids));
    put("session_id", Value::from(summary.project_id.to_string()));
    put(
        "reference_example_id",
        json!(summary.reference_example_id.map(|id| id.to_string())),
    );
    put("status", Value::from(summary.status.as_str()));
    put("prompt_tokens", json!(summary.tokens.prompt_tokens));
    put("completion_tokens", json!(summary.tokens.completion_tokens));
    put("total_tokens", json!(summary.tokens.total_tokens));
    let dollars = |usd: Option<Usd>| json!(usd.map(Usd::to_dollars));
    put("prompt_cost", dollars(summary.cost.prompt_cost));
    put("completion_cost", dollars(summary.cost.completion_cost));
    put("total_cost", dollars(summary.cost.total_cost));
    put(
        "first_token_time",
        json!(summary.first_token_time.map(Timestamp::to_rfc3339)),
    );
    put(
        "feedback_stats",
        summary
            .feedback_stats
            .as_ref()
            .and_then(|stats| serde_json::to_value(stats).ok())
            .unwrap_or(Value::Null),
    );
    put("app_path", Value::Null);
}

/// The LangSmith `Run` of a stored run, with the selected fields.
pub async fn run_json(
    state: &AppState,
    scope: &WorkspaceScope,
    source: RunSource<'_>,
    base: Option<&Url>,
    selection: &Selection,
) -> Result<Value, LangSmithError> {
    let mut run = Map::new();
    let mut put = |field: &str, value: Value| {
        if selection.wants(field) {
            run.insert(field.to_owned(), value);
        }
    };
    list_fields(source.summary, source.dotted_order, &mut put);
    let Some(detail) = source.detail else {
        put("inputs", json!({}));
        return Ok(Value::Object(run));
    };
    for field in selection.payloads() {
        let value = payload_value(state, scope, payload_of(detail, field)).await?;
        let value = match field {
            PayloadField::Inputs => value.filter(Value::is_object).unwrap_or_else(|| json!({})),
            _ => value.unwrap_or(Value::Null),
        };
        put(field.as_str(), value);
    }
    let usage: Option<Value> = detail
        .usage_details
        .as_deref()
        .and_then(|text| orrery_core::json::parse(text).ok());
    for (field, key) in [
        ("prompt_token_details", "input_token_details"),
        ("completion_token_details", "output_token_details"),
    ] {
        put(field, token_details(usage.as_ref(), key));
    }
    for (field, key) in [
        ("prompt_cost_details", "input_cost_details"),
        ("completion_cost_details", "output_cost_details"),
    ] {
        put(field, cost_details(usage.as_ref(), key));
    }
    put("s3_urls", s3_urls(state, scope, detail, base));
    Ok(Value::Object(run))
}

/// `GET /langsmith/runs/{run_id}`.
pub async fn read_run(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    Path(run_id): Path<String>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let Ok(run_id) = run_id.parse::<RunId>() else {
        return LangSmithError::new(ErrorCode::Unprocessable, "run_id must be a UUID")
            .into_response();
    };
    let scope = *tenant.scope();
    let detail = match state.storage().get_run(&scope, run_id, None).await {
        Ok(Some(detail)) => detail,
        Ok(None) => {
            return LangSmithError::new(ErrorCode::NotFound, "run not found").into_response();
        }
        Err(err) => {
            tracing::warn!(error = %err, "reading a run failed");
            return LangSmithError::new(err.error_code(), "reading the run failed").into_response();
        }
    };
    let base = request_base(&headers, &uri);
    // The run's offloaded payloads, fetched and parsed: reserved first.
    let offloaded: u64 = PayloadField::ALL
        .into_iter()
        .filter_map(|field| payload_of(&detail, field))
        .filter_map(|payload| payload.pointer.as_ref())
        .map(orrery_core::run::BlobPointer::size_bytes)
        .sum();
    let mut reservation = state.read_budget().reservation();
    if state
        .reserve_read(
            &mut reservation,
            offloaded.saturating_mul(crate::langsmith::query::PAYLOAD_EXPANSION),
        )
        .await
        .is_none()
    {
        return crate::langsmith::query::read_busy().into_response();
    }
    let run = async {
        let dotted = dotted_order(&state, &scope, &detail.summary).await?;
        let source = RunSource {
            summary: &detail.summary,
            detail: Some(&detail),
            dotted_order: dotted,
        };
        run_json(&state, &scope, source, base.as_ref(), &Selection::all()).await
    };
    match run.await {
        Ok(run) => Json(run).into_response(),
        Err(error) => error.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    #[test]
    fn token_details_keep_integers_of_either_sign() {
        let details = json!({"input": {"a": 1, "b": -2, "c": 1.5, "d": "x"}});
        assert_eq!(
            token_details(Some(&details), "input"),
            json!({"a": 1, "b": -2})
        );
    }

    #[test]
    fn the_request_base_is_the_host_reached() {
        let origin_form = Uri::from_static("/langsmith/runs/x");
        let mut headers = HeaderMap::new();
        assert_eq!(request_base(&headers, &origin_form), None);
        headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:8484"));
        assert_eq!(
            request_base(&headers, &origin_form).unwrap().as_str(),
            "http://127.0.0.1:8484/"
        );
        headers.insert("x-forwarded-proto", HeaderValue::from_static("https"));
        assert_eq!(
            request_base(&headers, &origin_form).unwrap().as_str(),
            "http://127.0.0.1:8484/"
        );
        headers.insert(header::HOST, HeaderValue::from_static("evil/path?x"));
        assert_eq!(request_base(&headers, &origin_form), None);
        headers.insert(header::HOST, HeaderValue::from_static("user:pw@host"));
        assert_eq!(request_base(&headers, &origin_form), None);
    }

    #[test]
    fn http2_requests_name_their_host_in_the_authority() {
        // What hyper hands over for an HTTP/2 request: `:scheme` and
        // `:authority` in the URI, no Host header.
        let headers = HeaderMap::new();
        let h2 = Uri::from_static("http://127.0.0.1:8484/langsmith/runs/x");
        assert_eq!(
            request_base(&headers, &h2).unwrap().as_str(),
            "http://127.0.0.1:8484/"
        );
        let tls = Uri::from_static("https://orrery.example/langsmith/runs/x");
        assert_eq!(
            request_base(&headers, &tls).unwrap().as_str(),
            "https://orrery.example/"
        );
        // The Host header wins when both are present.
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("proxy.example"));
        assert_eq!(
            request_base(&headers, &h2).unwrap().as_str(),
            "http://proxy.example/"
        );
    }

    #[test]
    fn details_keep_only_numbers() {
        let usage = json!({
            "input_token_details": {"cache_read": 3, "audio": "n/a", "frac": 0.5},
            "output_cost_details": {"reasoning": 0.25, "x": "y"},
        });
        assert_eq!(
            token_details(Some(&usage), "input_token_details"),
            json!({"cache_read": 3})
        );
        assert_eq!(
            cost_details(Some(&usage), "output_cost_details"),
            json!({"reasoning": 0.25})
        );
        assert_eq!(token_details(None, "input_token_details"), Value::Null);
        assert_eq!(
            token_details(Some(&usage), "output_token_details"),
            Value::Null
        );
    }

    #[test]
    fn selections_keep_the_required_fields() {
        let all = Selection::all();
        assert!(all.wants("outputs") && all.needs_detail());
        assert_eq!(all.payloads().count(), 6);
        let some = Selection::of(&["status".to_owned(), "outputs".to_owned()]);
        assert!(some.wants("id") && some.wants("dotted_order") && some.wants("status"));
        assert!(!some.wants("inputs"));
        assert!(some.needs_detail());
        assert_eq!(some.payloads().collect::<Vec<_>>(), [PayloadField::Outputs]);
        let light = Selection::of(&["status".to_owned(), "total_tokens".to_owned()]);
        assert!(!light.needs_detail());
    }
}
