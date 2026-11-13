//! Error categories shared by every crate.
//!
//! Each crate defines its own error enums with `thiserror`; this module
//! gives them a common, stable classification. Transport layers map an
//! [`ErrorCode`] to an HTTP status and to the `code` of the orrery API error
//! body (`api/openapi.yaml`, `Error`), so a storage or validation failure
//! surfaces with the same status wherever it happens.

use std::fmt;

/// A stable, machine-readable error category.
///
/// The string form ([`ErrorCode::as_str`]) is part of the API contract and
/// never changes for an existing variant.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ErrorCode {
    /// The request is malformed or invalid as a whole (HTTP 400).
    InvalidRequest,
    /// Missing, invalid, expired or revoked credentials (HTTP 401).
    Unauthorized,
    /// The credentials do not allow this action or workspace (HTTP 403).
    Forbidden,
    /// The addressed resource does not exist in this workspace (HTTP 404).
    NotFound,
    /// The request conflicts with the current state (HTTP 409).
    Conflict,
    /// The request or a decompressed body is too large (HTTP 413).
    PayloadTooLarge,
    /// A single operation could be read but is invalid (HTTP 422).
    Unprocessable,
    /// The server is over its buffer or rate budget; retry later (HTTP 429).
    Overloaded,
    /// A dependency (database, blob store) is unavailable (HTTP 503).
    Unavailable,
    /// An unexpected server-side failure (HTTP 500).
    Internal,
    /// An endpoint of a compatible API that orrery does not implement
    /// (HTTP 501).
    NotImplemented,
    /// The path exists but not with this method (HTTP 405).
    MethodNotAllowed,
    /// The body's `Content-Type` is not one the endpoint reads (HTTP 415).
    UnsupportedMediaType,
    /// A provider orrery called on the client's behalf failed or could not
    /// be reached (HTTP 502).
    BadGateway,
    /// A provider orrery called on the client's behalf did not answer in
    /// time (HTTP 504).
    GatewayTimeout,
    /// A stored blob (an offloaded payload, an attachment, an archive
    /// segment) failed its integrity check: its bytes are not what its
    /// pointer recorded (HTTP 502). Retrying reads the same bytes.
    BlobCorrupt,
    /// A page cursor of a newer version than this server reads (HTTP
    /// 400): a client restarts the walk from the first page (ADR 0038).
    CursorVersionUnsupported,
}

impl ErrorCode {
    /// Every variant, in declaration order.
    pub const ALL: [Self; 17] = [
        Self::InvalidRequest,
        Self::Unauthorized,
        Self::Forbidden,
        Self::NotFound,
        Self::Conflict,
        Self::PayloadTooLarge,
        Self::Unprocessable,
        Self::Overloaded,
        Self::Unavailable,
        Self::Internal,
        Self::NotImplemented,
        Self::MethodNotAllowed,
        Self::UnsupportedMediaType,
        Self::BadGateway,
        Self::GatewayTimeout,
        Self::BlobCorrupt,
        Self::CursorVersionUnsupported,
    ];

    /// The stable string used as the `code` of API error bodies.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidRequest => "invalid_request",
            Self::Unauthorized => "unauthorized",
            Self::Forbidden => "forbidden",
            Self::NotFound => "not_found",
            Self::Conflict => "conflict",
            Self::PayloadTooLarge => "payload_too_large",
            Self::Unprocessable => "unprocessable",
            Self::Overloaded => "overloaded",
            Self::Unavailable => "unavailable",
            Self::Internal => "internal",
            Self::NotImplemented => "not_implemented",
            Self::MethodNotAllowed => "method_not_allowed",
            Self::UnsupportedMediaType => "unsupported_media_type",
            Self::BadGateway => "bad_gateway",
            Self::GatewayTimeout => "gateway_timeout",
            Self::BlobCorrupt => "blob_corrupt",
            Self::CursorVersionUnsupported => "cursor_version_unsupported",
        }
    }

    /// The HTTP status code for this category.
    pub const fn http_status(self) -> u16 {
        match self {
            Self::InvalidRequest | Self::CursorVersionUnsupported => 400,
            Self::Unauthorized => 401,
            Self::Forbidden => 403,
            Self::NotFound => 404,
            Self::Conflict => 409,
            Self::PayloadTooLarge => 413,
            Self::Unprocessable => 422,
            Self::Overloaded => 429,
            Self::Unavailable => 503,
            Self::Internal => 500,
            Self::NotImplemented => 501,
            Self::MethodNotAllowed => 405,
            Self::UnsupportedMediaType => 415,
            Self::BadGateway | Self::BlobCorrupt => 502,
            Self::GatewayTimeout => 504,
        }
    }

    /// Whether a client may retry the same request later and expect it to
    /// succeed.
    pub const fn is_retryable(self) -> bool {
        matches!(
            self,
            Self::Overloaded
                | Self::Unavailable
                | Self::Internal
                | Self::BadGateway
                | Self::GatewayTimeout
        )
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// An error that knows its [`ErrorCode`].
pub trait HasErrorCode {
    /// The category of this error.
    fn error_code(&self) -> ErrorCode;
}

/// One invalid field of a request.
///
/// `field` is a dotted path into the request (`time_range.from`,
/// `filter.filters[2].value`); `message` says what is wrong without
/// repeating the rejected value, so it never echoes request contents.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{field}: {message}")]
pub struct ValidationError {
    /// Path of the invalid field.
    pub field: String,
    /// What is wrong with it.
    pub message: String,
}

impl ValidationError {
    /// A validation error for `field`.
    pub fn new(field: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            message: message.into(),
        }
    }

    /// The same error with `prefix` prepended to the field path.
    #[must_use]
    pub fn within(mut self, prefix: &str) -> Self {
        self.field = if self.field.is_empty() {
            prefix.to_owned()
        } else if self.field.starts_with('[') {
            format!("{prefix}{}", self.field)
        } else {
            format!("{prefix}.{}", self.field)
        };
        self
    }
}

impl HasErrorCode for ValidationError {
    fn error_code(&self) -> ErrorCode {
        ErrorCode::InvalidRequest
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn codes_and_statuses_are_distinct_and_stable() {
        let names: HashSet<_> = ErrorCode::ALL.iter().map(|c| c.as_str()).collect();
        assert_eq!(names.len(), ErrorCode::ALL.len());
        assert_eq!(ErrorCode::NotFound.as_str(), "not_found");
        assert_eq!(ErrorCode::NotFound.http_status(), 404);
        assert_eq!(ErrorCode::Overloaded.http_status(), 429);
        assert_eq!(ErrorCode::NotImplemented.http_status(), 501);
        assert!(!ErrorCode::NotImplemented.is_retryable());
        assert_eq!(ErrorCode::MethodNotAllowed.http_status(), 405);
        assert_eq!(ErrorCode::UnsupportedMediaType.http_status(), 415);
        assert_eq!(
            ErrorCode::UnsupportedMediaType.as_str(),
            "unsupported_media_type"
        );
        assert_eq!(ErrorCode::Unavailable.to_string(), "unavailable");
        assert!(ErrorCode::Unavailable.is_retryable());
        assert!(!ErrorCode::InvalidRequest.is_retryable());
    }

    #[test]
    fn a_newer_cursor_is_a_bad_request_with_its_own_code() {
        assert_eq!(
            ErrorCode::CursorVersionUnsupported.as_str(),
            "cursor_version_unsupported"
        );
        assert_eq!(ErrorCode::CursorVersionUnsupported.http_status(), 400);
        assert!(!ErrorCode::CursorVersionUnsupported.is_retryable());
    }

    #[test]
    fn a_corrupt_blob_is_a_bad_gateway_that_retrying_does_not_fix() {
        assert_eq!(ErrorCode::BlobCorrupt.as_str(), "blob_corrupt");
        assert_eq!(ErrorCode::BlobCorrupt.http_status(), 502);
        assert!(!ErrorCode::BlobCorrupt.is_retryable());
    }

    #[test]
    fn validation_errors_nest_field_paths() {
        let err = ValidationError::new("value", "must be a number")
            .within("[2]")
            .within("filters")
            .within("filter");
        assert_eq!(err.field, "filter.filters[2].value");
        assert_eq!(err.to_string(), "filter.filters[2].value: must be a number");
        assert_eq!(ValidationError::new("", "x").within("a").field, "a");
        assert_eq!(err.error_code(), ErrorCode::InvalidRequest);
    }
}
