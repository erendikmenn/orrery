//! What each HTTP surface accepts as credentials, and how it answers a
//! rejected request.
//!
//! | Surface | Credentials | Workspace header | Error body |
//! | --- | --- | --- | --- |
//! | [`OrreryApi`] (`/api/v1`) | `x-api-key` or `Authorization: Bearer` | `X-Workspace-Id` | `{"error": {...}}` |
//! | [`LangSmithApi`] (`/langsmith`) | `x-api-key` only; `Authorization`, `X-Service-Key` and `Cookie` are LangSmith's OAuth and service auth, answered with 401; an `x-api-key` of `undefined`, `null` or nothing is no key (the JS SDK sends `undefined` when none is configured) | `X-Tenant-Id` | `{"detail": ...}` |
//! | [`OtlpApi`] (`/v1/traces`, OTLP/gRPC) | `x-api-key` or `Authorization: Bearer`; an empty, `undefined` or `null` value is no key | `X-Workspace-Id` | `google.rpc.Status` (gRPC: status and trailers) |
//! | [`LangSmithOtlpApi`] (`/langsmith/otel/v1/traces`) | like [`OtlpApi`] (the LangSmith OpenTelemetry exporter sends `x-api-key`, empty without a key) | `X-Tenant-Id` | `google.rpc.Status` |
//!
//! (`docs/architecture.md` section 7, `docs/contracts/langsmith-compat.md`
//! sections 2.1 and 2.2.)

use axum::http::HeaderMap;
use axum::http::header::{AUTHORIZATION, COOKIE};
use axum::response::{IntoResponse as _, Response};
use orrery_core::error::{ErrorCode, HasErrorCode as _};

use crate::auth::AuthError;
use crate::error::{ApiError, LangSmithError};

/// The API key header both SDKs send.
pub const API_KEY_HEADER: &str = "x-api-key";
/// The workspace header of orrery's API.
pub const WORKSPACE_HEADER: &str = "x-workspace-id";
/// The workspace header of the LangSmith SDKs (`LANGSMITH_WORKSPACE_ID`).
pub const TENANT_HEADER: &str = "x-tenant-id";
/// LangSmith's service-key header (not supported).
pub const SERVICE_KEY_HEADER: &str = "x-service-key";

/// A credential as presented, not yet checked. Never log it.
pub struct PresentedKey(String);

impl PresentedKey {
    /// The presented text.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for PresentedKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PresentedKey([redacted])")
    }
}

/// An HTTP surface's authentication rules.
pub trait AuthSurface: Send + Sync + 'static {
    /// The header that selects (or must match) the workspace.
    const WORKSPACE_HEADER: &'static str;

    /// The credential of the request, if it has one.
    fn credential(headers: &HeaderMap) -> Result<Option<PresentedKey>, AuthError>;

    /// The response to a rejected request.
    fn reject(error: &AuthError) -> Response;
}

/// orrery's own API (`/api/v1`).
#[derive(Clone, Copy, Debug)]
pub struct OrreryApi;

/// The LangSmith-compatible API (`/langsmith`).
#[derive(Clone, Copy, Debug)]
pub struct LangSmithApi;

/// The single value of `name`, if present; several values or a value that
/// is not visible ASCII are malformed.
fn single<'a>(headers: &'a HeaderMap, name: &str) -> Result<Option<&'a str>, AuthError> {
    let mut values = headers.get_all(name).iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(AuthError::MalformedCredential);
    }
    let text = value.to_str().map_err(|_| AuthError::MalformedCredential)?;
    Ok(Some(text.trim()))
}

fn api_key_header(headers: &HeaderMap) -> Result<Option<PresentedKey>, AuthError> {
    Ok(single(headers, API_KEY_HEADER)?.map(|key| PresentedKey(key.to_owned())))
}

impl AuthSurface for OrreryApi {
    const WORKSPACE_HEADER: &'static str = WORKSPACE_HEADER;

    fn credential(headers: &HeaderMap) -> Result<Option<PresentedKey>, AuthError> {
        let api_key = api_key_header(headers)?;
        let bearer = match single(headers, AUTHORIZATION.as_str())? {
            None => None,
            Some(value) => {
                let (scheme, token) = value.split_once(' ').unwrap_or((value, ""));
                if !scheme.eq_ignore_ascii_case("bearer") {
                    return Err(AuthError::UnsupportedScheme);
                }
                Some(PresentedKey(token.trim().to_owned()))
            }
        };
        match (api_key, bearer) {
            (Some(key), Some(token)) if key.0 != token.0 => Err(AuthError::MalformedCredential),
            (Some(key), _) => Ok(Some(key)),
            (None, token) => Ok(token),
        }
    }

    fn reject(error: &AuthError) -> Response {
        ApiError::new(error.error_code(), error.to_string()).into_response()
    }
}

/// `x-api-key` values that mean "no key": the JS SDK (0.11.2) sends the
/// string `undefined` from its batch path when no key is configured, the
/// LangSmith OpenTelemetry exporter an empty value.
const NO_KEY_VALUES: [&str; 3] = ["", "undefined", "null"];

/// OTLP ingest (`/v1/traces` and OTLP/gRPC).
#[derive(Clone, Copy, Debug)]
pub struct OtlpApi;

/// OTLP ingest under the LangSmith prefix (`/langsmith/otel/v1/traces`),
/// where the LangSmith SDK's OpenTelemetry exporter sends.
#[derive(Clone, Copy, Debug)]
pub struct LangSmithOtlpApi;

/// An OTLP request's credential: `x-api-key` (what the LangSmith exporter
/// sends) or `Authorization: Bearer` (common for OpenTelemetry exporters and
/// Collectors); both at once must agree.
pub fn otlp_credential(headers: &HeaderMap) -> Result<Option<PresentedKey>, AuthError> {
    let api_key = api_key_header(headers)?.filter(|key| !NO_KEY_VALUES.contains(&key.0.as_str()));
    let bearer = match single(headers, AUTHORIZATION.as_str())? {
        None => None,
        Some(value) => {
            let (scheme, token) = value.split_once(' ').unwrap_or((value, ""));
            if !scheme.eq_ignore_ascii_case("bearer") {
                return Err(AuthError::UnsupportedScheme);
            }
            Some(PresentedKey(token.trim().to_owned()))
                .filter(|token| !NO_KEY_VALUES.contains(&token.0.as_str()))
        }
    };
    match (api_key, bearer) {
        (Some(key), Some(token)) if key.0 != token.0 => Err(AuthError::MalformedCredential),
        (Some(key), _) => Ok(Some(key)),
        (None, token) => Ok(token),
    }
}

/// An OTLP rejection without the request's encoding at hand: protobuf,
/// the default of OTLP/HTTP (handlers that know the encoding render it
/// themselves, [`crate::otlp::error_response`]).
fn otlp_reject(error: AuthError) -> Response {
    crate::otlp::error_response(
        error.error_code(),
        &error.to_string(),
        orrery_ingest::otlp::OtlpFormat::Protobuf,
    )
}

impl AuthSurface for OtlpApi {
    const WORKSPACE_HEADER: &'static str = WORKSPACE_HEADER;

    fn credential(headers: &HeaderMap) -> Result<Option<PresentedKey>, AuthError> {
        otlp_credential(headers)
    }

    fn reject(error: &AuthError) -> Response {
        otlp_reject(*error)
    }
}

impl AuthSurface for LangSmithOtlpApi {
    const WORKSPACE_HEADER: &'static str = TENANT_HEADER;

    fn credential(headers: &HeaderMap) -> Result<Option<PresentedKey>, AuthError> {
        otlp_credential(headers)
    }

    fn reject(error: &AuthError) -> Response {
        otlp_reject(*error)
    }
}

impl AuthSurface for LangSmithApi {
    const WORKSPACE_HEADER: &'static str = TENANT_HEADER;

    fn credential(headers: &HeaderMap) -> Result<Option<PresentedKey>, AuthError> {
        let api_key =
            api_key_header(headers)?.filter(|key| !NO_KEY_VALUES.contains(&key.0.as_str()));
        if api_key.is_none()
            && [AUTHORIZATION.as_str(), SERVICE_KEY_HEADER, COOKIE.as_str()]
                .iter()
                .any(|name| headers.contains_key(*name))
        {
            return Err(AuthError::UnsupportedScheme);
        }
        Ok(api_key)
    }

    fn reject(error: &AuthError) -> Response {
        // LangSmith never answers 404 or 400 for a workspace it cannot
        // use: a wrong tenant header is 403 (langsmith-compat 2.2).
        let code = match error.error_code() {
            ErrorCode::InvalidRequest => ErrorCode::Forbidden,
            code => code,
        };
        LangSmithError::new(code, error.to_string()).into_response()
    }
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.append(*name, HeaderValue::from_str(value).unwrap());
        }
        map
    }

    fn orrery(pairs: &[(&'static str, &str)]) -> Result<Option<String>, AuthError> {
        OrreryApi::credential(&headers(pairs)).map(|k| k.map(|k| k.0))
    }

    fn langsmith(pairs: &[(&'static str, &str)]) -> Result<Option<String>, AuthError> {
        LangSmithApi::credential(&headers(pairs)).map(|k| k.map(|k| k.0))
    }

    #[test]
    fn the_orrery_api_takes_an_api_key_or_a_bearer_token() {
        assert_eq!(orrery(&[]), Ok(None));
        assert_eq!(
            orrery(&[("x-api-key", " orr_k ")]),
            Ok(Some("orr_k".into()))
        );
        assert_eq!(
            orrery(&[("authorization", "Bearer orr_k")]),
            Ok(Some("orr_k".into()))
        );
        assert_eq!(
            orrery(&[("authorization", "bearer  orr_k")]),
            Ok(Some("orr_k".into()))
        );
        // The same key twice is fine; two different ones are not.
        assert_eq!(
            orrery(&[("x-api-key", "orr_k"), ("authorization", "Bearer orr_k")]),
            Ok(Some("orr_k".into()))
        );
        assert_eq!(
            orrery(&[("x-api-key", "orr_a"), ("authorization", "Bearer orr_b")]),
            Err(AuthError::MalformedCredential)
        );
        assert_eq!(
            orrery(&[("authorization", "Basic dXNlcjpwYXNz")]),
            Err(AuthError::UnsupportedScheme)
        );
        assert_eq!(
            orrery(&[("x-api-key", "a"), ("x-api-key", "b")]),
            Err(AuthError::MalformedCredential)
        );
        // Cookies are not credentials of the orrery API (no sessions yet).
        assert_eq!(orrery(&[("cookie", "session=1")]), Ok(None));
    }

    #[test]
    fn the_langsmith_api_takes_only_an_api_key() {
        assert_eq!(langsmith(&[]), Ok(None));
        assert_eq!(
            langsmith(&[("x-api-key", "orr_k")]),
            Ok(Some("orr_k".into()))
        );
        for unsupported in ["authorization", "x-service-key", "cookie"] {
            assert_eq!(
                langsmith(&[(unsupported, "Bearer orr_k")]),
                Err(AuthError::UnsupportedScheme),
                "{unsupported}"
            );
        }
        // With an API key, the other headers are ignored.
        assert_eq!(
            langsmith(&[("x-api-key", "orr_k"), ("cookie", "a=b")]),
            Ok(Some("orr_k".into()))
        );
        // What the JS SDK sends without a key is no key.
        for nothing in ["undefined", "null", " "] {
            assert_eq!(
                langsmith(&[("x-api-key", nothing)]),
                Ok(None),
                "{nothing:?}"
            );
        }
        assert_eq!(
            langsmith(&[("x-api-key", "undefined"), ("authorization", "Bearer x")]),
            Err(AuthError::UnsupportedScheme)
        );
    }

    fn otlp(pairs: &[(&'static str, &str)]) -> Result<Option<String>, AuthError> {
        otlp_credential(&headers(pairs)).map(|k| k.map(|k| k.0))
    }

    #[test]
    fn otlp_takes_an_api_key_or_a_bearer_token() {
        assert_eq!(otlp(&[]), Ok(None));
        assert_eq!(otlp(&[("x-api-key", "orr_k")]), Ok(Some("orr_k".into())));
        assert_eq!(
            otlp(&[("authorization", "Bearer orr_k")]),
            Ok(Some("orr_k".into()))
        );
        // The LangSmith exporter sends an empty key when it has none.
        for nothing in ["", "undefined"] {
            assert_eq!(otlp(&[("x-api-key", nothing)]), Ok(None), "{nothing:?}");
        }
        assert_eq!(
            otlp(&[("x-api-key", ""), ("authorization", "Bearer orr_k")]),
            Ok(Some("orr_k".into()))
        );
        assert_eq!(
            otlp(&[("x-api-key", "orr_a"), ("authorization", "Bearer orr_b")]),
            Err(AuthError::MalformedCredential)
        );
        assert_eq!(
            otlp(&[("authorization", "Basic x")]),
            Err(AuthError::UnsupportedScheme)
        );
        assert_eq!(otlp(&[("cookie", "a=b")]), Ok(None));
    }

    #[test]
    fn otlp_takes_the_same_key_in_both_headers() {
        assert_eq!(
            otlp(&[("x-api-key", "orr_k"), ("authorization", "Bearer orr_k")]),
            Ok(Some("orr_k".into()))
        );
    }

    #[test]
    fn both_otlp_surfaces_read_credentials_and_answer_as_otlp() {
        let pairs = headers(&[("x-api-key", "orr_k")]);
        let read = [
            OtlpApi::credential(&pairs),
            LangSmithOtlpApi::credential(&pairs),
        ];
        for credential in read {
            assert_eq!(credential.unwrap().unwrap().0, "orr_k");
        }
        let answers = [
            OtlpApi::reject(&AuthError::InvalidKey),
            LangSmithOtlpApi::reject(&AuthError::InvalidKey),
        ];
        for answer in answers {
            assert_eq!(answer.status(), 401);
            assert_eq!(answer.headers()["content-type"], "application/x-protobuf");
        }
    }

    #[test]
    fn presented_keys_never_print() {
        let key = PresentedKey("orr_secret".to_owned());
        assert_eq!(format!("{key:?}"), "PresentedKey([redacted])");
        assert_eq!(key.expose(), "orr_secret");
    }
}
