//! `GET /langsmith/runs/{run_id}` (`docs/contracts/langsmith-compat.md`
//! section 9): one run in the LangSmith `Run` shape.
//!
//! Payloads are returned in full (offloaded ones fetched from the blob
//! store), attachments as absolute, self-authorizing `s3_urls`
//! (section 7.3). The SDK validates every run with pydantic, so the
//! fields it requires are never `null`: a run whose create has not
//! arrived reads with `name` `""` and `run_type` `"chain"`, `inputs` is
//! an object, and a run that stores no `dotted_order` (an OTLP run, a
//! manual child of an unknown parent) gets one derived from its trace.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, header};
use axum::response::{IntoResponse as _, Response};
use orrery_core::dotted_order::DottedOrder;
use orrery_core::error::{ErrorCode, HasErrorCode as _};
use orrery_core::ids::{RunId, WorkspaceScope};
use orrery_core::run::{Payload, RunDetail};
use orrery_core::time::Timestamp;
use orrery_core::usage::Usd;
use serde_json::{Map, Value, json};
use url::Url;

use crate::attachments::signed_attachment_url;
use crate::auth::{LangSmithApi, Tenant};
use crate::error::LangSmithError;
use crate::state::AppState;

/// A failure while reading a run, already in the LangSmith error shape.
struct ReadError(Response);

impl ReadError {
    fn new(code: ErrorCode, detail: &str) -> Self {
        Self(LangSmithError::new(code, detail).into_response())
    }
}

/// The scheme and host the request reached, for attachment URLs when
/// `ORRERY_PUBLIC_URL` is not set.
fn request_base(headers: &HeaderMap) -> Option<Url> {
    let host = headers.get(header::HOST)?.to_str().ok()?;
    let scheme = match headers
        .get("x-forwarded-proto")
        .and_then(|value| value.to_str().ok())
    {
        Some("https") => "https",
        _ => "http",
    };
    Url::parse(&format!("{scheme}://{host}"))
        .ok()
        .filter(|url| url.path() == "/" && url.query().is_none())
}

/// The JSON value of a stored payload, fetching an offloaded one.
async fn payload_value(
    state: &AppState,
    scope: &WorkspaceScope,
    payload: Option<&Payload>,
) -> Result<Option<Value>, ReadError> {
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
                    ReadError::new(err.error_code(), "reading an offloaded payload failed")
                })?;
            std::borrow::Cow::Owned(full)
        }
    };
    // Stored payloads are canonical JSON; anything else is returned as
    // the text it is.
    Ok(Some(
        serde_json::from_str(&text).unwrap_or_else(|_| Value::String(text.into_owned())),
    ))
}

/// The run's `dotted_order`: stored, else derived from its trace's tree,
/// else `""`.
async fn dotted_order(
    state: &AppState,
    scope: &WorkspaceScope,
    detail: &RunDetail,
) -> Result<String, ReadError> {
    if let Some(stored) = &detail.summary.dotted_order {
        return Ok(stored.clone());
    }
    let tree = state
        .storage()
        .get_trace(scope, detail.summary.trace_id)
        .await
        .map_err(|err| ReadError::new(err.error_code(), "reading the run's trace failed"))?;
    Ok(tree
        .and_then(|tree| {
            tree.runs
                .into_iter()
                .find(|run| run.id == detail.summary.id && !run.placeholder)
                .map(|run| run.dotted_order)
        })
        .unwrap_or_default())
}

/// The integer entries of a usage details object (`input_token_details`).
fn token_details(details: Option<&Value>, key: &str) -> Value {
    let Some(Value::Object(map)) = details.and_then(|d| d.get(key)) else {
        return Value::Null;
    };
    let ints: Map<String, Value> = map
        .iter()
        .filter(|(_, value)| value.is_u64() || value.is_i64())
        .map(|(name, value)| (name.clone(), value.clone()))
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

/// The LangSmith `Run` of a stored run.
async fn langsmith_run(
    state: &AppState,
    scope: &WorkspaceScope,
    detail: &RunDetail,
    base: Option<&Url>,
) -> Result<Value, ReadError> {
    let summary = &detail.summary;
    let dotted = dotted_order(state, scope, detail).await?;
    let parent_run_ids: Vec<String> = match DottedOrder::parse(&dotted) {
        Ok(parsed) => parsed.segments()[..parsed.segments().len() - 1]
            .iter()
            .map(|segment| segment.run_id.to_string())
            .collect(),
        Err(_) => summary
            .parent_run_id
            .iter()
            .map(ToString::to_string)
            .collect(),
    };
    let inputs = payload_value(state, scope, detail.inputs.as_ref())
        .await?
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    let usage: Option<Value> = detail
        .usage_details
        .as_deref()
        .and_then(|text| serde_json::from_str(text).ok());
    let feedback_stats = summary
        .feedback_stats
        .as_ref()
        .and_then(|stats| serde_json::to_value(stats).ok())
        .unwrap_or(Value::Null);
    Ok(json!({
        "id": summary.id.to_string(),
        "name": summary.name.as_deref().unwrap_or(""),
        "run_type": summary.run_type.as_ref().map_or("chain", |t| t.as_str()),
        "start_time": summary.start_time.to_rfc3339(),
        "end_time": summary.end_time.map(Timestamp::to_rfc3339),
        "inputs": inputs,
        "outputs": payload_value(state, scope, detail.outputs.as_ref()).await?,
        "error": payload_value(state, scope, detail.error.as_ref()).await?,
        "extra": payload_value(state, scope, detail.extra.as_ref()).await?,
        "events": payload_value(state, scope, detail.events.as_ref()).await?,
        "serialized": payload_value(state, scope, detail.serialized.as_ref()).await?,
        "tags": summary.tags,
        "trace_id": summary.trace_id.to_string(),
        "dotted_order": dotted,
        "parent_run_id": summary.parent_run_id.map(|id| id.to_string()),
        "parent_run_ids": parent_run_ids,
        "session_id": summary.project_id.to_string(),
        "reference_example_id": summary.reference_example_id.map(|id| id.to_string()),
        "status": summary.status.as_str(),
        "prompt_tokens": summary.tokens.prompt_tokens,
        "completion_tokens": summary.tokens.completion_tokens,
        "total_tokens": summary.tokens.total_tokens,
        "prompt_token_details": token_details(usage.as_ref(), "input_token_details"),
        "completion_token_details": token_details(usage.as_ref(), "output_token_details"),
        "prompt_cost": summary.cost.prompt_cost.map(Usd::to_dollars),
        "completion_cost": summary.cost.completion_cost.map(Usd::to_dollars),
        "total_cost": summary.cost.total_cost.map(Usd::to_dollars),
        "prompt_cost_details": cost_details(usage.as_ref(), "input_cost_details"),
        "completion_cost_details": cost_details(usage.as_ref(), "output_cost_details"),
        "first_token_time": summary.first_token_time.map(Timestamp::to_rfc3339),
        "feedback_stats": feedback_stats,
        "app_path": null,
        "s3_urls": s3_urls(state, scope, detail, base),
    }))
}

/// `GET /langsmith/runs/{run_id}`.
pub async fn read_run(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    Path(run_id): Path<String>,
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
    let base = request_base(&headers);
    match langsmith_run(&state, &scope, &detail, base.as_ref()).await {
        Ok(run) => Json(run).into_response(),
        Err(ReadError(response)) => response,
    }
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    #[test]
    fn the_request_base_is_the_host_reached() {
        let mut headers = HeaderMap::new();
        assert_eq!(request_base(&headers), None);
        headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:8484"));
        assert_eq!(
            request_base(&headers).unwrap().as_str(),
            "http://127.0.0.1:8484/"
        );
        headers.insert("x-forwarded-proto", HeaderValue::from_static("https"));
        assert_eq!(
            request_base(&headers).unwrap().as_str(),
            "https://127.0.0.1:8484/"
        );
        headers.insert(header::HOST, HeaderValue::from_static("evil/path?x"));
        assert_eq!(request_base(&headers), None);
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
}
