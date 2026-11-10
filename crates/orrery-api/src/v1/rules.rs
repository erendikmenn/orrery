//! Evaluator rules (`api/openapi.yaml`, tag Evaluator rules;
//! `docs/architecture.md` sections 5.4 and 10,
//! `docs/adr/0016-evaluator-revisions-rules-and-the-rule-scheduler.md`):
//! create, read, replace and delete rules, start their backfills, and
//! read their statistics. The rule scheduler of the `worker` role scans
//! them; nothing here enqueues jobs.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse as _, Response};
use orrery_core::error::ValidationError;
use orrery_core::evaluator::MAX_NAME_LEN;
use orrery_core::filter::RunFilter;
use orrery_core::ids::{DatasetId, EvaluatorId, ProjectId, RuleId, WorkspaceScope};
use orrery_core::page::{DEFAULT_PAGE_SIZE, validate_limit};
use orrery_core::rule::{
    DEFAULT_GRACE_SECONDS, MAX_GRACE_SECONDS, RuleTarget, RuleTargetKind, validate_filter,
    validate_sampling_rate,
};
use orrery_core::time::Timestamp;
use orrery_meta::{
    Backfill, EvaluatorRules, MetaError, RULE_DATASET_CONSTRAINT, RULE_EVALUATOR_CONSTRAINT,
    RULE_PROJECT_CONSTRAINT, Rule, RuleFilter, RuleWrite,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::auth::Tenant;
use crate::error::ApiError;
use crate::langsmith::request::QueryParams;
use crate::state::AppState;
use crate::v1::extract::{ApiJson, path_id};
use crate::v1::jobs::queue_error;

/// The longest range a backfill may cover: the accepted window of run
/// start times.
const MAX_BACKFILL_DAYS: i64 = 400;

fn invalid(field: &str, message: &str) -> ApiError {
    ApiError::invalid(&ValidationError::new(field, message))
}

/// The `RuleBackfill` schema.
fn backfill_json(backfill: &Backfill) -> Value {
    json!({
        "start_time": backfill.from,
        "end_time": backfill.to,
        "status": backfill.status.as_str(),
        "runs_scanned": backfill.runs_scanned,
        "jobs_enqueued": backfill.jobs_enqueued,
        "started_at": backfill.started_at,
        "finished_at": backfill.finished_at,
        "stop_reason": backfill.stop_reason,
    })
}

/// The `EvaluatorRule` schema.
pub fn rule_json(rule: &Rule) -> Value {
    json!({
        "id": rule.id,
        "name": rule.name,
        "evaluator_id": rule.evaluator_id,
        "enabled": rule.enabled,
        "target_kind": rule.target.kind().as_str(),
        "project_id": rule.target.project_id(),
        "dataset_id": rule.target.dataset_id(),
        "filter": rule.filter,
        "sampling_rate": rule.sampling_rate,
        "grace_seconds": rule.grace_seconds,
        "watermark": rule.fresh.received_at,
        "backfill": rule.backfill.as_ref().map(backfill_json),
        "created_at": rule.created_at,
        "updated_at": rule.updated_at,
    })
}

const fn yes() -> bool {
    true
}

const fn one() -> f64 {
    1.0
}

const fn default_grace() -> u32 {
    DEFAULT_GRACE_SECONDS
}

/// `EvaluatorRuleWrite`.
#[derive(Deserialize)]
pub struct RuleBody {
    name: String,
    evaluator_id: EvaluatorId,
    #[serde(default = "yes")]
    enabled: bool,
    target_kind: RuleTargetKind,
    #[serde(default)]
    project_id: Option<ProjectId>,
    #[serde(default)]
    dataset_id: Option<DatasetId>,
    #[serde(default)]
    filter: Option<RunFilter>,
    #[serde(
        default = "one",
        deserialize_with = "orrery_core::json::deserialize_f64"
    )]
    sampling_rate: f64,
    #[serde(default = "default_grace")]
    grace_seconds: u32,
}

impl RuleBody {
    /// The checked write, its target live in the workspace.
    async fn into_write(
        self,
        state: &AppState,
        scope: &WorkspaceScope,
    ) -> Result<RuleWrite, ApiError> {
        if self.name.trim().is_empty()
            || self.name.len() > MAX_NAME_LEN
            || self.name.chars().any(char::is_control)
        {
            return Err(invalid(
                "name",
                "must be 1 to 256 bytes without control characters",
            ));
        }
        validate_sampling_rate(self.sampling_rate).map_err(|e| ApiError::invalid(&e))?;
        if self.grace_seconds > MAX_GRACE_SECONDS {
            return Err(invalid("grace_seconds", "must be 0 to 3600"));
        }
        if let Some(filter) = &self.filter {
            validate_filter(filter).map_err(|e| ApiError::invalid(&e))?;
        }
        let target = match (self.target_kind, self.project_id, self.dataset_id) {
            (RuleTargetKind::Project | RuleTargetKind::Experiment, Some(project), None) => {
                let found = state
                    .meta()
                    .projects()
                    .get(scope, project)
                    .await?
                    .ok_or_else(|| ApiError::not_found("project"))?;
                if self.target_kind == RuleTargetKind::Experiment {
                    if !found.is_experiment() {
                        return Err(invalid("project_id", "must be an experiment"));
                    }
                    RuleTarget::Experiment(project)
                } else {
                    RuleTarget::Project(project)
                }
            }
            (RuleTargetKind::Dataset, None, Some(dataset)) => {
                state
                    .meta()
                    .datasets()
                    .get(scope, dataset)
                    .await?
                    .ok_or_else(|| ApiError::not_found("dataset"))?;
                RuleTarget::Dataset(dataset)
            }
            (RuleTargetKind::Dataset, _, _) => {
                return Err(invalid(
                    "dataset_id",
                    "a dataset rule names a dataset_id and no project_id",
                ));
            }
            _ => {
                return Err(invalid(
                    "project_id",
                    "project and experiment rules name a project_id and no dataset_id",
                ));
            }
        };
        Ok(RuleWrite {
            name: self.name,
            evaluator_id: self.evaluator_id,
            enabled: self.enabled,
            target,
            filter: self.filter,
            sampling_rate: self.sampling_rate,
            grace_seconds: self.grace_seconds,
        })
    }
}

/// A write that the store refused.
fn stored(error: MetaError) -> ApiError {
    if error.violates(RULE_EVALUATOR_CONSTRAINT) {
        ApiError::not_found("evaluator")
    } else if error.violates(RULE_PROJECT_CONSTRAINT) {
        ApiError::not_found("project")
    } else if error.violates(RULE_DATASET_CONSTRAINT) {
        ApiError::not_found("dataset")
    } else {
        error.into()
    }
}

fn query_id<T: std::str::FromStr>(
    params: &QueryParams,
    field: &str,
) -> Result<Option<T>, ApiError> {
    params
        .get(field)
        .map(|text| text.parse().map_err(|_| invalid(field, "must be a UUID")))
        .transpose()
}

/// `GET /evaluator-rules`.
pub async fn list(
    State(state): State<AppState>,
    tenant: Tenant,
    params: QueryParams,
) -> Result<Response, ApiError> {
    let filter = RuleFilter {
        project_id: query_id(&params, "project_id")?,
        dataset_id: query_id(&params, "dataset_id")?,
        evaluator_id: query_id(&params, "evaluator_id")?,
    };
    let limit: u32 = params
        .get("limit")
        .map(|text| {
            text.parse()
                .map_err(|_| invalid("limit", "must be a number"))
        })
        .transpose()?
        .unwrap_or(DEFAULT_PAGE_SIZE);
    let limit = validate_limit(limit)?;
    let (rules, next_cursor) = state
        .meta()
        .evaluator_rules()
        .list(tenant.scope(), filter, limit, params.get("cursor"))
        .await?;
    let items: Vec<Value> = rules.iter().map(rule_json).collect();
    Ok(Json(json!({"items": items, "next_cursor": next_cursor})).into_response())
}

/// `POST /evaluator-rules`.
pub async fn create(
    State(state): State<AppState>,
    tenant: Tenant,
    ApiJson(body): ApiJson<RuleBody>,
) -> Result<Response, ApiError> {
    let write = body.into_write(&state, tenant.scope()).await?;
    let rule = state
        .meta()
        .evaluator_rules()
        .create(tenant.scope(), &write)
        .await
        .map_err(stored)?;
    tracing::info!(rule = %rule.id, target = rule.target.kind().as_str(), "evaluator rule created");
    Ok((StatusCode::CREATED, Json(rule_json(&rule))).into_response())
}

async fn rule(state: &AppState, scope: &WorkspaceScope, id: &str) -> Result<Rule, ApiError> {
    let id: RuleId = path_id(id, "rule")?;
    state
        .meta()
        .evaluator_rules()
        .get(scope, id)
        .await?
        .ok_or_else(|| ApiError::not_found("rule"))
}

/// `GET /evaluator-rules/{rule_id}`.
pub async fn get(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let rule = rule(&state, tenant.scope(), &id).await?;
    Ok(Json(rule_json(&rule)).into_response())
}

/// `PUT /evaluator-rules/{rule_id}`.
pub async fn replace(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<RuleBody>,
) -> Result<Response, ApiError> {
    let id: RuleId = path_id(&id, "rule")?;
    let write = body.into_write(&state, tenant.scope()).await?;
    let rule = state
        .meta()
        .evaluator_rules()
        .replace(tenant.scope(), id, &write)
        .await
        .map_err(stored)?
        .ok_or_else(|| ApiError::not_found("rule"))?;
    tracing::info!(rule = %rule.id, enabled = rule.enabled, "evaluator rule replaced");
    Ok(Json(rule_json(&rule)).into_response())
}

/// `DELETE /evaluator-rules/{rule_id}`: the rule and its queued jobs, in
/// one transaction.
pub async fn delete(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let id: RuleId = path_id(&id, "rule")?;
    let scope = tenant.scope();
    let mut tx = state.meta().pool().begin().await.map_err(MetaError::from)?;
    if !EvaluatorRules::lock_with(&mut tx, scope, id).await? {
        return Err(ApiError::not_found("rule"));
    }
    let cancelled = orrery_queue::cancel_rule_jobs_with(&mut tx, scope, &[id])
        .await
        .map_err(queue_error)?;
    EvaluatorRules::delete_with(&mut tx, scope, id).await?;
    tx.commit().await.map_err(MetaError::from)?;
    tracing::info!(rule = %id, cancelled, "evaluator rule deleted");
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `RuleBackfillRequest`.
#[derive(Deserialize)]
pub struct BackfillBody {
    start_time: Timestamp,
    #[serde(default)]
    end_time: Option<Timestamp>,
}

/// `POST /evaluator-rules/{rule_id}/backfill`.
pub async fn backfill(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<BackfillBody>,
) -> Result<Response, ApiError> {
    let id: RuleId = path_id(&id, "rule")?;
    let now = Timestamp::now();
    let end = body.end_time.unwrap_or(now);
    if end > now {
        return Err(invalid("end_time", "must not be in the future"));
    }
    if body.start_time >= end {
        return Err(invalid("start_time", "must be before end_time"));
    }
    if end.micros_since(body.start_time) > MAX_BACKFILL_DAYS * 86_400_000_000 {
        return Err(invalid("start_time", "the range may span at most 400 days"));
    }
    let rule = state
        .meta()
        .evaluator_rules()
        .start_backfill(tenant.scope(), id, body.start_time, end)
        .await
        .map_err(stored)?
        .ok_or_else(|| ApiError::not_found("rule"))?;
    tracing::info!(rule = %rule.id, "evaluator rule backfill started");
    Ok((StatusCode::ACCEPTED, Json(rule_json(&rule))).into_response())
}

/// `GET /evaluator-rules/{rule_id}/stats`.
pub async fn stats(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let rule = rule(&state, tenant.scope(), &id).await?;
    let jobs = state
        .queue()
        .rule_stats(tenant.scope(), rule.id)
        .await
        .map_err(queue_error)?;
    let lag_ms = Timestamp::now().micros_since(rule.fresh.received_at).max(0) / 1_000;
    Ok(Json(json!({
        "rule_id": rule.id,
        "jobs": {
            "queued": jobs.queued,
            "leased": jobs.leased,
            "succeeded": jobs.succeeded,
            "failed": jobs.failed,
            "cancelled": jobs.cancelled,
        },
        "queued_backfill_jobs": jobs.queued_backfill,
        "runs_scanned": rule.runs_scanned,
        "jobs_enqueued": rule.jobs_enqueued,
        "last_tick_at": rule.last_tick_at,
        "watermark": rule.fresh.received_at,
        "watermark_lag_ms": lag_ms,
        "settle_watermark": rule.settle.received_at,
        "last_error": rule.last_error,
        "last_error_at": rule.last_error_at,
        "last_job_error": jobs.last_error,
        "last_job_error_at": jobs.last_error_at,
        "backfill": rule.backfill.as_ref().map(backfill_json),
    }))
    .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rate goes through the token helper. This build has
    /// `float_roundtrip`, so its rounding is pinned in orrery-core; the
    /// refusal names the helper.
    #[test]
    fn the_sampling_rate_is_read_from_its_token() {
        let Err(err) = crate::v1::extract::decode_json::<RuleBody>(br#"{"sampling_rate":1e400}"#)
        else {
            panic!("1e400 was read");
        };
        let said = format!("{} {:?}", err.message, err.details);
        assert!(said.contains("number must be finite"), "{said}");
    }
}
