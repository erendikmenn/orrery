//! One chat completion a person asks for
//! (`POST /provider-credentials/{credential_id}/chat`;
//! `docs/adr/0044-a-person-can-run-one-model-call-again.md`).
//!
//! The trace page sends the messages of a model step again, changed, to
//! see whether the answer comes out right. The call is made from this
//! process on the connection test's path: the secret is decrypted for the
//! call only and the egress policy decides where it may go. Nothing of it
//! is stored, and neither the messages nor the answer are logged.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse as _, Response};
use bytes::Bytes;
use orrery_core::error::ErrorCode;
use orrery_core::metrics::{CallerLabels, LlmCallLabels, metrics};
use orrery_llm::{ChatCall, ProviderAnswer, reported_usage};
use serde_json::{Map, Value, json};

use crate::auth::Tenant;
use crate::error::ApiError;
use crate::state::AppState;
use crate::v1::credentials::{check_model, credential, invalid, keys, stored};
use crate::v1::extract::ApiJson;
use crate::v1::proxy::touch;

/// The caller in the metrics.
const CALLER: &str = "chat";
/// The most messages of one call.
const MAX_MESSAGES: usize = 1_000;

/// Checks a chat completion request and fills in its model (`default`
/// when it names none), which it returns. Everything else is the
/// provider's to judge and goes out as given.
fn check_request(
    request: &mut Map<String, Value>,
    default: Option<&str>,
) -> Result<String, ApiError> {
    let messages = request
        .get("messages")
        .and_then(Value::as_array)
        .filter(|given| (1..=MAX_MESSAGES).contains(&given.len()))
        .ok_or_else(|| invalid("messages", "must be an array of 1 to 1000 messages"))?;
    for (index, message) in messages.iter().enumerate() {
        if !message.get("role").is_some_and(Value::is_string) {
            return Err(invalid(
                &format!("messages[{index}].role"),
                "must be a string",
            ));
        }
    }
    if !matches!(
        request.get("stream"),
        None | Some(Value::Null | Value::Bool(false))
    ) {
        return Err(invalid("stream", "streaming is not supported; send false"));
    }
    let model = match request.get("model") {
        None | Some(Value::Null) => default
            .ok_or_else(|| invalid("model", "is required: the credential has no default model"))?
            .to_owned(),
        Some(Value::String(given)) => given.clone(),
        Some(_) => return Err(invalid("model", "must be a string")),
    };
    check_model("model", &model)?;
    request.insert("model".to_owned(), json!(model));
    Ok(model)
}

/// The first choice of a completion: its message and why it ended.
fn first_choice(body: &[u8]) -> Option<(Map<String, Value>, Option<String>)> {
    let mut completion: Value = serde_json::from_slice(body).ok()?;
    let choice = completion.get_mut("choices")?.get_mut(0)?;
    let Value::Object(message) = choice.get_mut("message")?.take() else {
        return None;
    };
    let ended = choice
        .get("finish_reason")
        .and_then(Value::as_str)
        .map(str::to_owned);
    Some((message, ended))
}

/// A provider's status as an outcome of the metrics.
const fn outcome_of(status: u16) -> &'static str {
    match status {
        429 => "provider_rate_limited",
        500..=599 => "provider_error",
        300..=399 => "redirected",
        _ => "provider_rejected",
    }
}

/// What a provider's answer comes to: its outcome, and the fields of
/// `CredentialChatResult` that depend on it. Of a refusal only the status
/// is told, never the provider's text, which can repeat the key.
fn read_answer(answer: &ProviderAnswer) -> (&'static str, Map<String, Value>) {
    let mut fields = Map::new();
    fields.insert("provider_status".to_owned(), json!(answer.status));
    if !(200..300).contains(&answer.status) {
        let error = format!("the provider answered {}", answer.status);
        fields.insert("error".to_owned(), json!(error));
        return (outcome_of(answer.status), fields);
    }
    if let Some((prompt_tokens, completion_tokens)) = reported_usage(&answer.body) {
        fields.insert(
            "usage".to_owned(),
            json!({"prompt_tokens": prompt_tokens, "completion_tokens": completion_tokens}),
        );
    }
    let Some((message, finish_reason)) = first_choice(&answer.body) else {
        fields.insert(
            "error".to_owned(),
            json!("the provider's answer holds no message"),
        );
        return ("protocol_error", fields);
    };
    fields.insert("ok".to_owned(), json!(true));
    fields.insert("message".to_owned(), Value::Object(message));
    fields.insert("finish_reason".to_owned(), json!(finish_reason));
    ("ok", fields)
}

/// `POST /provider-credentials/{credential_id}/chat`.
pub async fn chat(
    State(state): State<AppState>,
    tenant: Tenant,
    Path(id): Path<String>,
    ApiJson(mut request): ApiJson<Map<String, Value>>,
) -> Result<Response, ApiError> {
    let credential = credential(&state, tenant.scope(), &id).await?;
    let model = check_request(&mut request, credential.default_model.as_deref())?;
    let keys = keys(&state)?;
    let client = state.byok().client.clone().ok_or_else(|| {
        ApiError::new(
            ErrorCode::Unavailable,
            "the LLM client is unavailable (no TLS root certificates)",
        )
    })?;
    let usable = state
        .meta()
        .provider_credentials()
        .decrypt(tenant.scope(), credential.id, keys)
        .await
        .map_err(stored)?
        .ok_or_else(|| ApiError::not_found("credential"))?;
    let base = url::Url::parse(&usable.credential.base_url)
        .map_err(|_| invalid("base_url", "is not a URL"))?;
    let started = std::time::Instant::now();
    let answer = client
        .chat_completion(ChatCall {
            base_url: &base,
            api_key: &usable.api_key,
            extra_headers: &usable.credential.extra_headers,
            body: Bytes::from(Value::Object(request).to_string()),
        })
        .await;
    drop(usable);
    #[allow(clippy::cast_precision_loss)]
    let latency_ms = started.elapsed().as_micros() as f64 / 1_000.0;
    touch(&state, *tenant.scope(), credential.id);

    let mut result = json!({
        "ok": false, "model": model, "latency_ms": latency_ms, "error": null,
        "provider_status": null, "message": null, "finish_reason": null, "usage": null,
    });
    let (outcome, fields) = match &answer {
        Ok(answer) => {
            metrics()
                .llm_call_duration
                .get_or_create(&CallerLabels { caller: CALLER })
                .observe(answer.latency.as_secs_f64());
            read_answer(answer)
        }
        Err(error) => (
            error.kind(),
            Map::from_iter([("error".to_owned(), json!(error.to_string()))]),
        ),
    };
    if let Value::Object(result) = &mut result {
        result.extend(fields);
    }
    metrics()
        .llm_calls
        .get_or_create(&LlmCallLabels {
            caller: CALLER,
            outcome,
        })
        .inc();
    tracing::info!(credential = %credential.id, outcome, "a chat completion was asked for");
    let mut response = Json(result).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

#[cfg(test)]
#[allow(clippy::panic)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn check(request: Value, default: Option<&str>) -> Result<Value, ApiError> {
        let Value::Object(mut request) = request else {
            panic!("a request is an object");
        };
        let model = check_request(&mut request, default)?;
        assert_eq!(request["model"], json!(model));
        Ok(Value::Object(request))
    }

    fn answer(status: u16, body: &'static str) -> ProviderAnswer {
        ProviderAnswer {
            status,
            retry_after: None,
            body: Bytes::from_static(body.as_bytes()),
            latency: Duration::from_millis(3),
        }
    }

    #[test]
    fn a_request_goes_out_as_given_with_a_model() {
        let given = json!({
            "messages": [{"role": "user", "content": "hi", "name": "x"}],
            "max_completion_tokens": 7, "response_format": {"type": "json_object"},
        });
        let mut sent = given.clone();
        sent["model"] = json!("m");
        assert_eq!(check(given, Some("m")).expect("a request"), sent);
        let named = json!({"messages": [{"role": "user"}], "model": "own", "stream": false});
        assert_eq!(check(named.clone(), Some("m")).expect("a request"), named);
    }

    #[test]
    fn a_request_out_of_bounds_is_refused() {
        let user = json!({"role": "user", "content": "hi"});
        let many = |count: usize| vec![user.clone(); count];
        for refused in [
            json!({}),
            json!({"messages": "hi"}),
            json!({"messages": []}),
            json!({"messages": many(MAX_MESSAGES + 1)}),
            json!({"messages": [{"content": "hi"}]}),
            json!({"messages": [{"role": 1}]}),
            json!({"messages": ["hi"]}),
            json!({"messages": many(1), "stream": true}),
            json!({"messages": many(1), "model": ""}),
            json!({"messages": many(1), "model": 1}),
        ] {
            let text = refused.to_string();
            assert!(check(refused, Some("m")).is_err(), "{text:.80}");
        }
        assert!(check(json!({"messages": many(1)}), None).is_err());
        assert!(check(json!({"messages": many(MAX_MESSAGES)}), Some("m")).is_ok());
    }

    #[test]
    fn an_answer_is_its_first_message_with_its_usage() {
        let (outcome, fields) = read_answer(&answer(
            200,
            r#"{"choices": [{"message": {"role": "assistant", "content": "Yes"},
                "finish_reason": "stop"}], "usage": {"prompt_tokens": 3, "completion_tokens": 1}}"#,
        ));
        assert_eq!(outcome, "ok");
        assert_eq!(fields["ok"], true);
        assert_eq!(fields["message"]["content"], "Yes");
        assert_eq!(fields["finish_reason"], "stop");
        assert_eq!(
            fields["usage"],
            json!({"prompt_tokens": 3, "completion_tokens": 1})
        );
    }

    #[test]
    fn a_success_without_a_message_is_a_failure() {
        for body in [
            "",
            "[]",
            r#"{"choices": []}"#,
            r#"{"choices": [{"message": "x"}]}"#,
        ] {
            let (outcome, fields) = read_answer(&answer(200, body));
            assert_eq!(outcome, "protocol_error", "{body}");
            assert!(!fields.contains_key("ok"), "{body}");
            assert!(fields["error"].is_string(), "{body}");
        }
    }

    #[test]
    fn a_refusal_tells_its_status_and_not_the_providers_words() {
        for (status, expected) in [
            (401, "provider_rejected"),
            (429, "provider_rate_limited"),
            (503, "provider_error"),
            (302, "redirected"),
        ] {
            let (outcome, fields) = read_answer(&answer(status, r#"{"error": "sk-secret"}"#));
            assert_eq!(outcome, expected);
            assert_eq!(fields["provider_status"], status);
            assert!(!json!(fields).to_string().contains("sk-secret"));
        }
    }
}
