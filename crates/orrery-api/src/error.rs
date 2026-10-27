//! Error responses.
//!
//! The two HTTP surfaces answer errors in their own shape:
//!
//! - orrery's API (`/api/v1`, `api/openapi.yaml` `Error`):
//!   `{"error": {"code": "<stable code>", "message": "...", "details": {...}}}`;
//! - the LangSmith-compatible API (`/langsmith`,
//!   `docs/contracts/langsmith-compat.md` section 2.3), in `FastAPI`'s shape:
//!   `{"detail": "..."}`.
//!
//! The status comes from the [`ErrorCode`]; 429 and 503 carry
//! `Retry-After`. Messages never contain secrets or request bodies.

use axum::Json;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use orrery_core::error::ErrorCode;
use serde_json::{Map, Value, json};

/// Seconds a client is asked to wait after 429 or 503.
pub const RETRY_AFTER_SECONDS: u32 = 1;

fn status_of(code: ErrorCode) -> StatusCode {
    StatusCode::from_u16(code.http_status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
}

fn with_retry_after(code: ErrorCode, mut response: Response) -> Response {
    if matches!(code, ErrorCode::Overloaded | ErrorCode::Unavailable) {
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from(RETRY_AFTER_SECONDS));
    }
    response
}

/// An error of orrery's own API.
#[derive(Clone, Debug, PartialEq)]
pub struct ApiError {
    /// The category; decides the status and the `code`.
    pub code: ErrorCode,
    /// A human-readable message without secrets.
    pub message: String,
    /// Machine-readable details.
    pub details: Option<Map<String, Value>>,
}

impl ApiError {
    /// An error of category `code`.
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            details: None,
        }
    }

    /// The same error with `details`.
    #[must_use]
    pub fn with_details(mut self, details: Map<String, Value>) -> Self {
        self.details = Some(details);
        self
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut error = Map::new();
        error.insert("code".to_owned(), Value::from(self.code.as_str()));
        error.insert("message".to_owned(), Value::from(self.message));
        if let Some(details) = self.details {
            error.insert("details".to_owned(), Value::Object(details));
        }
        let response = (
            status_of(self.code),
            Json(json!({ "error": Value::Object(error) })),
        )
            .into_response();
        with_retry_after(self.code, response)
    }
}

/// An error of the LangSmith-compatible API.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LangSmithError {
    /// The category; decides the status.
    pub code: ErrorCode,
    /// The `detail` message, without secrets.
    pub detail: String,
}

impl LangSmithError {
    /// An error of category `code`.
    pub fn new(code: ErrorCode, detail: impl Into<String>) -> Self {
        Self {
            code,
            detail: detail.into(),
        }
    }
}

impl IntoResponse for LangSmithError {
    fn into_response(self) -> Response {
        let response =
            (status_of(self.code), Json(json!({ "detail": self.detail }))).into_response();
        with_retry_after(self.code, response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn body(response: Response) -> Value {
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn orrery_errors_follow_the_openapi_shape() {
        let response = ApiError::new(ErrorCode::NotFound, "no such project").into_response();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert!(response.headers().get(header::RETRY_AFTER).is_none());
        assert_eq!(
            body(response).await,
            json!({"error": {"code": "not_found", "message": "no such project"}})
        );

        let mut details = Map::new();
        details.insert("field".to_owned(), Value::from("name"));
        let response = ApiError::new(ErrorCode::Unavailable, "Postgres is unavailable")
            .with_details(details)
            .into_response();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(response.headers()[header::RETRY_AFTER], "1");
        assert_eq!(body(response).await["error"]["details"]["field"], "name");
    }

    #[tokio::test]
    async fn langsmith_errors_have_a_detail() {
        let response =
            LangSmithError::new(ErrorCode::Unauthorized, "invalid API key").into_response();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(body(response).await, json!({"detail": "invalid API key"}));
        let response = LangSmithError::new(ErrorCode::Overloaded, "busy").into_response();
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(response.headers()[header::RETRY_AFTER], "1");
    }
}
