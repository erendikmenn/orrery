//! Reading requests of the orrery API: JSON bodies, query strings and path
//! ids, with every failure answered in the API's error shape.
//!
//! A body must be declared as JSON (`application/json` or a `+json` type
//! such as `application/merge-patch+json`), else 415: besides following the
//! contract, this makes a cross-site request preflighted, so a page in a
//! browser cannot drive a local-mode orrery with a plain form post.
//! Messages name the invalid field and what was expected, never the value
//! that was sent.

use axum::extract::{FromRequest, FromRequestParts, Request};
use axum::http::request::Parts;
use axum::http::{HeaderMap, header};
use orrery_core::error::{ErrorCode, ValidationError};
use serde::de::DeserializeOwned;

use crate::error::ApiError;

/// The largest JSON request body.
pub const MAX_JSON_BODY: usize = 1 << 20;

/// A JSON request body.
#[derive(Clone, Copy, Debug)]
pub struct ApiJson<T>(pub T);

/// An optional JSON request body: none when the request has no body,
/// else a body read like [`ApiJson`].
#[derive(Clone, Copy, Debug)]
pub struct OptionalJson<T>(pub Option<T>);

impl<S, T> FromRequest<S> for OptionalJson<T>
where
    S: Send + Sync,
    T: DeserializeOwned,
{
    type Rejection = ApiError;

    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        let declared_empty = request
            .headers()
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.trim() == "0");
        let no_type = !request.headers().contains_key(header::CONTENT_TYPE);
        if declared_empty || no_type {
            // A body without a content type is still refused, below, when
            // it is not empty.
            let bytes = axum::body::to_bytes(request.into_body(), MAX_JSON_BODY)
                .await
                .map_err(|_| {
                    ApiError::new(ErrorCode::InvalidRequest, "the body could not be read")
                })?;
            if bytes.is_empty() {
                return Ok(Self(None));
            }
            return Err(ApiError::new(
                ErrorCode::UnsupportedMediaType,
                "the body must be JSON (Content-Type: application/json)",
            ));
        }
        ApiJson::<T>::from_request(request, state)
            .await
            .map(|ApiJson(value)| Self(Some(value)))
    }
}

/// The query string of a request.
#[derive(Clone, Copy, Debug)]
pub struct ApiQuery<T>(pub T);

/// Whether the request declares a JSON body.
fn is_json(headers: &HeaderMap) -> bool {
    let Some(value) = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    let essence = value
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    essence == "application/json"
        || (essence.starts_with("application/") && essence.ends_with("+json"))
}

/// The key `serde_json` marks raw text with. It refuses the same key in the
/// text, and its own ends the path of every error found there.
const RAW_TEXT_KEY: &str = "$serde_json::private::RawValue";

/// A deserialization message without the rejected value: serde's
/// `invalid type: string "x", expected u32` becomes
/// `invalid type, expected u32`.
fn without_value(message: &str) -> String {
    let message = message
        .rfind(" at line ")
        .map_or(message, |end| message.get(..end).unwrap_or(message));
    if message == "unsupported nesting of RawValue" {
        return format!("must not contain the key {RAW_TEXT_KEY}");
    }
    for prefix in ["invalid type", "invalid value", "unknown variant"] {
        if message.starts_with(prefix) {
            return match message.split_once(", expected ") {
                Some((_, expected)) => format!("{prefix}, expected {expected}"),
                None => prefix.to_owned(),
            };
        }
    }
    message.to_owned()
}

/// The field path of a deserialization error (`body` for the whole
/// document).
fn field_of(path: &serde_path_to_error::Path, root: &str) -> String {
    let path = path.to_string();
    let field = path.strip_suffix(RAW_TEXT_KEY).unwrap_or(&path);
    let field = field.strip_suffix('.').unwrap_or(field);
    if field.is_empty() {
        root.to_owned()
    } else {
        field.to_owned()
    }
}

/// Deserializes a JSON document.
pub fn decode_json<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, ApiError> {
    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    let value = serde_path_to_error::deserialize(&mut deserializer).map_err(|error| {
        let field = field_of(error.path(), "body");
        let inner = error.into_inner();
        let message = if inner.is_data() {
            without_value(&inner.to_string())
        } else {
            format!(
                "is not valid JSON (line {}, column {})",
                inner.line(),
                inner.column()
            )
        };
        ApiError::invalid(&ValidationError::new(field, message))
    })?;
    deserializer.end().map_err(|_| {
        ApiError::invalid(&ValidationError::new(
            "body",
            "has text after the JSON value",
        ))
    })?;
    Ok(value)
}

impl<S, T> FromRequest<S> for ApiJson<T>
where
    S: Send + Sync,
    T: DeserializeOwned,
{
    type Rejection = ApiError;

    async fn from_request(request: Request, _state: &S) -> Result<Self, Self::Rejection> {
        if !is_json(request.headers()) {
            return Err(ApiError::new(
                ErrorCode::UnsupportedMediaType,
                "the body must be JSON (Content-Type: application/json)",
            ));
        }
        let too_large = || {
            ApiError::new(
                ErrorCode::PayloadTooLarge,
                format!("the body must be at most {MAX_JSON_BODY} bytes"),
            )
        };
        let declared = request
            .headers()
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok());
        if declared.is_some_and(|length| length > MAX_JSON_BODY as u64) {
            return Err(too_large());
        }
        let bytes = axum::body::to_bytes(request.into_body(), MAX_JSON_BODY)
            .await
            .map_err(|error| {
                let limit = std::error::Error::source(&error)
                    .is_some_and(<dyn std::error::Error>::is::<http_body_util::LengthLimitError>);
                if limit {
                    too_large()
                } else {
                    ApiError::new(ErrorCode::InvalidRequest, "the body could not be read")
                }
            })?;
        decode_json(&bytes).map(ApiJson)
    }
}

impl<S, T> FromRequestParts<S> for ApiQuery<T>
where
    S: Send + Sync,
    T: DeserializeOwned,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let query =
            crate::langsmith::request::query_without_nul(parts.uri.query().unwrap_or_default());
        let deserializer =
            serde_urlencoded::Deserializer::new(form_urlencoded::parse(query.as_bytes()));
        serde_path_to_error::deserialize(deserializer)
            .map(ApiQuery)
            .map_err(|error| {
                let field = field_of(error.path(), "query");
                let message = without_value(&error.into_inner().to_string());
                ApiError::invalid(&ValidationError::new(field, message))
            })
    }
}

/// The longest name of a workspace, project or API key.
pub const MAX_NAME_BYTES: usize = 1_024;

/// Checks a name: 1 to [`MAX_NAME_BYTES`] bytes without NUL (which
/// Postgres text cannot store).
pub fn check_name(field: &str, name: &str) -> Result<(), ApiError> {
    if name.is_empty() || name.len() > MAX_NAME_BYTES || name.contains('\0') {
        return Err(ApiError::invalid(&ValidationError::new(
            field,
            format!("must be 1 to {MAX_NAME_BYTES} bytes without NUL characters"),
        )));
    }
    Ok(())
}

/// An id from the path; one that does not parse names no resource (404).
pub fn path_id<T: std::str::FromStr>(text: &str, what: &str) -> Result<T, ApiError> {
    text.parse().map_err(|_| ApiError::not_found(what))
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::HeaderValue;
    use serde::Deserialize;
    use serde_json::json;

    use super::*;

    #[derive(Debug, Deserialize, PartialEq)]
    struct Body1 {
        name: String,
        #[serde(default)]
        limit: Option<u32>,
    }

    fn request(content_type: Option<&str>, body: &str) -> Request {
        let mut builder = Request::post("/x");
        if let Some(content_type) = content_type {
            builder = builder.header(header::CONTENT_TYPE, content_type);
        }
        builder.body(Body::from(body.to_owned())).unwrap()
    }

    async fn json(content_type: Option<&str>, body: &str) -> Result<Body1, ApiError> {
        ApiJson::<Body1>::from_request(request(content_type, body), &())
            .await
            .map(|ApiJson(value)| value)
    }

    /// `serde_json` finds the key while it takes the text, before anything of
    /// ours can say which field of a filter held it (RUSTSEC-2026-0650).
    #[test]
    fn the_key_of_raw_text_is_refused_by_the_field_of_the_request() {
        #[derive(Debug, Deserialize)]
        struct Raw {
            #[serde(rename = "filter")]
            _filter: Box<serde_json::value::RawValue>,
        }
        let refused = |body: &str| {
            let error = decode_json::<Raw>(body.as_bytes()).unwrap_err();
            assert_eq!(error.code, ErrorCode::InvalidRequest);
            error.message
        };
        let body = json!({"filter": {"value": [{RAW_TEXT_KEY: "canary"}]}}).to_string();
        assert_eq!(
            refused(&body),
            format!("filter: must not contain the key {RAW_TEXT_KEY}")
        );
        let whole = json!({RAW_TEXT_KEY: "canary"}).to_string();
        let error = decode_json::<Box<serde_json::value::RawValue>>(whole.as_bytes()).unwrap_err();
        assert_eq!(
            error.message,
            format!("body: must not contain the key {RAW_TEXT_KEY}")
        );
    }

    #[tokio::test]
    async fn bodies_must_be_declared_json() {
        assert_eq!(
            json(Some("application/json; charset=utf-8"), r#"{"name": "a"}"#)
                .await
                .unwrap(),
            Body1 {
                name: "a".to_owned(),
                limit: None
            }
        );
        assert!(
            json(Some("application/merge-patch+json"), r#"{"name": "a"}"#)
                .await
                .is_ok()
        );
        for content_type in [None, Some("text/plain"), Some("multipart/form-data")] {
            let err = json(content_type, r#"{"name": "a"}"#).await.unwrap_err();
            assert_eq!(
                err.code,
                ErrorCode::UnsupportedMediaType,
                "{content_type:?}"
            );
        }
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("APPLICATION/JSON"),
        );
        assert!(is_json(&headers));
    }

    #[tokio::test]
    async fn errors_name_the_field_but_not_the_value() {
        let err = json(Some("application/json"), r#"{"name": 5}"#)
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidRequest);
        assert_eq!(err.details.as_ref().unwrap()["field"], "name");
        assert_eq!(err.message, "name: invalid type, expected a string");
        let err = json(
            Some("application/json"),
            r#"{"name": "x", "limit": "hunter2"}"#,
        )
        .await
        .unwrap_err();
        assert!(!err.message.contains("hunter2"), "{}", err.message);
        assert_eq!(err.details.as_ref().unwrap()["field"], "limit");
        let err = json(Some("application/json"), r#"{"limit": 1}"#)
            .await
            .unwrap_err();
        assert!(
            err.message.contains("missing field `name`"),
            "{}",
            err.message
        );
        let err = json(Some("application/json"), r#"{"name": "x"} trailing"#)
            .await
            .unwrap_err();
        assert_eq!(err.details.as_ref().unwrap()["field"], "body");
        let err = json(Some("application/json"), r#"{"name": "#)
            .await
            .unwrap_err();
        assert!(err.message.contains("not valid JSON"), "{}", err.message);
    }

    #[tokio::test]
    async fn oversized_bodies_are_refused() {
        let big = format!(r#"{{"name": "{}"}}"#, "x".repeat(MAX_JSON_BODY));
        let err = json(Some("application/json"), &big).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::PayloadTooLarge);
    }

    #[tokio::test]
    async fn queries_parse_with_errors_in_the_api_shape() {
        let parse = |uri: &str| {
            let (mut parts, ()) = Request::get(uri).body(()).unwrap().into_parts();
            async move {
                ApiQuery::<Body1>::from_request_parts(&mut parts, &())
                    .await
                    .map(|ApiQuery(value)| value)
            }
        };
        assert_eq!(
            parse("/x?name=a%20b&limit=3&other=1").await.unwrap(),
            Body1 {
                name: "a b".to_owned(),
                limit: Some(3)
            }
        );
        let err = parse("/x?name=a&limit=secret").await.unwrap_err();
        assert_eq!(err.details.as_ref().unwrap()["field"], "limit");
        assert!(!err.message.contains("secret"), "{}", err.message);
        assert!(parse("/x").await.is_err());
    }

    #[test]
    fn values_are_cut_from_messages() {
        assert_eq!(
            without_value("invalid type: string \"x\", expected u32 at line 1 column 5"),
            "invalid type, expected u32"
        );
        assert_eq!(
            without_value("unknown variant `zz`, expected `asc` or `desc`"),
            "unknown variant, expected `asc` or `desc`"
        );
        assert_eq!(without_value("invalid value: 3"), "invalid value");
        assert_eq!(
            without_value("missing field `name`"),
            "missing field `name`"
        );
        assert!(path_id::<orrery_core::ids::RunId>("nope", "run").is_err());
        assert!(check_name("name", "ok").is_ok());
        for bad in [
            String::new(),
            "a\0b".to_owned(),
            "x".repeat(MAX_NAME_BYTES + 1),
        ] {
            assert_eq!(
                check_name("name", &bad).unwrap_err().code,
                ErrorCode::InvalidRequest
            );
        }
    }
}
