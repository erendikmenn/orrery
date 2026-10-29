//! Creation and lifecycle of orrery-runner experiments (ADR 0017).

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse as _, Response},
};
use orrery_core::{
    dataset::{VersionRef, check_tag},
    error::{ErrorCode, ValidationError},
    ids::{DatasetId, EvaluatorId, ProjectId, WorkspaceScope},
    runner::{self, ExperimentTarget, PinnedEvaluator, RunnerSettings},
    time::Timestamp,
};
use orrery_eval::{EvalError, runner::ExperimentRunner};
use orrery_meta::{ExperimentDataset, NewProject, NewRunner};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::{
    auth::Tenant,
    error::ApiError,
    state::AppState,
    v1::extract::{ApiJson, path_id},
};

fn invalid(field: &str, message: &str) -> ApiError {
    ApiError::invalid(&ValidationError::new(field, message))
}

/// The shared orchestrator of API calls and worker completions.
pub fn runner(state: &AppState) -> ExperimentRunner {
    ExperimentRunner::new(state.meta().clone(), state.queue().clone())
}

/// Public structured errors without payloads or database details.
pub fn error(error: EvalError) -> ApiError {
    match error {
        EvalError::Queue(error) => super::jobs::queue_error(error),
        EvalError::Meta(error) if error.violates(orrery_meta::PROJECT_NAME_CONSTRAINT) => {
            ApiError::new(
                ErrorCode::Conflict,
                "a project of the workspace has this name",
            )
        }
        EvalError::Meta(error) => error.into(),
        EvalError::Storage(error) => error.into(),
        EvalError::MissingEvaluator => ApiError::not_found("evaluator"),
        EvalError::MissingCredential => ApiError::not_found("credential"),
        EvalError::Invalid(message) => invalid("experiment", message),
    }
}

/// The `ExperimentCreate` contract.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateBody {
    dataset_id: DatasetId,
    target: ExperimentTarget,
    name: Option<String>,
    description: Option<String>,
    dataset_version: Option<i64>,
    dataset_tag: Option<String>,
    as_of: Option<Timestamp>,
    splits: Option<Vec<String>>,
    #[serde(default)]
    evaluator_ids: Vec<EvaluatorId>,
    #[serde(default = "one")]
    repetitions: u32,
    #[serde(default = "concurrency")]
    max_concurrency: u32,
    #[serde(default)]
    metadata: Map<String, Value>,
}
const fn one() -> u32 {
    1
}
const fn concurrency() -> u32 {
    runner::DEFAULT_CONCURRENCY
}

impl CreateBody {
    fn validate(&self) -> Result<(), ApiError> {
        self.target.validate()?;
        runner::validate_evaluators(&self.evaluator_ids)?;
        if let Some(name) = &self.name {
            runner::validate_name(name)?;
        }
        if self
            .description
            .as_ref()
            .is_some_and(|description| description.contains('\0'))
        {
            return Err(invalid("description", "must not contain NUL"));
        }
        Ok(())
    }

    fn version(&self) -> Result<VersionRef, ApiError> {
        if usize::from(self.dataset_version.is_some())
            + usize::from(self.dataset_tag.is_some())
            + usize::from(self.as_of.is_some())
            > 1
        {
            return Err(invalid(
                "dataset_version",
                "give at most one of dataset_version, dataset_tag and as_of",
            ));
        }
        if let Some(version) = self.dataset_version {
            if version < 1 {
                return Err(invalid("dataset_version", "must be at least 1"));
            }
            return Ok(VersionRef::Number(version));
        }
        if let Some(tag) = &self.dataset_tag {
            check_tag("dataset_tag", tag)?;
            return Ok(VersionRef::Tag(tag.clone()));
        }
        Ok(self.as_of.map_or(VersionRef::Latest, VersionRef::AsOf))
    }
}

async fn pin_evaluators(
    state: &AppState,
    scope: &WorkspaceScope,
    ids: &[EvaluatorId],
) -> Result<Vec<PinnedEvaluator>, ApiError> {
    let mut evaluators = Vec::with_capacity(ids.len());
    for &id in ids {
        let evaluator = state
            .meta()
            .evaluators()
            .get(scope, id)
            .await?
            .ok_or_else(|| ApiError::not_found("evaluator"))?;
        evaluators.push(PinnedEvaluator {
            evaluator_id: evaluator.id,
            revision: evaluator.revision,
            name: evaluator.name,
            feedback_keys: evaluator.feedback_keys,
        });
    }
    Ok(evaluators)
}

/// POST /experiments: validate and pin before opening the creation transaction.
pub async fn create(
    State(state): State<AppState>,
    tenant: Tenant,
    ApiJson(body): ApiJson<CreateBody>,
) -> Result<Response, ApiError> {
    body.validate()?;
    let version = body.version()?;
    let settings = RunnerSettings {
        repetitions: body.repetitions,
        max_concurrency: body.max_concurrency,
        splits: body.splits,
    }
    .validate()?;
    let scope = tenant.scope();
    let dataset = state
        .meta()
        .datasets()
        .get(scope, body.dataset_id)
        .await?
        .ok_or_else(|| ApiError::not_found("dataset"))?;
    let version = state
        .meta()
        .datasets()
        .resolve(scope, dataset.id, &version)
        .await?
        .ok_or_else(|| ApiError::not_found("dataset version"))?
        .version;
    if version == 0 {
        return Err(invalid(
            "dataset_version",
            "the dataset must have an existing version",
        ));
    }
    if let Some((id, _)) = body.target.llm() {
        state
            .meta()
            .provider_credentials()
            .get(scope, id)
            .await?
            .ok_or_else(|| ApiError::not_found("credential"))?;
    }
    let evaluators = pin_evaluators(&state, scope, &body.evaluator_ids).await?;
    let examples = state
        .meta()
        .experiment_runners()
        .count_examples(scope, dataset.id, version, settings.splits.as_deref())
        .await?;
    let planned_runs = examples
        .checked_mul(u64::from(settings.repetitions))
        .filter(|count| i64::try_from(*count).is_ok())
        .ok_or_else(|| invalid("repetitions", "the planned run count is too large"))?;
    let id = ProjectId::new_v7();
    let project = NewProject {
        id: Some(id),
        name: body
            .name
            .unwrap_or_else(|| runner::default_name(&dataset.name, &id.to_string())),
        description: body.description,
        extra: Map::from_iter([("metadata".to_owned(), Value::Object(body.metadata))]),
        experiment: Some(ExperimentDataset {
            dataset_id: dataset.id,
            version: Some(version),
        }),
        ..NewProject::default()
    };
    let config = NewRunner {
        project_id: id,
        dataset_id: dataset.id,
        dataset_version: version,
        splits: settings.splits,
        target: body.target,
        evaluators,
        repetitions: settings.repetitions,
        max_concurrency: settings.max_concurrency,
        planned_runs,
    };
    let project = runner(&state)
        .create(scope, project, &config)
        .await
        .map_err(error)?;
    let mut items = super::experiments::experiments_json(
        &state,
        scope,
        &[project],
        &std::collections::HashMap::default(),
    )
    .await?;
    tracing::info!(experiment = %id, planned_runs, "experiment created");
    Ok((
        StatusCode::ACCEPTED,
        Json(items.pop().unwrap_or_else(|| json!({}))),
    )
        .into_response())
}

/// POST /experiments/{id}/cancel.
pub async fn cancel(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let project: ProjectId = path_id(&id, "experiment")?;
    super::experiments::experiment(&state, tenant.scope(), project).await?;
    runner(&state)
        .cancel(tenant.scope(), project)
        .await
        .map_err(error)?;
    super::experiments::get(State(state), tenant, Path(id)).await
}

/// POST /experiments/{id}/retry.
pub async fn retry(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let project: ProjectId = path_id(&id, "experiment")?;
    super::experiments::experiment(&state, tenant.scope(), project).await?;
    runner(&state)
        .retry(tenant.scope(), project)
        .await
        .map_err(error)?;
    super::experiments::get(State(state), tenant, Path(id)).await
}
