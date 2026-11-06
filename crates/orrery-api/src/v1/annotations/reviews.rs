//! Serialized review submission and idempotent feedback/example outputs.

use super::{items, settings};
use crate::v1::extract::{ApiJson, path_id};
use crate::{
    auth::Tenant,
    datasets::write::{self, DraftCreate, Upload},
    error::ApiError,
    state::AppState,
};
use axum::{
    Json,
    extract::{Path, State},
    response::{IntoResponse as _, Response},
};
use orrery_core::{
    error::{ErrorCode, ValidationError},
    feedback::{FeedbackSourceType, NewFeedback, Score},
    feedback_config::FeedbackKind,
    ids::{
        AnnotationItemId, AnnotationQueueId, DatasetId, ExampleId, FeedbackId,
        JOB_OUTPUT_NAMESPACE, WorkspaceScope,
    },
};
use orrery_meta::{
    AnnotationItem, AnnotationQueue, AnnotationQueues, FeedbackConfigs, MetaError, Transaction,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashSet;
use uuid::Uuid;

/// One rubric answer.
#[derive(Deserialize)]
pub struct Answer {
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
}

/// A completed or skipped review.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Submission {
    status: String,
    #[serde(default)]
    reviewer: Option<String>,
    #[serde(default)]
    scores: Vec<Answer>,
    #[serde(default)]
    add_to_dataset_id: Option<DatasetId>,
    #[serde(default)]
    add_to_dataset: bool,
}

impl Submission {
    fn validate(&self, queue: &AnnotationQueue, item: &AnnotationItem) -> Result<(), ApiError> {
        if !matches!(self.status.as_str(), "completed" | "skipped") {
            return Err(ValidationError::new("status", "must be completed or skipped").into());
        }
        if self.scores.len() > 100 {
            return Err(ValidationError::new("scores", "must contain at most 100 keys").into());
        }
        if self.status == "skipped"
            && (!self.scores.is_empty()
                || (self.add_to_dataset || self.add_to_dataset_id.is_some()))
        {
            return Err(ValidationError::new(
                "scores",
                "a skipped item accepts no scores or example copy",
            )
            .into());
        }
        if (self.add_to_dataset || self.add_to_dataset_id.is_some()) && item.target.run_id.is_none()
        {
            return Err(ValidationError::new(
                "add_to_dataset_id",
                "only run items can become examples",
            )
            .into());
        }
        let rubric: HashSet<&str> = queue
            .settings
            .rubric_items
            .iter()
            .map(|r| r.feedback_key.as_str())
            .collect();
        let mut keys = HashSet::new();
        for answer in &self.scores {
            if !rubric.contains(answer.key.as_str()) || !keys.insert(answer.key.as_str()) {
                return Err(ValidationError::new(
                    "scores",
                    "keys must be unique and belong to the rubric",
                )
                .into());
            }
        }
        if self.status == "completed"
            && queue
                .settings
                .rubric_items
                .iter()
                .any(|r| r.is_required && !keys.contains(r.feedback_key.as_str()))
        {
            return Err(ValidationError::new(
                "scores",
                "every required rubric key must be present",
            )
            .into());
        }
        Ok(())
    }
}

impl Submission {
    async fn validate_required_answers(
        &self,
        tx: &mut Transaction<'_>,
        scope: &WorkspaceScope,
        queue: &AnnotationQueue,
    ) -> Result<(), ApiError> {
        if self.status != "completed" {
            return Ok(());
        }
        let keys: Vec<_> = queue
            .settings
            .rubric_items
            .iter()
            .filter(|item| item.is_required)
            .map(|item| item.feedback_key.clone())
            .collect();
        let configs = FeedbackConfigs::lock_many_with(tx, scope, &keys).await?;
        for config in configs {
            let answer = self
                .scores
                .iter()
                .find(|answer| answer.key == config.feedback_key);
            let answered = answer.is_some_and(|answer| {
                let value = answer.value.as_ref().is_some_and(|value| match value {
                    Value::Null => false,
                    Value::String(text) => !text.trim().is_empty(),
                    _ => true,
                });
                match config.config.kind {
                    FeedbackKind::Continuous => answer.score.is_some(),
                    FeedbackKind::Categorical => answer.score.is_some() || value,
                    FeedbackKind::Freeform => {
                        answer.score.is_some()
                            || value
                            || answer
                                .comment
                                .as_ref()
                                .is_some_and(|text| !text.trim().is_empty())
                    }
                }
            });
            if !answered {
                return Err(ValidationError::new(
                    "scores",
                    "every required rubric key must have an answer of its configured type",
                )
                .into());
            }
        }
        Ok(())
    }
}

fn entries(
    queue: AnnotationQueueId,
    item: &AnnotationItem,
    reviewer: &str,
    caller: &str,
    answers: Vec<Answer>,
) -> Result<Vec<NewFeedback>, ApiError> {
    answers
        .into_iter()
        .map(|answer| {
            let name = format!("annotation:{queue}:{}/{key}", item.id, key = answer.key);
            let id = FeedbackId::from_uuid(Uuid::new_v5(&JOB_OUTPUT_NAMESPACE, name.as_bytes()));
            let mut feedback = NewFeedback::new(id, answer.key);
            feedback.project_id = Some(item.target.project_id);
            feedback.run_id = item.target.run_id;
            feedback.trace_id = item.target.trace_id;
            feedback.run_start_time = item.target.run_start_time;
            feedback.thread_id.clone_from(&item.target.thread_id);
            feedback.score = answer.score;
            feedback.value = answer.value.filter(|value| !value.is_null());
            feedback.comment = answer.comment;
            feedback.correction = answer.correction.filter(|value| !value.is_null());
            feedback.source_type = FeedbackSourceType::App;
            feedback.source_user_name = Some(reviewer.to_owned());
            feedback.source_user_id = Some(caller.to_owned());
            feedback.source_metadata = Some(json!({"queue_id":queue,"item_id":item.id}));
            feedback.validate()?;
            Ok(feedback)
        })
        .collect()
}

/// Prepare and write a copy on the review transaction; no second connection.
async fn copy_example(
    state: &AppState,
    tx: &mut Transaction<'_>,
    upload: &mut Upload,
    queue: AnnotationQueueId,
    item: &AnnotationItem,
    dataset: DatasetId,
) -> Result<(), ApiError> {
    let name = format!("annotation:{queue}:{}/example:{dataset}", item.id);
    let id = ExampleId::from_uuid(Uuid::new_v5(&JOB_OUTPUT_NAMESPACE, name.as_bytes()));
    let mut draft = DraftCreate::new(id);
    draft.source_run_id = item.target.run_id;
    draft.source_trace_id = item.target.trace_id;
    draft.use_source_run_io = true;
    let mut reservation = state.read_budget().reservation();
    let example = write::prepare_create(state, upload, dataset, draft, &mut reservation)
        .await
        .map_err(crate::datasets::Failure::api)?;
    orrery_meta::Examples::write_with(
        tx,
        upload.scope(),
        vec![orrery_meta::DatasetWrite {
            dataset_id: dataset,
            changes: vec![orrery_meta::ExampleChange::Create(example)],
        }],
    )
    .await
    .map_err(crate::datasets::Failure::from)
    .map_err(crate::datasets::Failure::api)?;
    Ok(())
}

/// `POST /annotation-queues/{queue_id}/items/{item_id}/submit`.
pub async fn submit(
    State(state): State<AppState>,
    tenant: Tenant,
    Path((queue, item)): Path<(String, String)>,
    ApiJson(body): ApiJson<Submission>,
) -> Result<Response, ApiError> {
    let queue: AnnotationQueueId = path_id(&queue, "annotation queue")?;
    let item: AnnotationItemId = path_id(&item, "annotation item")?;
    let mut upload = Upload::new(*tenant.scope());
    let mut commit_attempted = false;
    let result = submit_with(
        &state,
        &tenant,
        queue,
        item,
        body,
        &mut upload,
        &mut commit_attempted,
    )
    .await;
    if result.is_err() && !commit_attempted {
        upload.discard(&state).await;
    }
    result
}

async fn submit_with(
    state: &AppState,
    tenant: &Tenant,
    queue: AnnotationQueueId,
    item: AnnotationItemId,
    body: Submission,
    upload: &mut Upload,
    commit_attempted: &mut bool,
) -> Result<Response, ApiError> {
    let reviewer = items::reviewer(tenant, body.reviewer.clone())?;
    let (mut tx, settings) = settings::locked(state, tenant.scope(), queue).await?;
    let item = AnnotationQueues::item_with(&mut tx, tenant.scope(), queue, item)
        .await?
        .ok_or_else(|| ApiError::not_found("annotation item"))?;
    if item.status != "pending" {
        return Err(ApiError::new(
            ErrorCode::Conflict,
            "the item was already submitted",
        ));
    }
    if !AnnotationQueues::can_review_with(&mut tx, tenant.scope(), queue, item.id, &reviewer)
        .await?
    {
        return Err(ApiError::new(
            ErrorCode::Conflict,
            "another reviewer holds this item",
        ));
    }
    body.validate(&settings, &item)?;
    let destination = if body.add_to_dataset || body.add_to_dataset_id.is_some() {
        Some(
            body.add_to_dataset_id
                .or(settings.settings.default_dataset_id)
                .ok_or_else(|| {
                    ValidationError::new("add_to_dataset_id", "a destination dataset is required")
                })?,
        )
    } else {
        None
    };
    if let Some(dataset) = destination
        && !orrery_meta::Datasets::lock_write_with(&mut tx, tenant.scope(), dataset).await?
    {
        return Err(ApiError::not_found("dataset"));
    }
    body.validate_required_answers(&mut tx, tenant.scope(), &settings)
        .await?;
    let feedback = entries(
        queue,
        &item,
        &reviewer,
        &super::caller(tenant.principal()),
        body.scores,
    )?;
    if let Some(dataset) = destination {
        copy_example(state, &mut tx, upload, queue, &item, dataset).await?;
    }
    let feedback = state
        .feedback()
        .create_review(&mut tx, tenant.scope(), feedback)
        .await
        .map_err(crate::v1::feedback::failed)?;
    let item = AnnotationQueues::reviewed_with(
        &mut tx,
        tenant.scope(),
        queue,
        item.id,
        &reviewer,
        &body.status,
    )
    .await?;
    *commit_attempted = true;
    tx.commit().await.map_err(MetaError::from)?;
    let feedback: Vec<_> = feedback
        .iter()
        .map(crate::v1::feedback::feedback_json)
        .collect();
    Ok(Json(json!({"item": item, "feedback": feedback})).into_response())
}
