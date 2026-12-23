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
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::auth::Tenant;
use crate::error::ApiError;
use crate::state::AppState;
use crate::v1::credentials::{check_model, credential, invalid, keys, stored};
use crate::v1::extract::ApiJson;
use crate::v1::proxy::touch;

/// The caller in the metrics.
const CALLER: &str = "chat";
/// The most messages, and the most tools, of one call.
const MAX_MESSAGES: usize = 1_000;
const MAX_TOOLS: usize = 256;
/// The largest completion that can be asked for.
const MAX_COMPLETION_TOKENS: u32 = 32_768;

/// `CredentialChat`.
#[derive(Deserialize)]
pub struct CredentialChat {
    messages: Vec<Map<String, Value>>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    tools: Vec<Map<String, Value>>,
    #[serde(default)]
    temperature: Option<f64>,
    #[serde(default = "default_max_tokens")]
    max_tokens: u32,
}

const fn default_max_tokens() -> u32 {
    1_024
}

impl CredentialChat {
    fn check(&self) -> Result<(), ApiError> {
        if self.messages.is_empty() || self.messages.len() > MAX_MESSAGES {
            return Err(invalid("messages", "must hold 1 to 1000 messages"));
        }
        for (index, message) in self.messages.iter().enumerate() {
            if !message.get("role").is_some_and(Value::is_string) {
                return Err(invalid(
                    &format!("messages[{index}].role"),
                    "must be a string",
                ));
            }
        }
        if self.tools.len() > MAX_TOOLS {
            return Err(invalid("tools", "must hold at most 256 tools"));
        }
        if self
            .temperature
            .is_some_and(|given| !(0.0..=2.0).contains(&given))
        {
            return Err(invalid("temperature", "must be 0 to 2"));
        }
        if !(1..=MAX_COMPLETION_TOKENS).contains(&self.max_tokens) {
            return Err(invalid("max_tokens", "must be 1 to 32768"));
        }
        Ok(())
    }

    /// The provider's request: what was not given is left to the provider.
    fn into_request(self, model: &str) -> Value {
        let mut request = Map::new();
        request.insert("model".to_owned(), json!(model));
        request.insert("messages".to_owned(), json!(self.messages));
        request.insert("max_tokens".to_owned(), json!(self.max_tokens));
        if let Some(temperature) = self.temperature {
            request.insert("temperature".to_owned(), json!(temperature));
        }
        if !self.tools.is_empty() {
            request.insert("tools".to_owned(), json!(self.tools));
        }
        Value::Object(request)
    }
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
    ApiJson(body): ApiJson<CredentialChat>,
) -> Result<Response, ApiError> {
    body.check()?;
    let credential = credential(&state, tenant.scope(), &id).await?;
    let model = body
        .model
        .clone()
        .or_else(|| credential.default_model.clone())
        .ok_or_else(|| invalid("model", "is required: the credential has no default model"))?;
    check_model("model", &model)?;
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
            body: Bytes::from(body.into_request(&model).to_string()),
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
mod tests {
    use std::time::Duration;

    use super::*;

    fn read(text: &str) -> CredentialChat {
        serde_json::from_str(text).expect("a chat body")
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
    fn a_request_holds_what_was_given_and_nothing_else() {
        let body = read(r#"{"messages": [{"role": "user", "content": "hi", "name": "x"}]}"#);
        assert!(body.check().is_ok());
        assert_eq!(
            body.into_request("m"),
            json!({"model": "m", "max_tokens": 1024,
                   "messages": [{"role": "user", "content": "hi", "name": "x"}]})
        );
        let body = read(
            r#"{"messages": [{"role": "user"}], "tools": [{"type": "function"}],
                "temperature": 0.5, "max_tokens": 7}"#,
        );
        let request = body.into_request("m");
        assert_eq!(request["tools"], json!([{"type": "function"}]));
        assert_eq!(request["temperature"], json!(0.5));
        assert_eq!(request["max_tokens"], 7);
    }

    #[test]
    fn a_body_out_of_bounds_is_refused() {
        let user = r#"{"role": "user", "content": "hi"}"#;
        let many = |item: &str, count: usize| vec![item; count].join(",");
        for text in [
            r#"{"messages": []}"#.to_owned(),
            format!(r#"{{"messages": [{}]}}"#, many(user, MAX_MESSAGES + 1)),
            r#"{"messages": [{"content": "hi"}]}"#.to_owned(),
            r#"{"messages": [{"role": 1}]}"#.to_owned(),
            format!(r#"{{"messages": [{user}], "max_tokens": 0}}"#),
            format!(r#"{{"messages": [{user}], "max_tokens": 32769}}"#),
            format!(r#"{{"messages": [{user}], "temperature": 2.1}}"#),
            format!(r#"{{"messages": [{user}], "temperature": -0.1}}"#),
            format!(
                r#"{{"messages": [{user}], "tools": [{}]}}"#,
                many("{}", MAX_TOOLS + 1)
            ),
        ] {
            assert!(read(&text).check().is_err(), "{text:.80}");
        }
        for text in [
            format!(r#"{{"messages": [{}]}}"#, many(user, MAX_MESSAGES)),
            format!(r#"{{"messages": [{user}], "max_tokens": 32768, "temperature": 2}}"#),
        ] {
            assert!(read(&text).check().is_ok(), "{text:.80}");
        }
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
