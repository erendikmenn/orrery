//! The OpenAI-compatible client of the LLM proxy: one bounded chat
//! completion per call, over pooled connections that the [`SafeConnector`]
//! opened.
//!
//! A call sends the caller's JSON body to `<base_url>/chat/completions`
//! with the decrypted key as a sensitive `Authorization` header (hyper
//! never logs it) and the credential's extra headers, waits at most the
//! total timeout for the whole response, and reads at most the response
//! cap. Redirects are answered as they are, never followed. Nothing here
//! logs a body, a header or a key.

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body_util::{BodyExt as _, Full, Limited};
use hyper::header::{
    ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderName, HeaderValue, RETRY_AFTER, USER_AGENT,
};
use hyper::{Method, Request};
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use orrery_core::secret::SecretString;
use rustls::RootCertStore;
use url::Url;

use crate::connector::{ConnectError, Resolve, SafeConnector, SystemResolver};
use crate::headers::forbidden_header;
use crate::policy::{EgressError, EgressPolicy};

/// Limits of outbound calls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LlmConfig {
    /// How long a connection (TCP and TLS) may take to open.
    pub connect_timeout: Duration,
    /// How long a whole call may take, the response's body included.
    pub timeout: Duration,
    /// The largest response body read.
    pub max_response_bytes: usize,
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(10),
            timeout: Duration::from_secs(120),
            max_response_bytes: 8 * 1024 * 1024,
        }
    }
}

/// What a provider answered.
#[derive(Clone, Debug)]
pub struct ProviderAnswer {
    /// The HTTP status.
    pub status: u16,
    /// Its `Retry-After`, when it sent one.
    pub retry_after: Option<Duration>,
    /// The body (at most the cap).
    pub body: Bytes,
    /// How long the call took.
    pub latency: Duration,
}

/// Why a call got no answer.
#[derive(Debug, thiserror::Error)]
pub enum CallError {
    /// The policy refused the destination (nothing was sent).
    #[error(transparent)]
    Egress(#[from] EgressError),
    /// The provider could not be reached (nothing was received).
    #[error("the provider could not be reached")]
    Connect,
    /// The provider did not answer in time.
    #[error("the provider did not answer in time")]
    Timeout,
    /// The response was larger than the cap.
    #[error("the provider's response is larger than {limit} bytes")]
    TooLarge {
        /// The cap.
        limit: usize,
    },
    /// The connection broke or the response was not valid HTTP.
    #[error("the provider's response could not be read")]
    Protocol,
    /// A header value that cannot be sent (control characters).
    #[error("a header of the credential cannot be sent")]
    BadHeader,
}

impl CallError {
    /// Whether the request may have reached the provider (so it may have
    /// used tokens).
    pub const fn may_have_reached(&self) -> bool {
        matches!(self, Self::Timeout | Self::TooLarge { .. } | Self::Protocol)
    }

    /// The error as a metric label.
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Egress(_) => "egress_denied",
            Self::Connect => "connect_failed",
            Self::Timeout => "timeout",
            Self::TooLarge { .. } => "too_large",
            Self::Protocol => "protocol_error",
            Self::BadHeader => "bad_header",
        }
    }
}

/// The TLS stack could not be set up (no root certificates).
#[derive(Debug, thiserror::Error)]
#[error("the LLM client's TLS setup failed: {0}")]
pub struct TlsSetupError(String);

/// The certificates a client trusts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Roots {
    /// The operating system's root certificates, loaded once per process.
    Native,
    /// None: only plain `http://` calls work (tests against a local fake
    /// provider).
    Empty,
}

/// The system's roots, loaded once per process (loading them is slow,
/// and the platform calls are not reliable when made concurrently).
fn native_roots() -> Result<RootCertStore, TlsSetupError> {
    static NATIVE: OnceLock<Result<RootCertStore, String>> = OnceLock::new();
    NATIVE
        .get_or_init(|| {
            let loaded = rustls_native_certs::load_native_certs();
            let mut store = RootCertStore::empty();
            let (added, _) = store.add_parsable_certificates(loaded.certs);
            if added == 0 {
                Err(format!(
                    "no native root CA certificates found ({} errors)",
                    loaded.errors.len()
                ))
            } else {
                Ok(store)
            }
        })
        .clone()
        .map_err(TlsSetupError)
}

/// A call's request.
#[derive(Debug)]
pub struct ChatCall<'a> {
    /// The credential's base URL (checked by the policy when stored).
    pub base_url: &'a Url,
    /// The decrypted key.
    pub api_key: &'a SecretString,
    /// The credential's extra headers.
    pub extra_headers: &'a BTreeMap<String, String>,
    /// The JSON body to send.
    pub body: Bytes,
}

/// The client. Cheap to clone; clones share the connection pool.
#[derive(Clone, Debug)]
pub struct LlmClient {
    client: Client<HttpsConnector<SafeConnector>, Full<Bytes>>,
    policy: Arc<EgressPolicy>,
    config: LlmConfig,
}

impl LlmClient {
    /// A client enforcing `policy`, trusting the system's roots and
    /// resolving with the system resolver.
    pub fn new(policy: EgressPolicy, config: LlmConfig) -> Result<Self, TlsSetupError> {
        Self::with_resolver(policy, config, Arc::new(SystemResolver), Roots::Native)
    }

    /// A client resolving with `resolver` and trusting `roots` (tests use
    /// fixed answers and a plain-http fake provider).
    pub fn with_resolver(
        policy: EgressPolicy,
        config: LlmConfig,
        resolver: Arc<dyn Resolve>,
        roots: Roots,
    ) -> Result<Self, TlsSetupError> {
        let policy = Arc::new(policy);
        let connector = SafeConnector::new(Arc::clone(&policy), resolver, config.connect_timeout);
        let roots = match roots {
            Roots::Native => native_roots()?,
            Roots::Empty => RootCertStore::empty(),
        };
        let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .map_err(|err| TlsSetupError(err.to_string()))?
        .with_root_certificates(roots)
        .with_no_client_auth();
        let https = HttpsConnectorBuilder::new()
            .with_tls_config(tls)
            .https_or_http()
            .enable_http1()
            .wrap_connector(connector);
        let client = Client::builder(TokioExecutor::new())
            .pool_idle_timeout(Duration::from_secs(60))
            .pool_max_idle_per_host(32)
            .build(https);
        Ok(Self {
            client,
            policy,
            config,
        })
    }

    /// The egress policy.
    pub fn policy(&self) -> &EgressPolicy {
        &self.policy
    }

    /// The limits.
    pub fn config(&self) -> &LlmConfig {
        &self.config
    }

    /// Sends one chat completion and reads its answer, whatever its status.
    pub async fn chat_completion(&self, call: ChatCall<'_>) -> Result<ProviderAnswer, CallError> {
        // The scheme and parts are checked again: a stored URL may predate
        // the process's policy.
        let base = self.policy.check_base_url(call.base_url.as_str())?;
        let uri = format!("{}/chat/completions", base.as_str().trim_end_matches('/'));
        let mut request = Request::builder()
            .method(Method::POST)
            .uri(uri)
            .header(CONTENT_TYPE, "application/json")
            .header(ACCEPT, "application/json")
            .header(USER_AGENT, concat!("orrery/", env!("CARGO_PKG_VERSION")))
            .body(Full::new(call.body))
            .map_err(|_| CallError::Egress(EgressError::NotAUrl))?;
        let headers = request.headers_mut();
        for (name, value) in call.extra_headers {
            if forbidden_header(name) {
                continue;
            }
            let name = HeaderName::try_from(name.as_str()).map_err(|_| CallError::BadHeader)?;
            let value = HeaderValue::try_from(value.as_str()).map_err(|_| CallError::BadHeader)?;
            headers.insert(name, value);
        }
        let mut authorization = HeaderValue::try_from(format!("Bearer {}", call.api_key.expose()))
            .map_err(|_| CallError::BadHeader)?;
        authorization.set_sensitive(true);
        headers.insert(AUTHORIZATION, authorization);

        let started = Instant::now();
        let limit = self.config.max_response_bytes;
        let exchange = async {
            let response = self.client.request(request).await.map_err(|err| {
                let refused = std::error::Error::source(&err)
                    .and_then(|source| source.downcast_ref::<ConnectError>())
                    .or_else(|| {
                        // hyper-rustls boxes the inner connector's error.
                        let mut cause = std::error::Error::source(&err);
                        while let Some(inner) = cause {
                            if let Some(found) = inner.downcast_ref::<ConnectError>() {
                                return Some(found);
                            }
                            cause = inner.source();
                        }
                        None
                    });
                match refused {
                    Some(ConnectError::Egress(egress)) => CallError::Egress(egress.clone()),
                    Some(ConnectError::Timeout | ConnectError::Connect) => CallError::Connect,
                    None if err.is_connect() => CallError::Connect,
                    None => CallError::Protocol,
                }
            })?;
            let status = response.status().as_u16();
            let retry_after = response
                .headers()
                .get(RETRY_AFTER)
                .and_then(|value| value.to_str().ok())
                .and_then(parse_retry_after);
            let body = Limited::new(response.into_body(), limit)
                .collect()
                .await
                .map_err(|err| {
                    if err
                        .downcast_ref::<http_body_util::LengthLimitError>()
                        .is_some()
                    {
                        CallError::TooLarge { limit }
                    } else {
                        CallError::Protocol
                    }
                })?
                .to_bytes();
            Ok::<_, CallError>((status, retry_after, body))
        };
        let (status, retry_after, body) = tokio::time::timeout(self.config.timeout, exchange)
            .await
            .map_err(|_| CallError::Timeout)??;
        Ok(ProviderAnswer {
            status,
            retry_after,
            body,
            latency: started.elapsed(),
        })
    }
}

/// A `Retry-After` value: seconds, or an HTTP date (seconds from now).
pub fn parse_retry_after(value: &str) -> Option<Duration> {
    let value = value.trim();
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    let at = chrono::DateTime::parse_from_rfc2822(value).ok()?;
    let seconds = (at.timestamp() - chrono::Utc::now().timestamp()).max(0);
    Some(Duration::from_secs(u64::try_from(seconds).unwrap_or(0)))
}

/// The token usage a chat completion reports: `usage.prompt_tokens` and
/// `usage.completion_tokens` (or `input_tokens` and `output_tokens`).
pub fn reported_usage(body: &[u8]) -> Option<(u64, u64)> {
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    let usage = value.get("usage")?.as_object()?;
    let count = |names: [&str; 2]| {
        names
            .iter()
            .find_map(|name| usage.get(*name).and_then(serde_json::Value::as_u64))
    };
    let prompt = count(["prompt_tokens", "input_tokens"]);
    let completion = count(["completion_tokens", "output_tokens"]);
    if prompt.is_none() && completion.is_none() {
        return None;
    }
    Some((prompt.unwrap_or(0), completion.unwrap_or(0)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_after_is_seconds_or_a_date() {
        assert_eq!(parse_retry_after("17"), Some(Duration::from_secs(17)));
        assert_eq!(parse_retry_after(" 0 "), Some(Duration::ZERO));
        assert_eq!(
            parse_retry_after("Wed, 21 Oct 2015 07:28:00 GMT"),
            Some(Duration::ZERO)
        );
        let later = chrono::Utc::now() + chrono::Duration::seconds(120);
        let parsed = parse_retry_after(&later.to_rfc2822()).unwrap();
        assert!((110..=121).contains(&parsed.as_secs()), "{parsed:?}");
        assert_eq!(parse_retry_after("soon"), None);
    }

    #[test]
    fn usage_comes_from_the_usage_object() {
        assert_eq!(
            reported_usage(br#"{"usage": {"prompt_tokens": 12, "completion_tokens": 3}}"#),
            Some((12, 3))
        );
        assert_eq!(
            reported_usage(br#"{"usage": {"input_tokens": 5, "output_tokens": 1}}"#),
            Some((5, 1))
        );
        assert_eq!(reported_usage(br#"{"usage": {}}"#), None);
        assert_eq!(reported_usage(b"{}"), None);
        assert_eq!(reported_usage(b"not json"), None);
    }

    #[test]
    fn only_errors_after_sending_may_have_used_tokens() {
        assert!(!CallError::Connect.may_have_reached());
        assert!(!CallError::Egress(EgressError::DeniedAddress).may_have_reached());
        assert!(CallError::Timeout.may_have_reached());
        assert_eq!(CallError::Timeout.kind(), "timeout");
    }
}
