//! Feedback (`api/openapi.yaml`, tag Feedback): scores and annotations on
//! runs, threads and projects (`docs/contracts/data-model.md` section 10).
//!
//! Writes go through the [`FeedbackWriter`](orrery_ingest::feedback::FeedbackWriter):
//! checked against the key's feedback config (400 when they do not fit),
//! archived as the row they write, then stored. Every project a write names
//! must exist in the workspace (404 otherwise); a run need not be stored
//! yet. Lists are cursor pages, newest first, and name what the feedback
//! is about.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse as _, Response};
use orrery_core::error::{ErrorCode, HasErrorCode as _, ValidationError};
use orrery_core::feedback::{
    Feedback, FeedbackQuery, FeedbackSourceType, FeedbackUpdate, NewFeedback, Score,
};
use orrery_core::feedback_config::FeedbackConfig;
use orrery_core::ids::{FeedbackId, ProjectId, RunId, TraceId};
use orrery_core::json::set_exact;
use orrery_core::page::{default_page_size, validate_limit};
use orrery_ingest::feedback::FeedbackError;
use orrery_queue::JobAccess;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::auth::{Actor, Tenant};
use crate::error::ApiError;
use crate::langsmith::request::QueryParams;
use crate::state::AppState;
use crate::v1::extract::{ApiJson, path_id};

/// The `FeedbackConfigBody` of a stored config: its canonical form, or
/// `null` for one that is not a valid config.
pub fn config_json(config: &FeedbackConfig) -> Value {
    let mut body = Map::new();
    body.insert("type".to_owned(), Value::from(config.kind.as_str()));
    body.insert("min".to_owned(), json!(config.min));
    body.insert("max".to_owned(), json!(config.max));
    if !config.categories.is_empty() {
        let categories: Vec<Value> = config
            .categories
            .iter()
            .map(|c| json!({"value": c.value, "label": c.label}))
            .collect();
        body.insert("categories".to_owned(), Value::Array(categories));
    }
    Value::Object(body)
}

/// The `Feedback` schema.
pub fn feedback_json(feedback: &Feedback) -> Value {
    fn object(value: Option<&Value>) -> Option<&Value> {
        value.filter(|v| v.is_object())
    }
    let mut answer = json!({
        "id": feedback.id,
        "target": feedback.target,
        "run_id": feedback.run_id,
        "trace_id": feedback.trace_id,
        "project_id": feedback.project_id,
        "thread_id": feedback.thread_id,
        "key": feedback.key,
        "score": feedback.score,
        "comment": feedback.comment,
        "source_type": feedback.source_type,
        "source_user_id": feedback.source_user_id,
        "source_user_name": feedback.source_user_name,
        "source_run_id": feedback.source_run_id,
        "comparative_experiment_id": feedback.comparative_experiment_id,
        "feedback_group_id": feedback.feedback_group_id,
        "feedback_config": feedback
            .feedback_config
            .as_ref()
            .and_then(|c| FeedbackConfig::from_json(c).ok())
            .map(|c| config_json(&c)),
        "is_error": feedback.is_error,
        "created_at": feedback.created_at,
        "modified_at": feedback.modified_at,
    });
    let no_metadata = json!({});
    set_exact(&mut answer, "value", feedback.value.as_ref());
    set_exact(&mut answer, "correction", feedback.correction.as_ref());
    set_exact(
        &mut answer,
        "source_metadata",
        Some(object(feedback.source_metadata.as_ref()).unwrap_or(&no_metadata)),
    );
    set_exact(&mut answer, "extra", object(feedback.extra.as_ref()));
    answer
}

/// The answer of a failed write.
pub(crate) fn failed(err: FeedbackError) -> ApiError {
    match err {
        FeedbackError::Invalid(invalid) | FeedbackError::Unfit(invalid) => {
            ApiError::invalid(&invalid)
        }
        FeedbackError::UnknownProject => ApiError::not_found("project"),
        FeedbackError::NotFound => ApiError::not_found("feedback"),
        FeedbackError::TraceDeleted => ApiError::not_found("trace"),
        FeedbackError::Ingest(err) => {
            let code = err.error_code();
            let message = match code {
                ErrorCode::Internal => {
                    tracing::warn!(error = %err, "a feedback write failed");
                    "internal error".to_owned()
                }
                ErrorCode::Unavailable => {
                    tracing::warn!(error = %err, "a feedback write failed");
                    "a store is unavailable; retry later".to_owned()
                }
                _ => err.to_string(),
            };
            ApiError::new(code, message)
        }
    }
}

/// `FeedbackCreate`.
#[derive(Deserialize)]
pub struct FeedbackCreate {
    #[serde(default)]
    id: Option<FeedbackId>,
    #[serde(default)]
    run_id: Option<RunId>,
    #[serde(default)]
    trace_id: Option<TraceId>,
    #[serde(default)]
    project_id: Option<ProjectId>,
    #[serde(default)]
    thread_id: Option<String>,
    key: String,
    #[serde(default)]
    score: Option<Score>,
    #[serde(
        default,
        deserialize_with = "orrery_core::json::deserialize_optional_value"
    )]
    value: Option<Value>,
    #[serde(default)]
    comment: Option<String>,
    #[serde(
        default,
        deserialize_with = "orrery_core::json::deserialize_optional_value"
    )]
    correction: Option<Value>,
    #[serde(default)]
    source_type: Option<FeedbackSourceType>,
    #[serde(default)]
    source_run_id: Option<RunId>,
    #[serde(
        default,
        deserialize_with = "orrery_core::json::deserialize_optional_value"
    )]
    feedback_config: Option<Value>,
    #[serde(
        default,
        deserialize_with = "orrery_core::json::deserialize_optional_object"
    )]
    extra: Option<Map<String, Value>>,
}

/// The longest thread id.
const MAX_THREAD_ID_LEN: usize = 1_024;

impl FeedbackCreate {
    /// The entry to create, checked.
    fn into_entry(self) -> Result<NewFeedback, ValidationError> {
        if let Some(config) = &self.feedback_config {
            FeedbackConfig::from_json(config).map_err(|e| e.within("feedback_config"))?;
        }
        if self
            .thread_id
            .as_ref()
            .is_some_and(|t| t.is_empty() || t.len() > MAX_THREAD_ID_LEN)
        {
            return Err(ValidationError::new(
                "thread_id",
                format!("must be 1 to {MAX_THREAD_ID_LEN} bytes"),
            ));
        }
        let mut entry = NewFeedback::new(self.id.unwrap_or_else(FeedbackId::new_v7), self.key);
        entry.run_id = self.run_id;
        entry.trace_id = self.trace_id;
        entry.project_id = self.project_id;
        entry.thread_id = self.thread_id;
        entry.score = self.score;
        entry.value = self.value.filter(|v| !v.is_null());
        entry.comment = self.comment;
        entry.correction = self.correction.filter(|v| !v.is_null());
        entry.source_type = self.source_type.unwrap_or(FeedbackSourceType::Api);
        entry.source_run_id = self.source_run_id;
        if let Some(run) = self.source_run_id {
            entry.source_metadata = Some(json!({"__run": {"run_id": run}}));
        }
        entry.feedback_config = self.feedback_config;
        entry.is_error = self
            .extra
            .as_ref()
            .and_then(|e| e.get("error"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        entry.extra = self.extra.map(Value::Object);
        entry.validate()?;
        Ok(entry)
    }
}

impl FeedbackCreate {
    /// The feedback a leased job may write (ADR 0014): on a run its grants
    /// name, with the job's deterministic id for the key (the id defaults
    /// to it; another is refused), as model feedback whose source run is
    /// the root of the job's own trace when it may write one (it defaults
    /// to it; another is refused).
    fn for_job(mut self, job: &JobAccess) -> Result<Self, ApiError> {
        let forbidden = || ApiError::new(ErrorCode::Forbidden, "the job key does not allow this");
        let run = self.run_id.ok_or_else(forbidden)?;
        if !job.grants.allows_feedback_on(run) || self.thread_id.is_some() {
            return Err(forbidden());
        }
        let id = FeedbackId::for_job(&job.idempotency_key, &self.key);
        if self.id.is_some_and(|given| given != id) {
            return Err(forbidden());
        }
        if let Some(root) = job.grants.trace_root() {
            if self.source_run_id.is_some_and(|given| given != root) {
                return Err(forbidden());
            }
            self.source_run_id = Some(root);
        }
        self.id = Some(id);
        self.source_type = Some(FeedbackSourceType::Model);
        Ok(self)
    }
}

/// `POST /feedback`: creates feedback (idempotently by `id`).
pub async fn create(
    State(state): State<AppState>,
    actor: Actor,
    ApiJson(body): ApiJson<FeedbackCreate>,
) -> Result<Response, ApiError> {
    let job = actor.job();
    let body = match job {
        Some(job) => body.for_job(job)?,
        None => body,
    };
    let entry = body.into_entry().map_err(|e| ApiError::invalid(&e))?;
    let writer = state.feedback();
    let created = if job.is_some() {
        writer.create_for_job(actor.scope(), entry).await
    } else {
        writer.create(actor.scope(), entry).await
    }
    .map_err(failed)?;
    Ok((StatusCode::CREATED, Json(feedback_json(&created))).into_response())
}

/// `GET /feedback/{feedback_id}`.
pub async fn get(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let id: FeedbackId = path_id(&id, "feedback")?;
    let feedback = state
        .storage()
        .get_feedback(tenant.scope(), id)
        .await?
        .ok_or_else(|| ApiError::not_found("feedback"))?;
    Ok(Json(feedback_json(&feedback)).into_response())
}

/// `PATCH /feedback/{feedback_id}`: a JSON Merge Patch of `score`,
/// `value`, `comment` and `correction`.
pub async fn update(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(id): Path<String>,
    ApiJson(update): ApiJson<FeedbackUpdate>,
) -> Result<Response, ApiError> {
    let id: FeedbackId = path_id(&id, "feedback")?;
    let updated = state
        .feedback()
        .update(tenant.scope(), id, update)
        .await
        .map_err(failed)?;
    Ok(Json(feedback_json(&updated)).into_response())
}

/// `DELETE /feedback/{feedback_id}`.
pub async fn delete(
    State(state): State<AppState>,
    actor: Actor,
    Path(id): Path<String>,
    params: QueryParams,
) -> Result<Response, ApiError> {
    let id: FeedbackId = path_id(&id, "feedback")?;
    if let Some(job) = actor.job() {
        let forbidden = || ApiError::new(ErrorCode::Forbidden, "the job key does not allow this");
        let key = params.get("key").ok_or_else(forbidden)?;
        // Check ownership before looking anything up: no existence oracle
        // for other jobs' feedback, even within the same workspace.
        if job.grants.feedback_runs.is_empty()
            || id != FeedbackId::for_job(&job.idempotency_key, key)
        {
            return Err(forbidden());
        }
        if let Some(feedback) = state.storage().get_feedback(actor.scope(), id).await?
            && !feedback
                .run_id
                .is_some_and(|run| job.grants.allows_feedback_on(run))
        {
            return Err(forbidden());
        }
    }
    state
        .feedback()
        .delete(actor.scope(), id)
        .await
        .map_err(failed)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// One value of a query parameter, parsed.
fn one<T: std::str::FromStr>(
    params: &QueryParams,
    key: &str,
    expected: &str,
) -> Result<Option<T>, ApiError> {
    params
        .get(key)
        .map(|text| {
            text.parse()
                .map_err(|_| ApiError::invalid(&ValidationError::new(key, expected)))
        })
        .transpose()
}

/// Every value of a repeated query parameter, parsed.
fn all<T: std::str::FromStr>(
    params: &QueryParams,
    key: &str,
    expected: &str,
) -> Result<Vec<T>, ApiError> {
    params
        .all(key)
        .iter()
        .map(|text| {
            text.parse()
                .map_err(|_| ApiError::invalid(&ValidationError::new(key, expected)))
        })
        .collect()
}

/// The query of `GET /feedback`.
fn query_of(params: &QueryParams) -> Result<FeedbackQuery, ApiError> {
    let mut query = FeedbackQuery::for_runs(all(params, "run_id", "must be UUIDs")?);
    query.trace_id = one(params, "trace_id", "must be a UUID")?;
    query.project_id = one(params, "project_id", "must be a UUID")?;
    query.thread_id = params.get("thread_id").map(str::to_owned);
    query.keys = params.all("key").to_vec();
    query.source_types = all(params, "source_type", "must be api, model or app")?;
    query.cursor = params.get("cursor").map(str::to_owned);
    query.limit = validate_limit(
        one(params, "limit", "must be a number")?.unwrap_or_else(default_page_size),
    )?;
    query.require_target()?;
    query.validate()?;
    Ok(query)
}

/// `GET /feedback`: a page of feedback, newest first.
pub async fn list(
    State(state): State<AppState>,
    tenant: Tenant,
    params: QueryParams,
) -> Result<Response, ApiError> {
    let query = query_of(&params)?;
    let page = state
        .storage()
        .list_feedback(tenant.scope(), &query)
        .await?;
    let items = Value::Array(page.items.iter().map(feedback_json).collect());
    let mut answer = json!({"next_cursor": page.next_cursor});
    set_exact(&mut answer, "items", Some(&items));
    Ok(Json(answer).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create(value: &Value) -> Result<NewFeedback, ValidationError> {
        serde_json::from_value::<FeedbackCreate>(value.clone())
            .unwrap()
            .into_entry()
    }

    #[test]
    fn creates_are_checked_by_field() {
        let run = RunId::new_v7();
        let entry = create(&json!({"run_id": run, "key": "q", "score": true,
            "source_run_id": run, "extra": {"error": true}}))
        .unwrap();
        assert_eq!(entry.run_id, Some(run));
        assert_eq!(entry.source_type, FeedbackSourceType::Api);
        assert!(entry.is_error);
        assert_eq!(
            entry.source_metadata.unwrap()["__run"]["run_id"],
            run.to_string()
        );
        for (body, field) in [
            (json!({"key": "q"}), "run_id"),
            (json!({"key": "", "run_id": run}), "key"),
            (json!({"key": "q", "thread_id": "t"}), "project_id"),
            (
                json!({"key": "q", "run_id": run, "feedback_config": {"type": "x"}}),
                "feedback_config.type",
            ),
            (
                json!({"key": "q", "project_id": ProjectId::new_v7(), "thread_id": ""}),
                "thread_id",
            ),
        ] {
            assert_eq!(create(&body).unwrap_err().field, field, "{body}");
        }
    }

    #[test]
    fn list_queries_need_a_target() {
        let run = RunId::new_v7();
        let query = query_of(&QueryParams::parse(&format!(
            "run_id={run}&run_id={run}&key=a&source_type=model&limit=10"
        )))
        .unwrap();
        assert_eq!(query.run_ids.len(), 2);
        assert_eq!(query.limit, 10);
        for bad in [
            "",
            "key=a",
            "run_id=x",
            "project_id=x",
            "trace_id=x&limit=0",
            "thread_id=t",
        ] {
            let err = query_of(&QueryParams::parse(bad)).unwrap_err();
            assert_eq!(err.code, ErrorCode::InvalidRequest, "{bad}");
        }
    }

    #[test]
    fn stored_configs_read_back_in_the_body_shape() {
        let config = FeedbackConfig::from_json(&json!({"type": "freeform"})).unwrap();
        assert_eq!(
            config_json(&config),
            json!({"type": "freeform", "min": null, "max": null})
        );
    }
}
