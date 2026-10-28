//! Reading the LangSmith management and read requests: JSON bodies and
//! query strings with repeated keys (`GET /sessions?id=a&id=b`), answered
//! in LangSmith's error shape. A body that does not decode is 422, as
//! `FastAPI` answers a validation error; messages name the field, never the
//! value.

use std::collections::HashMap;

use axum::extract::{FromRequest, FromRequestParts, Request};
use axum::http::request::Parts;
use orrery_core::error::ErrorCode;
use serde::de::DeserializeOwned;

use crate::error::LangSmithError;

/// The largest JSON body of a management or read request.
pub const MAX_BODY: usize = 1 << 20;

/// A JSON request body.
#[derive(Clone, Debug)]
pub struct LangSmithJson<T>(pub T);

impl<S, T> FromRequest<S> for LangSmithJson<T>
where
    S: Send + Sync,
    T: DeserializeOwned,
{
    type Rejection = LangSmithError;

    async fn from_request(request: Request, _state: &S) -> Result<Self, Self::Rejection> {
        let bytes = axum::body::to_bytes(request.into_body(), MAX_BODY)
            .await
            .map_err(|_| {
                LangSmithError::new(
                    ErrorCode::PayloadTooLarge,
                    format!("the body must be at most {MAX_BODY} bytes"),
                )
            })?;
        crate::v1::extract::decode_json(&bytes)
            .map(LangSmithJson)
            .map_err(|error| LangSmithError::new(ErrorCode::Unprocessable, error.message))
    }
}

/// The query string as a multimap, in order.
#[derive(Clone, Debug, Default)]
pub struct QueryParams {
    values: HashMap<String, Vec<String>>,
}

/// `query` (a URI's query string) with every percent-encoded NUL
/// (`%00`, the only way a query holds one) as U+FFFD: Postgres text
/// rejects NUL, and values stored in Postgres had theirs replaced so, so
/// a filter holding one matches what it would.
pub(crate) fn query_without_nul(query: &str) -> std::borrow::Cow<'_, str> {
    if query.contains("%00") {
        std::borrow::Cow::Owned(query.replace("%00", "%EF%BF%BD"))
    } else {
        std::borrow::Cow::Borrowed(query)
    }
}

impl QueryParams {
    /// Parses a query string (NUL read as U+FFFD, [`query_without_nul`]).
    pub fn parse(query: &str) -> Self {
        let mut values: HashMap<String, Vec<String>> = HashMap::new();
        let query = query_without_nul(query);
        for (key, value) in form_urlencoded::parse(query.as_bytes()) {
            values
                .entry(key.into_owned())
                .or_default()
                .push(value.into_owned());
        }
        Self { values }
    }

    /// The last value of `key`.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.values
            .get(key)
            .and_then(|values| values.last())
            .map(String::as_str)
    }

    /// Every value of `key`.
    pub fn all(&self, key: &str) -> &[String] {
        self.values.get(key).map_or(&[], Vec::as_slice)
    }

    /// A boolean (`true`/`false` in any case, `1`/`0`), or 422.
    pub fn flag(&self, key: &str) -> Result<Option<bool>, LangSmithError> {
        self.get(key)
            .map(|text| match text.to_ascii_lowercase().as_str() {
                "true" | "1" => Ok(true),
                "false" | "0" => Ok(false),
                _ => Err(invalid(key, "must be true or false")),
            })
            .transpose()
    }

    /// A parsed value, or 422.
    pub fn parsed<T: std::str::FromStr>(
        &self,
        key: &str,
        expected: &str,
    ) -> Result<Option<T>, LangSmithError> {
        self.get(key)
            .map(|text| text.parse().map_err(|_| invalid(key, expected)))
            .transpose()
    }
}

/// 422 for an invalid query parameter or field.
pub fn invalid(field: &str, message: &str) -> LangSmithError {
    LangSmithError::new(ErrorCode::Unprocessable, format!("{field}: {message}"))
}

impl<S: Send + Sync> FromRequestParts<S> for QueryParams {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        Ok(Self::parse(parts.uri.query().unwrap_or_default()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_keys_and_flags() {
        let params = QueryParams::parse("id=a&id=b&limit=3&include_stats=True&x=%20y");
        assert_eq!(params.all("id"), ["a", "b"]);
        assert_eq!(params.get("x"), Some(" y"));
        assert_eq!(params.flag("include_stats").unwrap(), Some(true));
        assert_eq!(params.flag("missing").unwrap(), None);
        assert_eq!(params.parsed::<u32>("limit", "a number").unwrap(), Some(3));
        assert!(params.parsed::<u32>("x", "a number").is_err());
        assert!(QueryParams::parse("f=maybe").flag("f").is_err());
        assert!(params.all("none").is_empty());
        let nul = QueryParams::parse("name=a%00b&tag=%00");
        assert_eq!(nul.get("name"), Some("a\u{FFFD}b"));
        assert_eq!(nul.get("tag"), Some("\u{FFFD}"));
    }
}
