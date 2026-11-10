//! Feedback (`docs/contracts/langsmith-compat.md` section 6):
//! `POST /feedback`, `GET /feedback`, `GET /feedback/{id}`,
//! `PATCH /feedback/{id}` and `DELETE /feedback/{id}`, in the processes
//! that serve the API.
//!
//! Writes go through the [`FeedbackWriter`](orrery_ingest::feedback::FeedbackWriter),
//! which archives them: a create is idempotent by id and accepted for runs
//! not stored yet (never 404, which Python would retry), must fit its
//! key's feedback config (422 otherwise), and project-level feedback
//! needs its session (422 for an unknown one). Lists use LangSmith's
//! offset pages (at most 100) with the SDKs' filters `run`, `key` and
//! `source`, and `session`.

use axum::Json;
use axum::body::Body;
use axum::extract::{OriginalUri, Path, State};
use axum::http::{HeaderMap, header};
use axum::response::{IntoResponse as _, Response};
use orrery_core::error::{ErrorCode, HasErrorCode as _};
use orrery_core::feedback::{Feedback, FeedbackQuery, FeedbackSourceType};
use orrery_core::ids::{FeedbackId, ProjectId, RunId};
use orrery_core::json::set_exact;
use orrery_ingest::feedback::{FeedbackError, FeedbackRequest, MAX_FEEDBACK_BODY};
use serde_json::{Value, json};

use crate::auth::{LangSmithApi, Tenant};
use crate::error::LangSmithError;
use crate::langsmith::request::{QueryParams, invalid};
use crate::state::AppState;

/// The largest page of `GET /feedback`.
pub const MAX_FEEDBACK_PAGE: u32 = 100;

/// The LangSmith `Feedback` of a stored entry.
pub fn feedback_json(feedback: &Feedback) -> Value {
    let mut answer = json!({
        "id": feedback.id,
        "created_at": feedback.created_at,
        "modified_at": feedback.modified_at,
        "run_id": feedback.run_id,
        "trace_id": feedback.trace_id,
        "key": feedback.key,
        "score": feedback.score,
        "comment": feedback.comment,
        "feedback_source": {
            "type": feedback.source_type.as_str(),
            "user_id": feedback.source_user_id,
            "user_name": feedback.source_user_name,
        },
        "session_id": feedback.project_id,
        "start_time": feedback.run_start_time,
        "comparative_experiment_id": feedback.comparative_experiment_id,
        "feedback_group_id": feedback.feedback_group_id,
    });
    set_exact(&mut answer, "value", feedback.value.as_ref());
    set_exact(&mut answer, "correction", feedback.correction.as_ref());
    set_exact(&mut answer, "extra", feedback.extra.as_ref());
    if let Some(source) = answer.get_mut("feedback_source") {
        let no_metadata = json!({});
        let metadata = feedback.source_metadata.as_ref().unwrap_or(&no_metadata);
        set_exact(source, "metadata", Some(metadata));
    }
    answer
}

/// The error answer of a failed change.
fn failed(err: &FeedbackError) -> LangSmithError {
    let code = err.error_code();
    let detail = match code {
        ErrorCode::Internal => {
            tracing::warn!(error = %err, "a feedback change failed");
            "internal error".to_owned()
        }
        ErrorCode::Unavailable => {
            tracing::warn!(error = %err, "a feedback change failed");
            "a store is unavailable; retry later".to_owned()
        }
        _ => match err {
            FeedbackError::UnknownProject => "session_id: the session does not exist".to_owned(),
            other => other.to_string(),
        },
    };
    LangSmithError::new(code, detail)
}

/// The error answer of a failed read.
fn store_failed(err: &orrery_storage::StorageError) -> LangSmithError {
    let code = err.error_code();
    let detail = match code {
        ErrorCode::Internal | ErrorCode::Unavailable => {
            tracing::warn!(error = %err, "a feedback read failed");
            if code == ErrorCode::Internal {
                "internal error".to_owned()
            } else {
                "a store is unavailable; retry later".to_owned()
            }
        }
        _ => err.to_string(),
    };
    LangSmithError::new(code, detail)
}

/// A feedback id from the path (422 for one that is not a UUID, as
/// `FastAPI` validates path parameters).
fn feedback_id(text: &str) -> Result<FeedbackId, LangSmithError> {
    text.parse()
        .map_err(|_| invalid("feedback_id", "must be a UUID"))
}

fn not_found() -> LangSmithError {
    LangSmithError::new(ErrorCode::NotFound, "Feedback not found")
}

/// Reads a body of at most [`MAX_FEEDBACK_BODY`] bytes.
async fn body_of(body: Body) -> Result<bytes::Bytes, LangSmithError> {
    axum::body::to_bytes(body, MAX_FEEDBACK_BODY)
        .await
        .map_err(|_| {
            LangSmithError::new(
                ErrorCode::PayloadTooLarge,
                format!("the body must be at most {MAX_FEEDBACK_BODY} bytes"),
            )
        })
}

fn header_value(headers: &HeaderMap, name: header::HeaderName) -> Option<&str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

fn request<'a>(
    tenant: &Tenant<LangSmithApi>,
    uri: &'a OriginalUri,
    headers: &'a HeaderMap,
) -> FeedbackRequest<'a> {
    FeedbackRequest {
        scope: *tenant.scope(),
        path: uri.path(),
        content_type: header_value(headers, header::CONTENT_TYPE),
        content_encoding: header_value(headers, header::CONTENT_ENCODING),
    }
}

/// `POST /feedback`.
pub async fn create(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    uri: OriginalUri,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, LangSmithError> {
    let body = body_of(body).await?;
    let created = state
        .feedback()
        .create_langsmith(request(&tenant, &uri, &headers), body)
        .await
        .map_err(|e| failed(&e))?;
    Ok(Json(feedback_json(&created)).into_response())
}

/// `GET /feedback/{id}`.
pub async fn read(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    Path(id): Path<String>,
) -> Result<Response, LangSmithError> {
    let id = feedback_id(&id)?;
    let feedback = state
        .storage()
        .get_feedback(tenant.scope(), id)
        .await
        .map_err(|e| store_failed(&e))?
        .ok_or_else(not_found)?;
    Ok(Json(feedback_json(&feedback)).into_response())
}

/// `PATCH /feedback/{id}`.
pub async fn update(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    Path(id): Path<String>,
    uri: OriginalUri,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, LangSmithError> {
    let id = feedback_id(&id)?;
    let body = body_of(body).await?;
    let updated = state
        .feedback()
        .update_langsmith(request(&tenant, &uri, &headers), id, body)
        .await
        .map_err(|e| match e {
            FeedbackError::NotFound | FeedbackError::TraceDeleted => not_found(),
            other => failed(&other),
        })?;
    Ok(Json(feedback_json(&updated)).into_response())
}

/// `DELETE /feedback/{id}`.
pub async fn delete(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    Path(id): Path<String>,
    uri: OriginalUri,
    headers: HeaderMap,
) -> Result<Response, LangSmithError> {
    let id = feedback_id(&id)?;
    state
        .feedback()
        .delete_langsmith(request(&tenant, &uri, &headers), id)
        .await
        .map_err(|e| match e {
            FeedbackError::NotFound | FeedbackError::TraceDeleted => not_found(),
            other => failed(&other),
        })?;
    Ok(Json(json!({})).into_response())
}

/// The non-empty values of a repeated query parameter (Python's client
/// sends `run=` when it names no runs).
fn values<'a>(params: &'a QueryParams, key: &str) -> impl Iterator<Item = &'a str> {
    params
        .all(key)
        .iter()
        .map(String::as_str)
        .filter(|value| !value.trim().is_empty())
}

/// The query of `GET /feedback`.
fn query_of(params: &QueryParams) -> Result<FeedbackQuery, LangSmithError> {
    let mut query = FeedbackQuery::for_runs(
        values(params, "run")
            .map(|run| run.trim().parse::<RunId>())
            .collect::<Result<_, _>>()
            .map_err(|_| invalid("run", "must be UUIDs"))?,
    );
    query.keys = values(params, "key").map(str::to_owned).collect();
    query.source_types = values(params, "source")
        .map(str::parse::<FeedbackSourceType>)
        .collect::<Result<_, _>>()
        .map_err(|_| invalid("source", "must be api, model or app"))?;
    let sessions: Vec<ProjectId> = values(params, "session")
        .map(|session| session.trim().parse::<ProjectId>())
        .collect::<Result<_, _>>()
        .map_err(|_| invalid("session", "must be a UUID"))?;
    query.project_id = match sessions.as_slice() {
        [] => None,
        [session] => Some(*session),
        _ => return Err(invalid("session", "at most one session")),
    };
    let limit: u32 = params
        .parsed("limit", "a number")?
        .unwrap_or(MAX_FEEDBACK_PAGE);
    query.limit = limit.clamp(1, MAX_FEEDBACK_PAGE);
    query.offset = params.parsed("offset", "a number")?.unwrap_or(0);
    query
        .validate()
        .map_err(|e| invalid(&e.field, &e.message))?;
    Ok(query)
}

/// `GET /feedback?run=&key=&source=&session=&limit=&offset=`: newest
/// first, an empty array past the last page.
pub async fn list(
    State(state): State<AppState>,
    tenant: Tenant<LangSmithApi>,
    params: QueryParams,
) -> Result<Response, LangSmithError> {
    let query = query_of(&params)?;
    let page = state
        .storage()
        .list_feedback(tenant.scope(), &query)
        .await
        .map_err(|e| store_failed(&e))?;
    let items: Vec<Value> = page.items.iter().map(feedback_json).collect();
    Ok(Json(Value::Array(items)).into_response())
}

#[cfg(test)]
mod tests {
    use orrery_storage::StorageError;

    use super::*;

    #[test]
    fn a_failed_read_hides_a_stores_error_behind_its_status() {
        let answer = store_failed(&StorageError::Corrupt("private detail".to_owned()));
        assert_eq!(answer.code, ErrorCode::Internal);
        assert_eq!(answer.detail, "internal error");
        let answer = store_failed(&StorageError::ShuttingDown);
        assert_eq!(answer.code, ErrorCode::Unavailable);
        assert_eq!(answer.detail, "a store is unavailable; retry later");
        let answer = store_failed(&StorageError::Overloaded);
        assert_eq!(answer.code, ErrorCode::Overloaded);
        assert_eq!(answer.detail, StorageError::Overloaded.to_string());
    }

    #[test]
    fn list_queries_follow_the_sdks() {
        let run = RunId::new_v7();
        let query = query_of(&QueryParams::parse(&format!(
            "run={run}&run=&key=a&key=b&source=model&limit=500&offset=200"
        )))
        .unwrap();
        assert_eq!(query.run_ids, [run]);
        assert_eq!(query.keys, ["a", "b"]);
        assert_eq!(query.source_types, [FeedbackSourceType::Model]);
        assert_eq!((query.limit, query.offset), (100, 200));
        let all = query_of(&QueryParams::parse("run=&limit=100&offset=0")).unwrap();
        assert!(all.run_ids.is_empty());
        for bad in [
            "run=x",
            "source=human",
            "session=a&session=b",
            "limit=many",
            "offset=2000000",
        ] {
            assert!(query_of(&QueryParams::parse(bad)).is_err(), "{bad}");
        }
    }
}
