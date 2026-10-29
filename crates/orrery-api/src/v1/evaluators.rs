//! Evaluators (`api/openapi.yaml`, tag Evaluators; `docs/architecture.md`
//! section 10, `docs/adr/0016-evaluator-revisions-rules-and-the-rule-scheduler.md`).
//!
//! Definitions are checked when written (templates, output schema,
//! limits, a judge's credential) and versioned: every create and replace
//! is a new revision, which the jobs that name it read with their job key.
//! Responses are serialized from typed values, never through
//! `serde_json::Value`, so a judge's output properties keep their order.
//! The dry run (`POST /evaluators/test`) enqueues one `evaluate_run` job
//! at interactive priority that writes no feedback, and waits for it.

use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse as _, Response};
use orrery_core::error::{ErrorCode, ValidationError};
use orrery_core::evaluator::{EvaluatorConfig, EvaluatorKind, validate_name};
use orrery_core::ids::{
    CredentialId, DatasetId, EvaluatorId, ExampleId, JobId, RunId, TraceId, WorkspaceScope,
};
use orrery_core::job::Priority;
use orrery_core::page::{DEFAULT_PAGE_SIZE, validate_limit};
use orrery_core::time::Timestamp;
use orrery_eval::EvalError;
use orrery_eval::jobs::{EvaluatorSource, EvaluatorSpec, ExampleRef, JobOrigin, TargetRun};
use orrery_meta::{
    EVALUATOR_CREDENTIAL_CONSTRAINT, EVALUATOR_NAME_CONSTRAINT, Evaluator, EvaluatorRevision,
    EvaluatorWrite, Evaluators, MetaError, ProviderCredential,
};
use serde::{Deserialize, Serialize, Serializer};

use crate::auth::{Actor, Tenant};
use crate::error::ApiError;
use crate::langsmith::request::QueryParams;
use crate::state::AppState;
use crate::v1::extract::{ApiJson, path_id};
use crate::v1::jobs::{job_json, queue_error};

fn invalid(field: &str, message: &str) -> ApiError {
    ApiError::invalid(&ValidationError::new(field, message))
}

/// A definition's configuration without its kind, as the API shows it.
struct ConfigOnly<'a>(&'a EvaluatorConfig);

impl Serialize for ConfigOnly<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            EvaluatorConfig::LlmJudge(judge) => judge.serialize(serializer),
            EvaluatorConfig::Code(code) => code.serialize(serializer),
        }
    }
}

/// The `Evaluator` schema.
#[derive(Serialize)]
struct EvaluatorView<'a> {
    id: EvaluatorId,
    name: &'a str,
    description: Option<&'a str>,
    kind: EvaluatorKind,
    config: ConfigOnly<'a>,
    provider_credential_id: Option<CredentialId>,
    feedback_keys: &'a [String],
    revision: u32,
    created_at: Timestamp,
    updated_at: Timestamp,
}

impl<'a> EvaluatorView<'a> {
    fn of(evaluator: &'a Evaluator) -> Self {
        Self {
            id: evaluator.id,
            name: &evaluator.name,
            description: evaluator.description.as_deref(),
            kind: evaluator.config.kind(),
            config: ConfigOnly(&evaluator.config),
            provider_credential_id: evaluator.provider_credential_id,
            feedback_keys: &evaluator.feedback_keys,
            revision: evaluator.revision,
            created_at: evaluator.created_at,
            updated_at: evaluator.updated_at,
        }
    }
}

/// The `EvaluatorRevision` schema.
#[derive(Serialize)]
struct RevisionView<'a> {
    evaluator_id: EvaluatorId,
    revision: u32,
    name: &'a str,
    kind: EvaluatorKind,
    config: ConfigOnly<'a>,
    provider_credential_id: Option<CredentialId>,
    feedback_keys: &'a [String],
    created_at: Timestamp,
}

/// The `EvaluatorPage` schema.
#[derive(Serialize)]
struct PageView<'a> {
    items: Vec<EvaluatorView<'a>>,
    next_cursor: Option<String>,
}

/// `EvaluatorWrite`. The kind and configuration are read together
/// (adjacently tagged), in document order, so a judge's output
/// properties keep theirs.
#[derive(Deserialize)]
pub struct EvaluatorBody {
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(flatten)]
    definition: EvaluatorConfig,
    #[serde(default)]
    provider_credential_id: Option<CredentialId>,
    #[serde(default)]
    feedback_keys: Vec<String>,
}

impl EvaluatorBody {
    /// The checked write.
    fn into_write(self) -> Result<EvaluatorWrite, ApiError> {
        validate_name(&self.name, self.description.as_deref())
            .map_err(|e| ApiError::invalid(&e))?;
        self.definition
            .validate()
            .map_err(|e| ApiError::invalid(&e))?;
        let feedback_keys = self
            .definition
            .feedback_keys(&self.feedback_keys)
            .map_err(|e| ApiError::invalid(&e))?;
        match (self.definition.kind(), self.provider_credential_id) {
            (EvaluatorKind::LlmJudge, None) => {
                return Err(invalid(
                    "provider_credential_id",
                    "is required for an llm_judge",
                ));
            }
            (EvaluatorKind::Code, Some(_)) => {
                return Err(invalid(
                    "provider_credential_id",
                    "is only for an llm_judge",
                ));
            }
            _ => {}
        }
        Ok(EvaluatorWrite {
            name: self.name,
            description: self.description,
            config: self.definition,
            provider_credential_id: self.provider_credential_id,
            feedback_keys,
        })
    }
}

/// A write that the store refused.
fn stored(error: MetaError) -> ApiError {
    if error.violates(EVALUATOR_NAME_CONSTRAINT) {
        ApiError::new(
            ErrorCode::Conflict,
            "an evaluator of the workspace has this name",
        )
    } else if error.violates(EVALUATOR_CREDENTIAL_CONSTRAINT) {
        ApiError::not_found("credential")
    } else if error.violates("evaluators_kind_unchanged") {
        invalid("kind", "cannot change; create another evaluator")
    } else {
        error.into()
    }
}

/// `GET /evaluators`.
pub async fn list(
    State(state): State<AppState>,
    tenant: Tenant,
    params: QueryParams,
) -> Result<Response, ApiError> {
    let limit: u32 = params
        .get("limit")
        .map(|text| {
            text.parse()
                .map_err(|_| invalid("limit", "must be a number"))
        })
        .transpose()?
        .unwrap_or(DEFAULT_PAGE_SIZE);
    let limit = validate_limit(limit)?;
    let (evaluators, next_cursor) = state
        .meta()
        .evaluators()
        .list(tenant.scope(), limit, params.get("cursor"))
        .await?;
    let page = PageView {
        items: evaluators.iter().map(EvaluatorView::of).collect(),
        next_cursor,
    };
    Ok(Json(page).into_response())
}

/// `POST /evaluators`.
pub async fn create(
    State(state): State<AppState>,
    tenant: Tenant,
    ApiJson(body): ApiJson<EvaluatorBody>,
) -> Result<Response, ApiError> {
    let write = body.into_write()?;
    let created = state
        .meta()
        .evaluators()
        .create(tenant.scope(), &write)
        .await
        .map_err(stored)?;
    tracing::info!(evaluator = %created.id, kind = created.config.kind().as_str(), "evaluator created");
    Ok((StatusCode::CREATED, Json(EvaluatorView::of(&created))).into_response())
}

async fn evaluator(
    state: &AppState,
    scope: &WorkspaceScope,
    id: &str,
) -> Result<Evaluator, ApiError> {
    let id: EvaluatorId = path_id(id, "evaluator")?;
    state
        .meta()
        .evaluators()
        .get(scope, id)
        .await?
        .ok_or_else(|| ApiError::not_found("evaluator"))
}

/// `GET /evaluators/{evaluator_id}`.
pub async fn get(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let evaluator = evaluator(&state, tenant.scope(), &id).await?;
    Ok(Json(EvaluatorView::of(&evaluator)).into_response())
}

/// `PUT /evaluators/{evaluator_id}`: the next revision.
pub async fn replace(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<EvaluatorBody>,
) -> Result<Response, ApiError> {
    let id: EvaluatorId = path_id(&id, "evaluator")?;
    let write = body.into_write()?;
    let replaced = state
        .meta()
        .evaluators()
        .replace(tenant.scope(), id, &write)
        .await
        .map_err(stored)?
        .ok_or_else(|| ApiError::not_found("evaluator"))?;
    tracing::info!(evaluator = %replaced.id, revision = replaced.revision, "evaluator replaced");
    Ok(Json(EvaluatorView::of(&replaced)).into_response())
}

/// `DELETE /evaluators/{evaluator_id}`: soft delete; its rules go, and
/// their queued jobs are cancelled, in one transaction.
pub async fn delete(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let id: EvaluatorId = path_id(&id, "evaluator")?;
    let scope = tenant.scope();
    let mut tx = state.meta().pool().begin().await.map_err(MetaError::from)?;
    let rules = Evaluators::lock_rules_with(&mut tx, scope, id)
        .await?
        .ok_or_else(|| ApiError::not_found("evaluator"))?;
    let cancelled = orrery_queue::cancel_rule_jobs_with(&mut tx, scope, &rules)
        .await
        .map_err(queue_error)?;
    Evaluators::delete_with(&mut tx, scope, id).await?;
    tx.commit().await.map_err(MetaError::from)?;
    tracing::info!(evaluator = %id, rules = rules.len(), cancelled, "evaluator deleted");
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `GET /evaluators/{evaluator_id}/revisions/{revision}`: a job key may
/// read the revision its grants name, also of a deleted evaluator.
pub async fn revision(
    State(state): State<AppState>,
    actor: Actor,
    Path((id, revision)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let parsed = (id.parse::<EvaluatorId>(), revision.parse::<u32>());
    actor.require(|job| match &parsed {
        (Ok(id), Ok(revision)) => job.grants.allows_evaluator(*id, *revision),
        _ => false,
    })?;
    let (Ok(id), Ok(revision)) = parsed else {
        return Err(ApiError::not_found("evaluator revision"));
    };
    let found = state
        .meta()
        .evaluators()
        .revision(actor.scope(), id, revision, actor.job().is_some())
        .await?
        .ok_or_else(|| ApiError::not_found("evaluator revision"))?;
    Ok(Json(revision_view(&found)).into_response())
}

fn revision_view(revision: &EvaluatorRevision) -> RevisionView<'_> {
    RevisionView {
        evaluator_id: revision.evaluator_id,
        revision: revision.revision,
        name: &revision.name,
        kind: revision.config.kind(),
        config: ConfigOnly(&revision.config),
        provider_credential_id: revision.provider_credential_id,
        feedback_keys: &revision.feedback_keys,
        created_at: revision.created_at,
    }
}

/// `EvaluatorTest`.
#[derive(Deserialize)]
pub struct TestBody {
    #[serde(default)]
    evaluator_id: Option<EvaluatorId>,
    #[serde(default)]
    evaluator: Option<EvaluatorBody>,
    run_id: RunId,
    #[serde(default)]
    trace_id: Option<TraceId>,
    #[serde(default)]
    dataset_id: Option<DatasetId>,
    #[serde(default)]
    example_id: Option<ExampleId>,
    #[serde(default)]
    wait_seconds: Option<u64>,
}

/// How long a dry run waits by default, and at most.
const TEST_WAIT: (u64, u64) = (30, 60);

async fn credential_of(
    state: &AppState,
    scope: &WorkspaceScope,
    id: Option<CredentialId>,
) -> Result<Option<ProviderCredential>, ApiError> {
    match id {
        None => Ok(None),
        Some(id) => state
            .meta()
            .provider_credentials()
            .get(scope, id)
            .await?
            .map(Some)
            .ok_or_else(|| ApiError::not_found("credential")),
    }
}

/// The evaluator a dry run evaluates with.
async fn test_spec(
    state: &AppState,
    scope: &WorkspaceScope,
    body: &mut TestBody,
) -> Result<EvaluatorSpec, ApiError> {
    match (body.evaluator_id, body.evaluator.take()) {
        (Some(id), None) => {
            let stored = state
                .meta()
                .evaluators()
                .get(scope, id)
                .await?
                .ok_or_else(|| ApiError::not_found("evaluator"))?;
            let revision = state
                .meta()
                .evaluators()
                .revision(scope, id, stored.revision, false)
                .await?
                .ok_or_else(|| ApiError::not_found("evaluator"))?;
            let credential = credential_of(state, scope, revision.provider_credential_id).await?;
            Ok(EvaluatorSpec::of_revision(&revision, credential))
        }
        (None, Some(definition)) => {
            let write = definition.into_write()?;
            let credential = credential_of(state, scope, write.provider_credential_id).await?;
            Ok(EvaluatorSpec {
                pinned_credential_id: None,
                source: EvaluatorSource::Inline,
                name: write.name,
                config: write.config,
                feedback_keys: write.feedback_keys,
                credential,
            })
        }
        _ => Err(invalid(
            "evaluator_id",
            "give exactly one of evaluator_id and evaluator",
        )),
    }
}

/// `POST /evaluators/test`: a dry run of one evaluator on one run.
pub async fn test(
    State(state): State<AppState>,
    tenant: Tenant,
    ApiJson(mut body): ApiJson<TestBody>,
) -> Result<Response, ApiError> {
    let scope = tenant.scope();
    let wait = body.wait_seconds.unwrap_or(TEST_WAIT.0);
    if wait > TEST_WAIT.1 {
        return Err(invalid("wait_seconds", "must be at most 60"));
    }
    let spec = test_spec(&state, scope, &mut body).await?;
    let run = state
        .storage()
        .get_run(scope, body.run_id, body.trace_id)
        .await?
        .ok_or_else(|| ApiError::not_found("run"))?;
    let example = match (body.dataset_id, body.example_id) {
        (None, None) => None,
        (Some(dataset_id), Some(example_id)) => {
            state
                .meta()
                .examples()
                .get(scope, dataset_id, example_id, 0, true)
                .await?
                .ok_or_else(|| ApiError::not_found("example"))?;
            Some(ExampleRef {
                dataset_id,
                example_id,
                version: None,
            })
        }
        _ => {
            return Err(invalid(
                "example_id",
                "give both dataset_id and example_id, or neither",
            ));
        }
    };
    let mut target = TargetRun::of(&run.summary, None);
    target.example = example;
    let origin = JobOrigin {
        rule_id: None,
        experiment_id: None,
        priority: Priority::Interactive,
        dry_run: true,
    };
    let key = format!(
        "dry_run:{}:{}",
        spec.key_id(),
        JobId::new_v7().as_uuid().simple()
    );
    let job =
        orrery_eval::jobs::evaluate_run(key, &spec, &target, &origin).map_err(|e| match e {
            EvalError::MissingCredential => ApiError::not_found("credential"),
            other => {
                tracing::error!(error = %other, "a dry run could not be built");
                ApiError::new(ErrorCode::Internal, "internal error")
            }
        })?;
    let enqueued = state
        .queue()
        .enqueue(scope, &[job])
        .await
        .map_err(queue_error)?;
    let id = enqueued
        .first()
        .ok_or_else(|| ApiError::new(ErrorCode::Internal, "internal error"))?
        .id;
    tracing::info!(job = %id, "evaluator dry run queued");
    let deadline = Instant::now() + Duration::from_secs(wait);
    let mut pause = Duration::from_millis(50);
    loop {
        let job = state
            .queue()
            .get(scope, id)
            .await
            .map_err(queue_error)?
            .ok_or_else(|| ApiError::not_found("job"))?;
        if job.status.is_finished() {
            return Ok(Json(job_json(&job)).into_response());
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok((StatusCode::ACCEPTED, Json(job_json(&job))).into_response());
        }
        tokio::time::sleep(pause.min(left)).await;
        pause = (pause * 2).min(Duration::from_millis(500));
    }
}
