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
//! `Retry-After`, except operator-controlled configuration failures.
//! Messages never contain secrets or request bodies.

use axum::Json;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use orrery_core::error::{ErrorCode, HasErrorCode as _, ValidationError};
use orrery_meta::MetaError;
use orrery_storage::StorageError;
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
    retry_after: bool,
}

impl ApiError {
    /// An error of category `code`.
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            details: None,
            retry_after: true,
        }
    }

    /// 503 whose recovery requires operator configuration, with no guessed delay.
    pub fn configuration_unavailable(message: impl Into<String>) -> Self {
        Self {
            retry_after: false,
            ..Self::new(ErrorCode::Unavailable, message)
        }
    }

    /// The same error with `details`.
    #[must_use]
    pub fn with_details(mut self, details: Map<String, Value>) -> Self {
        self.details = Some(details);
        self
    }

    /// 400 for an invalid field, naming it in `details.field`.
    pub fn invalid(error: &ValidationError) -> Self {
        let mut details = Map::new();
        details.insert("field".to_owned(), Value::from(error.field.clone()));
        Self::new(ErrorCode::InvalidRequest, error.to_string()).with_details(details)
    }

    /// 400 `cursor_version_unsupported` for a page cursor a newer server
    /// issued (ADR 0038): the client restarts from the first page.
    pub fn cursor_version_unsupported() -> Self {
        let mut details = Map::new();
        details.insert("field".to_owned(), Value::from("cursor"));
        Self::new(
            ErrorCode::CursorVersionUnsupported,
            "the cursor comes from a newer orrery version; restart from the first page",
        )
        .with_details(details)
    }

    /// 404 for a missing `what`.
    pub fn not_found(what: &str) -> Self {
        Self::new(ErrorCode::NotFound, format!("{what} not found"))
    }

    /// The error of a failed dependency (`store` names it in the
    /// message): 429 and 503 ask to retry, anything else is a 500 whose
    /// cause is logged, never returned.
    fn dependency(code: ErrorCode, store: &str, error: &dyn std::fmt::Display) -> Self {
        match code {
            ErrorCode::Overloaded => {
                Self::new(code, format!("the {store} is overloaded; retry later"))
            }
            ErrorCode::Unavailable => {
                tracing::warn!(error = %error, "the {store} is unavailable");
                Self::new(code, format!("the {store} is unavailable; retry later"))
            }
            ErrorCode::BlobCorrupt => {
                tracing::error!(error = %error, "a {store} blob failed its integrity check");
                Self::new(
                    code,
                    format!("a blob of the {store} failed its integrity check"),
                )
            }
            _ => {
                tracing::error!(error = %error, "a {store} request failed");
                Self::new(ErrorCode::Internal, "internal error")
            }
        }
    }
}

impl From<crate::auth::AuthError> for ApiError {
    fn from(error: crate::auth::AuthError) -> Self {
        Self::new(error.error_code(), error.to_string())
    }
}

impl From<ValidationError> for ApiError {
    fn from(error: ValidationError) -> Self {
        Self::invalid(&error)
    }
}

impl From<StorageError> for ApiError {
    fn from(error: StorageError) -> Self {
        match error {
            StorageError::Invalid(validation) => Self::invalid(&validation),
            StorageError::InvalidCursor => Self::invalid(&ValidationError::new(
                "cursor",
                "is not a cursor of this query",
            )),
            StorageError::CursorVersionUnsupported => Self::cursor_version_unsupported(),
            other => Self::dependency(other.error_code(), "trace store", &other),
        }
    }
}

impl From<MetaError> for ApiError {
    fn from(error: MetaError) -> Self {
        match error {
            MetaError::InvalidCursor => Self::invalid(&ValidationError::new(
                "cursor",
                "is not a cursor of this list",
            )),
            MetaError::CursorVersionUnsupported => Self::cursor_version_unsupported(),
            MetaError::Conflict { .. } => {
                Self::new(ErrorCode::Conflict, "conflicts with an existing resource")
            }
            MetaError::MissingReference { .. } => {
                Self::new(ErrorCode::NotFound, "a referenced resource does not exist")
            }
            MetaError::Invalid { .. } => {
                Self::new(ErrorCode::InvalidRequest, "a value is out of range")
            }
            MetaError::NumberOutOfRange { field } => Self::invalid(&ValidationError::new(
                field,
                "holds a number outside the range of a 64-bit float",
            )),
            other => Self::dependency(other.error_code(), "metadata store", &other),
        }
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
        if self.retry_after {
            with_retry_after(self.code, response)
        } else {
            response
        }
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
    async fn store_errors_never_leak_their_cause() {
        let response = ApiError::from(StorageError::Backend {
            summary: "ClickHouse error 62 (SYNTAX_ERROR)".to_owned(),
            diagnostic: "SELECT secret".to_owned(),
        })
        .into_response();
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let text = body(response).await.to_string();
        assert!(
            !text.contains("secret") && !text.contains("SYNTAX"),
            "{text}"
        );

        let response = ApiError::from(StorageError::Overloaded).into_response();
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(response.headers()[header::RETRY_AFTER], "1");

        let response = ApiError::from(StorageError::Invalid(ValidationError::new(
            "time_range.to",
            "must be after from",
        )))
        .into_response();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            body(response).await,
            json!({"error": {
                "code": "invalid_request",
                "message": "time_range.to: must be after from",
                "details": {"field": "time_range.to"}
            }})
        );
        let response = ApiError::from(MetaError::Conflict {
            constraint: Some("projects_name_idx".to_owned()),
        })
        .into_response();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let response = ApiError::from(MetaError::InvalidCursor).into_response();
        assert_eq!(body(response).await["error"]["details"]["field"], "cursor");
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
