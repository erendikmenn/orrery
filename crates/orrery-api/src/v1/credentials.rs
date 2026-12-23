//! Provider credentials (`api/openapi.yaml`, tag Provider credentials;
//! `docs/architecture.md` section 8).
//!
//! Secrets are write-only: stored under the workspace's data key, never
//! returned. A base URL is checked by the egress policy when it is stored
//! (and its addresses at every call). A connection test makes one minimal
//! chat completion from this process, or (`through_worker`) enqueues a
//! `credential_check` job that a worker runs through the LLM proxy.

use std::collections::BTreeMap;
use std::time::Instant;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse as _, Response};
use bytes::Bytes;
use orrery_core::crypto::KeyWrapper;
use orrery_core::error::{ErrorCode, ValidationError};
use orrery_core::ids::{CredentialId, JobId, ProjectId, WorkspaceScope};
use orrery_core::job::{JobGrants, JobKind, LlmGrant, Priority, RateLimit};
use orrery_core::metrics::{LlmCallLabels, metrics};
use orrery_core::patch::{self, Patch};
use orrery_core::secret::SecretString;
use orrery_llm::{ChatCall, check_extra_headers};
use orrery_meta::{
    CREDENTIAL_IN_USE_CONSTRAINT, CREDENTIAL_NAME_CONSTRAINT, CREDENTIAL_PINNED_IN_USE_CONSTRAINT,
    CREDENTIAL_TARGET_IN_USE_CONSTRAINT, CredentialUpdate, MetaError, NewCredential,
    ProviderCredential, UsableCredential,
};
use orrery_queue::NewJob;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::auth::Tenant;
use crate::error::ApiError;
use crate::state::AppState;
use crate::v1::extract::{ApiJson, OptionalJson, check_name, path_id};
use crate::v1::jobs::{job_json, queue_error};

/// The longest secret.
const MAX_SECRET_LEN: usize = 4_096;
/// The longest model name.
const MAX_MODEL_LEN: usize = 256;
/// The prompt of connection tests.
const TEST_PROMPT: &str = "Reply with the word OK.";

/// A 400 naming the field.
pub fn invalid(field: &str, message: &str) -> ApiError {
    ApiError::invalid(&ValidationError::new(field, message))
}

/// The `ProviderCredential` schema: never the secret.
pub fn credential_json(credential: &ProviderCredential) -> Value {
    json!({
        "id": credential.id,
        "name": credential.name,
        "provider": credential.provider,
        "base_url": credential.base_url,
        "default_model": credential.default_model,
        "extra_headers": credential.extra_headers,
        "requests_per_minute": credential.requests_per_minute,
        "tokens_per_minute": credential.tokens_per_minute,
        "created_at": credential.created_at,
        "updated_at": credential.updated_at,
        "last_used_at": credential.last_used_at,
    })
}

/// The data key wrapper, or 503 when the process has no master key.
pub fn keys(state: &AppState) -> Result<&dyn KeyWrapper, ApiError> {
    state.byok().keys.as_deref().ok_or_else(|| {
        ApiError::configuration_unavailable(
            "provider credentials need ORRERY_MASTER_KEY, which this orrery is not configured with",
        )
    })
}

/// A credential's secret could not be decrypted (a shredded key, a master
/// key this process lacks): store it again.
pub fn undecryptable() -> ApiError {
    ApiError::new(
        ErrorCode::Unprocessable,
        "the credential's secret cannot be decrypted (its data key was shredded, or wrapped by a master key this orrery lacks); store its api_key again",
    )
}

/// A store error of the credentials, in the API's words.
pub fn stored(error: MetaError) -> ApiError {
    if error.violates(CREDENTIAL_NAME_CONSTRAINT) {
        ApiError::new(
            ErrorCode::Conflict,
            "a credential of the workspace has this name",
        )
    } else if error.violates(CREDENTIAL_IN_USE_CONSTRAINT) {
        ApiError::new(ErrorCode::Conflict, "an evaluator uses this credential")
    } else if matches!(error, MetaError::Encryption(_)) {
        tracing::error!(error = %error, "a credential could not be encrypted or decrypted");
        undecryptable()
    } else {
        error.into()
    }
}

fn check_base_url(state: &AppState, url: &str) -> Result<String, ApiError> {
    state
        .byok()
        .policy
        .check_base_url(url)
        .map(|url| url.to_string())
        .map_err(|e| invalid("base_url", &e.to_string()))
}

/// Whether two base URLs name the same origin (scheme, host and port, the
/// scheme's default port spelled or not). A stored secret goes only to the
/// origin it was entered for: a base URL on another origin needs the secret
/// again, or anyone who may edit the credential could send it to a server
/// of their own (CWE-522).
fn same_origin(stored: &str, moved: &str) -> bool {
    match (url::Url::parse(stored), url::Url::parse(moved)) {
        (Ok(stored), Ok(moved)) => stored.origin() == moved.origin(),
        _ => false,
    }
}

fn check_secret(secret: &str) -> Result<(), ApiError> {
    if secret.is_empty()
        || secret.len() > MAX_SECRET_LEN
        || secret.bytes().any(|b| b.is_ascii_control())
    {
        return Err(invalid(
            "api_key",
            "must be 1 to 4096 bytes without control characters",
        ));
    }
    Ok(())
}

/// A model name of 1 to [`MAX_MODEL_LEN`] bytes.
pub fn check_model(field: &str, model: &str) -> Result<(), ApiError> {
    if model.is_empty() || model.len() > MAX_MODEL_LEN || model.chars().any(char::is_control) {
        return Err(invalid(
            field,
            "must be 1 to 256 bytes without control characters",
        ));
    }
    Ok(())
}

fn check_limit(field: &str, value: u32, max: u32) -> Result<(), ApiError> {
    if value == 0 || value > max {
        return Err(invalid(field, &format!("must be 1 to {max}")));
    }
    Ok(())
}

/// `ProviderCredentialCreate`.
#[derive(Deserialize)]
pub struct CredentialCreate {
    name: String,
    #[serde(default)]
    provider: Option<String>,
    base_url: String,
    #[serde(default)]
    default_model: Option<String>,
    #[serde(default)]
    extra_headers: BTreeMap<String, String>,
    #[serde(default)]
    requests_per_minute: Option<u32>,
    #[serde(default)]
    tokens_per_minute: Option<u32>,
    /// Moved into a [`SecretString`] at once.
    api_key: String,
}

/// `GET /provider-credentials`.
pub async fn list(State(state): State<AppState>, tenant: Tenant) -> Result<Response, ApiError> {
    let credentials = state
        .meta()
        .provider_credentials()
        .list(tenant.scope())
        .await?;
    let items: Vec<Value> = credentials.iter().map(credential_json).collect();
    Ok(Json(json!({ "items": items })).into_response())
}

/// `POST /provider-credentials`.
pub async fn create(
    State(state): State<AppState>,
    tenant: Tenant,
    ApiJson(body): ApiJson<CredentialCreate>,
) -> Result<Response, ApiError> {
    check_name("name", &body.name)?;
    if body
        .provider
        .as_deref()
        .is_some_and(|p| p != "openai_compatible")
    {
        return Err(invalid("provider", "must be openai_compatible"));
    }
    let base_url = check_base_url(&state, &body.base_url)?;
    if let Some(model) = &body.default_model {
        check_model("default_model", model)?;
    }
    check_extra_headers(&body.extra_headers).map_err(|e| invalid("extra_headers", e.0))?;
    if let Some(rpm) = body.requests_per_minute {
        check_limit("requests_per_minute", rpm, 1_000_000)?;
    }
    if let Some(tpm) = body.tokens_per_minute {
        check_limit("tokens_per_minute", tpm, 1_000_000_000)?;
    }
    let api_key = SecretString::new(body.api_key);
    check_secret(api_key.expose())?;
    let keys = keys(&state)?;
    let created = state
        .meta()
        .provider_credentials()
        .create(
            tenant.scope(),
            NewCredential {
                name: body.name,
                base_url,
                default_model: body.default_model,
                extra_headers: body.extra_headers,
                requests_per_minute: body.requests_per_minute,
                tokens_per_minute: body.tokens_per_minute,
                api_key,
            },
            keys,
        )
        .await
        .map_err(stored)?;
    tracing::info!(credential = %created.id, "provider credential stored");
    Ok((StatusCode::CREATED, Json(credential_json(&created))).into_response())
}

/// The credential of the path, or 404.
pub async fn credential(
    state: &AppState,
    scope: &WorkspaceScope,
    id: &str,
) -> Result<ProviderCredential, ApiError> {
    let id: CredentialId = path_id(id, "credential")?;
    state
        .meta()
        .provider_credentials()
        .get(scope, id)
        .await?
        .ok_or_else(|| ApiError::not_found("credential"))
}

/// `GET /provider-credentials/{credential_id}`.
pub async fn get(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let credential = credential(&state, tenant.scope(), &id).await?;
    Ok(Json(credential_json(&credential)).into_response())
}

/// `ProviderCredentialUpdate` (JSON Merge Patch).
#[derive(Deserialize)]
pub struct CredentialPatch {
    #[serde(default, deserialize_with = "patch::present")]
    name: Option<String>,
    #[serde(default, deserialize_with = "patch::present")]
    base_url: Option<String>,
    #[serde(default, deserialize_with = "patch::deserialize")]
    default_model: Patch<String>,
    #[serde(default, deserialize_with = "patch::present")]
    extra_headers: Option<BTreeMap<String, String>>,
    #[serde(default, deserialize_with = "patch::deserialize")]
    requests_per_minute: Patch<u32>,
    #[serde(default, deserialize_with = "patch::deserialize")]
    tokens_per_minute: Patch<u32>,
    /// Moved into a [`SecretString`] at once.
    #[serde(default, deserialize_with = "patch::present")]
    api_key: Option<String>,
}

/// `PATCH /provider-credentials/{credential_id}`: a change, or a new
/// secret (rotation).
pub async fn update(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<CredentialPatch>,
) -> Result<Response, ApiError> {
    let id: CredentialId = path_id(&id, "credential")?;
    if let Some(name) = &body.name {
        check_name("name", name)?;
    }
    let base_url = body
        .base_url
        .as_deref()
        .map(|url| check_base_url(&state, url))
        .transpose()?;
    if let Patch::Set(model) = &body.default_model {
        check_model("default_model", model)?;
    }
    if let Some(headers) = &body.extra_headers {
        check_extra_headers(headers).map_err(|e| invalid("extra_headers", e.0))?;
    }
    if let Patch::Set(rpm) = body.requests_per_minute {
        check_limit("requests_per_minute", rpm, 1_000_000)?;
    }
    if let Patch::Set(tpm) = body.tokens_per_minute {
        check_limit("tokens_per_minute", tpm, 1_000_000_000)?;
    }
    let api_key = body.api_key.map(SecretString::new);
    if let Some(secret) = &api_key {
        check_secret(secret.expose())?;
    }
    if let (Some(moved), None) = (&base_url, &api_key) {
        let stored = state
            .meta()
            .provider_credentials()
            .get(tenant.scope(), id)
            .await?
            .ok_or_else(|| ApiError::not_found("credential"))?;
        if !same_origin(&stored.base_url, moved) {
            return Err(invalid(
                "api_key",
                "must be sent again when base_url moves to another origin (scheme, host or port)",
            ));
        }
    }
    let keys = keys(&state)?;
    let rotated = api_key.is_some();
    let updated = state
        .meta()
        .provider_credentials()
        .update(
            tenant.scope(),
            id,
            CredentialUpdate {
                name: body.name,
                base_url,
                default_model: body.default_model,
                extra_headers: body.extra_headers,
                requests_per_minute: body.requests_per_minute,
                tokens_per_minute: body.tokens_per_minute,
                api_key,
            },
            keys,
        )
        .await
        .map_err(stored)?
        .ok_or_else(|| ApiError::not_found("credential"))?;
    tracing::info!(credential = %updated.id, rotated, "provider credential updated");
    Ok(Json(credential_json(&updated)).into_response())
}

/// Whether a live reference refused a deletion.
fn in_use(error: &MetaError) -> bool {
    [
        CREDENTIAL_IN_USE_CONSTRAINT,
        CREDENTIAL_TARGET_IN_USE_CONSTRAINT,
        CREDENTIAL_PINNED_IN_USE_CONSTRAINT,
    ]
    .iter()
    .any(|constraint| error.violates(constraint))
}

/// The 409 of a refused deletion, naming the running experiments that retain
/// the credential: finishing or cancelling them releases it.
fn refused_deletion(error: &MetaError, blockers: &[ProjectId]) -> ApiError {
    let message = if error.violates(CREDENTIAL_IN_USE_CONSTRAINT) {
        "an evaluator uses this credential"
    } else {
        "a running experiment uses this credential"
    };
    let refused = ApiError::new(ErrorCode::Conflict, message);
    if blockers.is_empty() {
        return refused;
    }
    let mut details = Map::new();
    details.insert("experiment_ids".to_owned(), json!(blockers));
    refused.with_details(details)
}

/// `DELETE /provider-credentials/{credential_id}`.
pub async fn delete(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let id: CredentialId = path_id(&id, "credential")?;
    let credentials = state.meta().provider_credentials();
    let deleted = match credentials.delete(tenant.scope(), id).await {
        Err(error) if in_use(&error) => {
            let blockers = credentials.running_experiments(tenant.scope(), id).await?;
            return Err(refused_deletion(&error, &blockers));
        }
        deleted => deleted.map_err(stored)?,
    };
    if !deleted {
        return Err(ApiError::not_found("credential"));
    }
    tracing::info!(credential = %id, "provider credential deleted");
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `CredentialTest`.
#[derive(Deserialize)]
pub struct CredentialTest {
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    through_worker: bool,
    #[serde(default = "sixteen")]
    max_tokens: u32,
}

impl Default for CredentialTest {
    fn default() -> Self {
        Self {
            model: None,
            through_worker: false,
            max_tokens: sixteen(),
        }
    }
}

const fn sixteen() -> u32 {
    16
}

/// The rate limits a call of `model` with `credential` draws from.
pub fn rate_limits(credential: &ProviderCredential, model: &str) -> Vec<RateLimit> {
    let mut limits = Vec::new();
    if let Some(rpm) = credential.requests_per_minute {
        limits.push(RateLimit::requests(credential.id, rpm));
    }
    if let Some(tpm) = credential.tokens_per_minute {
        limits.push(RateLimit::tokens(credential.id, model, tpm));
    }
    limits
}

/// The body of a connection test's chat completion.
pub fn test_body(model: &str, max_tokens: u32) -> Value {
    json!({
        "model": model,
        "messages": [{"role": "user", "content": TEST_PROMPT}],
        "max_tokens": max_tokens,
        "temperature": 0,
    })
}

/// `POST /provider-credentials/{credential_id}/test` (its body is
/// optional).
pub async fn test(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(id): Path<String>,
    OptionalJson(body): OptionalJson<CredentialTest>,
) -> Result<Response, ApiError> {
    let body = body.unwrap_or_default();
    let credential = credential(&state, tenant.scope(), &id).await?;
    let model = body
        .model
        .clone()
        .or_else(|| credential.default_model.clone())
        .ok_or_else(|| invalid("model", "is required: the credential has no default model"))?;
    check_model("model", &model)?;
    if !(1..=4_096).contains(&body.max_tokens) {
        return Err(invalid("max_tokens", "must be 1 to 4096"));
    }
    let keys = keys(&state)?;
    let usable = state
        .meta()
        .provider_credentials()
        .decrypt(tenant.scope(), credential.id, keys)
        .await
        .map_err(stored)?
        .ok_or_else(|| ApiError::not_found("credential"))?;
    if body.through_worker {
        return enqueue_check(&state, tenant.scope(), &credential, &model, body.max_tokens).await;
    }
    let result = call_test(&state, &usable, &model, body.max_tokens).await?;
    Ok(Json(result).into_response())
}

/// One minimal chat completion from this process.
async fn call_test(
    state: &AppState,
    usable: &UsableCredential,
    model: &str,
    max_tokens: u32,
) -> Result<Value, ApiError> {
    let client = state.byok().client.as_ref().ok_or_else(|| {
        ApiError::new(
            ErrorCode::Unavailable,
            "the LLM client is unavailable (no TLS root certificates)",
        )
    })?;
    let base = url::Url::parse(&usable.credential.base_url)
        .map_err(|_| invalid("base_url", "is not a URL"))?;
    let started = Instant::now();
    let answer = client
        .chat_completion(ChatCall {
            base_url: &base,
            api_key: &usable.api_key,
            extra_headers: &usable.credential.extra_headers,
            body: Bytes::from(test_body(model, max_tokens).to_string()),
        })
        .await;
    #[allow(clippy::cast_precision_loss)]
    let latency_ms = started.elapsed().as_micros() as f64 / 1_000.0;
    let (outcome, result) = match answer {
        Ok(answer) if (200..300).contains(&answer.status) => (
            "ok",
            json!({"ok": true, "model": model, "latency_ms": latency_ms,
                   "error": null, "provider_status": answer.status}),
        ),
        Ok(answer) => (
            "provider_error",
            json!({"ok": false, "model": model, "latency_ms": latency_ms,
                   "error": format!("the provider answered {}", answer.status),
                   "provider_status": answer.status}),
        ),
        Err(error) => (
            error.kind(),
            json!({"ok": false, "model": model, "latency_ms": latency_ms,
                   "error": error.to_string(), "provider_status": null}),
        ),
    };
    metrics()
        .llm_calls
        .get_or_create(&LlmCallLabels {
            caller: "credential_test",
            outcome,
        })
        .inc();
    Ok(result)
}

/// `through_worker`: a `credential_check` job, at interactive priority,
/// within the credential's rate limits.
async fn enqueue_check(
    state: &AppState,
    scope: &WorkspaceScope,
    credential: &ProviderCredential,
    model: &str,
    max_tokens: u32,
) -> Result<Response, ApiError> {
    let kind = JobKind::new(JobKind::CREDENTIAL_CHECK).map_err(|e| ApiError::invalid(&e))?;
    let mut job = NewJob::new(
        kind,
        format!(
            "credential_check:{}:{}",
            credential.id,
            JobId::new_v7().as_uuid().simple()
        ),
    );
    job.payload
        .insert("credential_id".to_owned(), json!(credential.id));
    job.payload.insert("model".to_owned(), json!(model));
    job.payload
        .insert("max_tokens".to_owned(), json!(max_tokens));
    job.payload.insert("prompt".to_owned(), json!(TEST_PROMPT));
    job.grants = JobGrants {
        llm: Some(LlmGrant {
            credential_id: credential.id,
            model: model.to_owned(),
        }),
        ..JobGrants::default()
    };
    job.priority = Priority::Interactive;
    job.rate_limits = rate_limits(credential, model);
    // The prompt is a few tokens; the completion at most max_tokens.
    job.estimated_units = max_tokens.saturating_add(32);
    job.max_attempts = 3;
    let enqueued = state
        .queue()
        .enqueue(scope, &[job])
        .await
        .map_err(queue_error)?;
    let id = enqueued
        .first()
        .ok_or_else(|| ApiError::new(ErrorCode::Internal, "internal error"))?
        .id;
    let job = state
        .queue()
        .get(scope, id)
        .await
        .map_err(queue_error)?
        .ok_or_else(|| ApiError::not_found("job"))?;
    tracing::info!(credential = %credential.id, job = %job.id, "credential check queued");
    Ok((StatusCode::ACCEPTED, Json(job_json(&job))).into_response())
}

#[cfg(test)]
mod tests {
    use super::{CredentialTest, same_origin};

    #[test]
    fn a_secret_follows_only_its_origin() {
        for (stored, moved) in [
            (
                "https://openrouter.ai/api/v1",
                "https://openrouter.ai/other/v1",
            ),
            (
                "https://openrouter.ai/api/v1",
                "https://OPENROUTER.ai:443/api/v1",
            ),
            ("http://127.0.0.1:8080/v1", "http://127.0.0.1:8080/v2"),
        ] {
            assert!(same_origin(stored, moved), "{stored} -> {moved}");
        }
        for (stored, moved) in [
            (
                "https://openrouter.ai/api/v1",
                "https://evil.example/api/v1",
            ),
            (
                "https://openrouter.ai/api/v1",
                "http://openrouter.ai/api/v1",
            ),
            (
                "https://openrouter.ai/api/v1",
                "https://openrouter.ai:8443/api/v1",
            ),
            (
                "https://openrouter.ai/api/v1",
                "https://openrouter.ai.evil.example/api/v1",
            ),
            ("http://127.0.0.1:8080/v1", "http://127.0.0.1:8081/v1"),
            ("not a url", "not a url"),
        ] {
            assert!(!same_origin(stored, moved), "{stored} -> {moved}");
        }
    }

    #[test]
    fn absent_and_empty_test_bodies_have_the_same_defaults() {
        let absent = CredentialTest::default();
        let empty: CredentialTest = serde_json::from_str("{}").expect("empty test body");
        assert_eq!(absent.max_tokens, empty.max_tokens);
        assert_eq!(absent.max_tokens, 16);
        assert_eq!(absent.model, empty.model);
        assert_eq!(absent.through_worker, empty.through_worker);
    }

    #[test]
    fn a_secret_is_1_to_4096_printable_bytes() {
        assert!(super::check_secret("k").is_ok());
        assert!(super::check_secret(&"k".repeat(super::MAX_SECRET_LEN)).is_ok());
        assert!(super::check_secret("").is_err());
        assert!(super::check_secret(&"k".repeat(super::MAX_SECRET_LEN + 1)).is_err());
        assert!(super::check_secret("a\nb").is_err());
    }

    #[test]
    fn a_connection_test_asks_the_named_model_for_a_short_reply() {
        let body = super::test_body("m", 7);
        assert_eq!(body["model"], "m");
        assert_eq!(body["max_tokens"], 7);
        assert_eq!(body["messages"][0]["content"], super::TEST_PROMPT);
        assert_eq!(body["messages"][0]["role"], "user");
    }
}
