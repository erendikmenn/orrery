//! The worker API (`api/openapi.yaml`, tag Worker;
//! `docs/adr/0014-worker-tokens-and-lease-bound-job-keys.md`): eval
//! workers lease jobs (long-polling), extend their leases, and complete or
//! fail them. Every call takes a worker token ([`Worker`]); the lease's
//! holder is the token and the worker's own id, so heartbeats,
//! completions and failures of another fleet or of an earlier attempt are
//! refused (409).

use std::time::Duration;

use axum::Json;
use axum::extract::{Path, State};
use axum::response::{IntoResponse as _, Response};
use orrery_core::error::ValidationError;
use orrery_core::ids::JobId;
use orrery_core::job::JobKind;
use orrery_queue::{Failure, Fence, Holder, LeaseRequest, LeasedJob, Requeue};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::auth::Worker;
use crate::error::ApiError;
use crate::state::AppState;
use crate::v1::extract::{ApiJson, path_id};
use crate::v1::jobs::{job_json, queue_error};

fn invalid(field: &str, message: &str) -> ApiError {
    ApiError::invalid(&ValidationError::new(field, message))
}

/// The holder of a lease of `worker`'s process `worker_id`.
fn holder(worker: &Worker, worker_id: &str) -> Result<Holder, ApiError> {
    Holder::new(worker.0.token(), worker_id).map_err(|e| ApiError::invalid(&e))
}

/// `LeaseRequest`.
#[derive(Deserialize)]
pub struct LeaseBody {
    worker_id: String,
    kinds: Vec<String>,
    #[serde(default = "one")]
    max_jobs: u32,
    #[serde(default = "twenty")]
    wait_seconds: u64,
    #[serde(default = "sixty")]
    lease_seconds: u64,
}

const fn one() -> u32 {
    1
}

const fn twenty() -> u64 {
    20
}

const fn sixty() -> u64 {
    60
}

/// The `LeasedJob` schema: the job, its lease's expiry and its key.
fn leased_json(leased: &LeasedJob) -> Value {
    let mut job = job_json(&leased.job);
    if let Value::Object(fields) = &mut job {
        fields.insert(
            "job_key".to_owned(),
            Value::from(leased.key.to_key_string().expose().as_str()),
        );
    }
    job
}

/// `POST /worker/jobs/lease`: long-polls for jobs of the kinds the worker
/// runs.
pub async fn lease(
    State(state): State<AppState>,
    worker: Worker,
    ApiJson(body): ApiJson<LeaseBody>,
) -> Result<Response, ApiError> {
    let kinds = body
        .kinds
        .iter()
        .map(|kind| JobKind::new(kind).map_err(|_| invalid("kinds", "must be job kinds")))
        .collect::<Result<Vec<_>, _>>()?;
    let request = LeaseRequest {
        holder: holder(&worker, &body.worker_id)?,
        kinds,
        max_jobs: body.max_jobs,
        lease_for: Duration::from_secs(body.lease_seconds),
        wait: Duration::from_secs(body.wait_seconds),
    };
    let leased = state.queue().lease(&request).await.map_err(queue_error)?;
    for job in &leased {
        tracing::debug!(job = %job.job.id, kind = %job.job.kind, attempt = job.job.attempts, "job leased");
    }
    let jobs: Vec<Value> = leased.iter().map(leased_json).collect();
    let mut response = Json(json!({ "jobs": jobs })).into_response();
    // Job keys are bearer secrets: never cached on the way.
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    Ok(response)
}

/// The lease fields every worker call names.
#[derive(Deserialize)]
pub struct LeaseRef {
    worker_id: String,
    attempt: u32,
}

impl LeaseRef {
    fn fence(&self, worker: &Worker, job_id: &str) -> Result<Fence, ApiError> {
        if self.attempt == 0 {
            return Err(invalid("attempt", "must be at least 1"));
        }
        Ok(Fence {
            job_id: path_id::<JobId>(job_id, "job")?,
            holder: holder(worker, &self.worker_id)?,
            attempt: self.attempt,
        })
    }
}

/// `LeaseHeartbeat`.
#[derive(Deserialize)]
pub struct HeartbeatBody {
    #[serde(flatten)]
    lease: LeaseRef,
    #[serde(default = "sixty")]
    extend_seconds: u64,
}

/// `POST /worker/jobs/{job_id}/heartbeat`: extends the lease.
pub async fn heartbeat(
    State(state): State<AppState>,
    worker: Worker,
    Path(job_id): Path<String>,
    ApiJson(body): ApiJson<HeartbeatBody>,
) -> Result<Response, ApiError> {
    let fence = body.lease.fence(&worker, &job_id)?;
    if !(10..=600).contains(&body.extend_seconds) {
        return Err(invalid("extend_seconds", "must be 10 to 600"));
    }
    let until = state
        .queue()
        .heartbeat(&fence, Duration::from_secs(body.extend_seconds))
        .await
        .map_err(queue_error)?;
    Ok(Json(json!({ "locked_until": until })).into_response())
}

/// `JobCompletion`.
#[derive(Deserialize)]
pub struct CompleteBody {
    #[serde(flatten)]
    lease: LeaseRef,
    result: Map<String, Value>,
}

/// `POST /worker/jobs/{job_id}/complete`: the job succeeded.
pub async fn complete(
    State(state): State<AppState>,
    worker: Worker,
    Path(job_id): Path<String>,
    ApiJson(body): ApiJson<CompleteBody>,
) -> Result<Response, ApiError> {
    let fence = body.lease.fence(&worker, &job_id)?;
    let job = super::experiment_runner::runner(&state)
        .complete(&fence, &Value::Object(body.result))
        .await
        .map_err(super::experiment_runner::error)?;
    tracing::info!(job = %job.id, kind = %job.kind, attempt = job.attempts, "job succeeded");
    Ok(Json(job_json(&job)).into_response())
}

/// `JobFailure`.
#[derive(Deserialize)]
pub struct FailBody {
    #[serde(flatten)]
    lease: LeaseRef,
    error: String,
    retryable: bool,
    #[serde(default)]
    retry_after_seconds: Option<u64>,
    /// `job` (the default): the job's own failure, which consumes its
    /// attempt; `orrery_unavailable`: orrery could not answer the worker,
    /// which requeues the job without consuming one (ADR 0039).
    #[serde(default)]
    cause: Option<String>,
}

/// `POST /worker/jobs/{job_id}/fail`: the attempt failed; the job is
/// queued again after its backoff when it may succeed later, else failed.
pub async fn fail(
    State(state): State<AppState>,
    worker: Worker,
    Path(job_id): Path<String>,
    ApiJson(body): ApiJson<FailBody>,
) -> Result<Response, ApiError> {
    let fence = body.lease.fence(&worker, &job_id)?;
    if body.error.is_empty() || body.error.len() > orrery_queue::MAX_ERROR_LEN {
        return Err(invalid("error", "must be 1 to 2048 bytes"));
    }
    if body.retry_after_seconds.is_some_and(|s| s > 3_600) {
        return Err(invalid("retry_after_seconds", "must be at most 3600"));
    }
    let orrery_side = match body.cause.as_deref() {
        None | Some("job") => false,
        Some("orrery_unavailable") => true,
        Some(_) => return Err(invalid("cause", "must be job or orrery_unavailable")),
    };
    if orrery_side {
        let requeue = Requeue {
            error: body.error,
            retry_after: body.retry_after_seconds.map(Duration::from_secs),
        };
        let job = state
            .queue()
            .requeue(&fence, &requeue)
            .await
            .map_err(queue_error)?;
        tracing::info!(
            job = %job.id,
            kind = %job.kind,
            attempt = job.attempts,
            requeues = job.requeues,
            status = job.status.as_str(),
            "job requeued: orrery could not answer its worker"
        );
        return Ok(Json(job_json(&job)).into_response());
    }
    let failure = Failure {
        error: body.error,
        retryable: body.retryable,
        retry_after: body.retry_after_seconds.map(Duration::from_secs),
    };
    let job = super::experiment_runner::runner(&state)
        .fail(&fence, &failure)
        .await
        .map_err(super::experiment_runner::error)?;
    tracing::info!(
        job = %job.id,
        kind = %job.kind,
        attempt = job.attempts,
        retryable = failure.retryable,
        status = job.status.as_str(),
        "job attempt failed"
    );
    Ok(Json(job_json(&job)).into_response())
}
