//! The LLM proxy (`POST /api/v1/worker/llm/chat/completions`;
//! `docs/adr/0013-an-orrery-side-llm-proxy-keeps-provider-keys-in-rust.md`).
//!
//! A leased job's key calls the model its grants name with the credential
//! they name: orrery reserves the call in the credential's rate-limit
//! buckets (the lease's reservation for the first call), decrypts the
//! secret for this call only, sends the request through the egress-checked
//! client, settles the buckets with the provider's usage and adds it to
//! the job, and answers with the provider's JSON as is. Prompts,
//! completions and keys are never logged, stored or traced: log lines and
//! metrics carry the job, the outcome, the status and the token counts.

use std::time::Duration;

use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::{IntoResponse as _, Response};
use bytes::Bytes;
use orrery_core::error::{ErrorCode, ValidationError};
use orrery_core::ids::{CredentialId, WorkspaceScope};
use orrery_core::metrics::{CallerLabels, LlmCallLabels, metrics};
use orrery_core::time::Timestamp;
use orrery_llm::{CallError, ChatCall, ProviderAnswer, reported_usage};
use orrery_queue::{CallReservation, CallUsage, JobAccess, QueueError};
use serde_json::{Map, Value};

use crate::auth::Actor;
use crate::error::ApiError;
use crate::state::AppState;
use crate::v1::credentials::{keys, undecryptable};

/// The largest request body.
pub const MAX_REQUEST_BYTES: usize = 4 * 1024 * 1024;
/// The wait asked of the worker when a provider's 429 names none.
const DEFAULT_RETRY_AFTER: Duration = Duration::from_secs(5);

fn invalid(field: &str, message: &str) -> ApiError {
    ApiError::invalid(&ValidationError::new(field, message))
}

fn forbidden(message: &str) -> ApiError {
    ApiError::new(ErrorCode::Forbidden, message)
}

/// Counts a call by outcome.
fn count(outcome: &'static str) {
    metrics()
        .llm_calls
        .get_or_create(&LlmCallLabels {
            caller: "proxy",
            outcome,
        })
        .inc();
}

/// An error response with `Retry-After` (whole seconds, at least 1).
fn retry_later(error: ApiError, after: Duration) -> Response {
    let mut response = error.into_response();
    let seconds = after.as_secs() + u64::from(after.subsec_nanos() > 0);
    response
        .headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from(seconds.max(1)));
    response
}

/// Reads the request: a JSON object of at most [`MAX_REQUEST_BYTES`] with
/// messages, without streaming, whose model (the job's by default) is
/// the job's.
async fn request_body(headers: &HeaderMap, body: Body, model: &str) -> Result<Bytes, ApiError> {
    let json = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            let essence = v.split(';').next().unwrap_or_default().trim();
            essence.eq_ignore_ascii_case("application/json")
        });
    if !json {
        return Err(ApiError::new(
            ErrorCode::UnsupportedMediaType,
            "the body must be JSON (Content-Type: application/json)",
        ));
    }
    let bytes = axum::body::to_bytes(body, MAX_REQUEST_BYTES)
        .await
        .map_err(|_| {
            ApiError::new(
                ErrorCode::PayloadTooLarge,
                format!("the body must be at most {MAX_REQUEST_BYTES} bytes"),
            )
        })?;
    let mut request: Map<String, Value> = crate::v1::extract::decode_json(&bytes)?;
    match request.get("stream") {
        None | Some(Value::Bool(false) | Value::Null) => {}
        Some(_) => return Err(invalid("stream", "streaming is not supported; send false")),
    }
    if request
        .get("messages")
        .and_then(Value::as_array)
        .is_none_or(Vec::is_empty)
    {
        return Err(invalid("messages", "must be a non-empty array"));
    }
    match request.get("model") {
        None | Some(Value::Null) => {
            request.insert("model".to_owned(), Value::from(model));
        }
        Some(Value::String(given)) if given == model => {}
        Some(_) => return Err(forbidden("the job key allows only its job's model")),
    }
    serde_json::to_vec(&Value::Object(request))
        .map(Bytes::from)
        .map_err(|_| ApiError::new(ErrorCode::Internal, "internal error"))
}

/// `POST /worker/llm/chat/completions`.
pub async fn chat_completions(
    State(state): State<AppState>,
    actor: Actor,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, Response> {
    let job = actor
        .job()
        .ok_or_else(|| forbidden("only a leased job's key may call the LLM proxy").into_response())?
        .clone();
    let grant = job
        .grants
        .llm
        .clone()
        .ok_or_else(|| forbidden("the job key does not allow LLM calls").into_response())?;
    let body = request_body(&headers, body, &grant.model)
        .await
        .map_err(axum::response::IntoResponse::into_response)?;
    let wrapper = keys(&state).map_err(axum::response::IntoResponse::into_response)?;
    let client = state.byok().client.clone().ok_or_else(|| {
        ApiError::new(
            ErrorCode::Unavailable,
            "the LLM client is unavailable (no TLS root certificates)",
        )
        .into_response()
    })?;

    let reservation = match state.queue().begin_call(&job).await {
        Ok(reservation) => reservation,
        Err(QueueError::RateLimited { retry_after }) => {
            count("rate_limited");
            return Err(retry_later(
                ApiError::new(
                    ErrorCode::Overloaded,
                    "the credential's rate limit has no room for this call yet",
                ),
                retry_after,
            ));
        }
        Err(QueueError::LeaseLost) => {
            return Err(
                ApiError::new(ErrorCode::Unauthorized, "the job's lease has ended").into_response(),
            );
        }
        Err(error) => return Err(crate::v1::jobs::queue_error(error).into_response()),
    };

    let usable = match state
        .meta()
        .provider_credentials()
        .decrypt(actor.scope(), grant.credential_id, wrapper)
        .await
    {
        Ok(Some(usable)) => usable,
        Ok(None) => {
            settle(&state, &job, &reservation, CallUsage::None).await;
            count("credential_unusable");
            return Err(ApiError::new(
                ErrorCode::Unprocessable,
                "the job's provider credential no longer exists",
            )
            .into_response());
        }
        Err(orrery_meta::MetaError::Encryption(_)) => {
            settle(&state, &job, &reservation, CallUsage::None).await;
            count("credential_unusable");
            return Err(undecryptable().into_response());
        }
        Err(error) => {
            settle(&state, &job, &reservation, CallUsage::None).await;
            return Err(ApiError::from(error).into_response());
        }
    };
    let base = url::Url::parse(&usable.credential.base_url).map_err(|_| {
        ApiError::new(
            ErrorCode::Unprocessable,
            "the credential's base URL is invalid",
        )
        .into_response()
    })?;
    let answer = client
        .chat_completion(ChatCall {
            base_url: &base,
            api_key: &usable.api_key,
            extra_headers: &usable.credential.extra_headers,
            body,
        })
        .await;
    let credential = usable.credential.id;
    drop(usable);
    touch(&state, *actor.scope(), credential);
    match answer {
        Ok(answer) => answered(&state, &job, &reservation, answer).await,
        Err(error) => Err(failed(&state, &job, &reservation, &error).await),
    }
}

/// Settles a call's reservation; a failure is logged (the reservation then
/// stands until the bucket refills).
async fn settle(
    state: &AppState,
    job: &JobAccess,
    reservation: &CallReservation,
    usage: CallUsage,
) {
    if let Err(error) = state.queue().finish_call(reservation, usage).await {
        tracing::warn!(job = %job.job_id, error = %error, "settling an LLM call's rate limits failed");
    }
}

/// Records that the credential was used, in the background.
pub fn touch(state: &AppState, scope: WorkspaceScope, credential: CredentialId) {
    let meta = state.meta().clone();
    tokio::spawn(async move {
        if let Err(error) = meta
            .provider_credentials()
            .touch(&scope, credential, Timestamp::now())
            .await
        {
            tracing::debug!(error = %error, "recording a credential's last use failed");
        }
    });
}

/// The provider answered: its JSON as is for 2xx, else an error that says
/// whether a retry may help.
async fn answered(
    state: &AppState,
    job: &JobAccess,
    reservation: &CallReservation,
    answer: ProviderAnswer,
) -> Result<Response, Response> {
    orrery_core::failpoint::crash(orrery_core::failpoint::PROXY_PROVIDER_ANSWERED_BEFORE_SETTLE);
    metrics()
        .llm_call_duration
        .get_or_create(&CallerLabels { caller: "proxy" })
        .observe(answer.latency.as_secs_f64());
    let status = answer.status;
    if (200..300).contains(&status) {
        let usage = match reported_usage(&answer.body) {
            Some((prompt_tokens, completion_tokens)) => CallUsage::Reported {
                prompt_tokens,
                completion_tokens,
            },
            None => CallUsage::Unknown,
        };
        settle(state, job, reservation, usage).await;
        count("ok");
        let (prompt, completion) = match usage {
            CallUsage::Reported {
                prompt_tokens,
                completion_tokens,
            } => (prompt_tokens, completion_tokens),
            _ => (0, 0),
        };
        tracing::info!(
            job = %job.job_id,
            status,
            latency_ms = answer.latency.as_millis(),
            prompt_tokens = prompt,
            completion_tokens = completion,
            "LLM call proxied"
        );
        let mut response = Response::new(Body::from(answer.body));
        let headers = response.headers_mut();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return Ok(response);
    }
    // The provider refused before generating anything: the tokens come
    // back, the call counts.
    settle(
        state,
        job,
        reservation,
        CallUsage::Reported {
            prompt_tokens: 0,
            completion_tokens: 0,
        },
    )
    .await;
    tracing::info!(job = %job.job_id, status, "the provider refused an LLM call");
    Err(refused(status, answer.retry_after))
}

/// The answer to a provider's refusal: its status in the details, never
/// its body; 429 and 5xx are retryable.
fn refused(status: u16, retry_after: Option<Duration>) -> Response {
    let mut details = Map::new();
    details.insert("provider_status".to_owned(), Value::from(status));
    match status {
        429 => {
            count("provider_rate_limited");
            retry_later(
                ApiError::new(
                    ErrorCode::Overloaded,
                    "the provider is rate limiting; retry later",
                )
                .with_details(details),
                retry_after.unwrap_or(DEFAULT_RETRY_AFTER),
            )
        }
        500..=599 => {
            count("provider_error");
            let error = ApiError::new(
                ErrorCode::BadGateway,
                format!("the provider answered {status}; retry later"),
            )
            .with_details(details);
            match retry_after {
                Some(after) => retry_later(error, after),
                None => error.into_response(),
            }
        }
        300..=399 => {
            count("redirected");
            ApiError::new(
                ErrorCode::BadGateway,
                "the provider redirected the call; redirects are not followed",
            )
            .with_details(details)
            .into_response()
        }
        _ => {
            count("provider_rejected");
            ApiError::new(
                ErrorCode::Unprocessable,
                format!("the provider refused the request ({status})"),
            )
            .with_details(details)
            .into_response()
        }
    }
}

/// The call got no answer.
async fn failed(
    state: &AppState,
    job: &JobAccess,
    reservation: &CallReservation,
    error: &CallError,
) -> Response {
    let usage = if error.may_have_reached() {
        CallUsage::Unknown
    } else {
        CallUsage::None
    };
    settle(state, job, reservation, usage).await;
    count(error.kind());
    tracing::info!(job = %job.job_id, error = error.kind(), "an LLM call failed");
    match error {
        CallError::Egress(egress) => {
            ApiError::new(ErrorCode::Unprocessable, egress.to_string()).into_response()
        }
        CallError::BadHeader => {
            ApiError::new(ErrorCode::Unprocessable, error.to_string()).into_response()
        }
        CallError::Timeout => {
            ApiError::new(ErrorCode::GatewayTimeout, error.to_string()).into_response()
        }
        CallError::Connect | CallError::TooLarge { .. } | CallError::Protocol => {
            ApiError::new(ErrorCode::BadGateway, error.to_string()).into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn requests_are_checked_and_get_the_jobs_model() {
        let mut json = HeaderMap::new();
        json.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        let body = |text: &'static str| Body::from(text);
        let sent = request_body(
            &json,
            body(r#"{"messages": [{"role": "user", "content": "x"}]}"#),
            "m",
        )
        .await
        .unwrap();
        let sent: Value = serde_json::from_slice(&sent).unwrap();
        assert_eq!(sent["model"], "m");
        assert!(
            request_body(
                &json,
                body(r#"{"model": "m", "messages": [{}], "stream": false}"#),
                "m"
            )
            .await
            .is_ok()
        );
        for (text, code) in [
            (
                r#"{"model": "other", "messages": [{}]}"#,
                ErrorCode::Forbidden,
            ),
            (
                r#"{"messages": [{}], "stream": true}"#,
                ErrorCode::InvalidRequest,
            ),
            (
                r#"{"messages": [{}], "stream": true, "model": "other"}"#,
                ErrorCode::InvalidRequest,
            ),
            (
                r#"{"messages": [{}], "stream": null, "model": 7}"#,
                ErrorCode::Forbidden,
            ),
            (r#"{"messages": []}"#, ErrorCode::InvalidRequest),
            (r#"{"model": "m"}"#, ErrorCode::InvalidRequest),
            ("[1]", ErrorCode::InvalidRequest),
        ] {
            let err = request_body(&json, body(text), "m").await.unwrap_err();
            assert_eq!(err.code, code, "{text}");
        }
        let err = request_body(&HeaderMap::new(), body("{}"), "m")
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::UnsupportedMediaType);
        let big = format!(r#"{{"messages": ["{}"]}}"#, "x".repeat(MAX_REQUEST_BYTES));
        let err = request_body(&json, Body::from(big), "m").await.unwrap_err();
        assert_eq!(err.code, ErrorCode::PayloadTooLarge);
    }
}
