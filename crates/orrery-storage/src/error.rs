//! Storage errors.
//!
//! Engine-agnostic: no engine type appears in the public API. Messages
//! never contain stored values or query text, since engine error messages
//! can quote both; the engine's full message is kept only as a diagnostic
//! for tests ([`StorageError::diagnostic`]).

use orrery_core::error::{ErrorCode, HasErrorCode, ValidationError};

/// An error of the storage layer.
#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    /// The request is invalid (a query that failed validation).
    #[error("invalid request: {0}")]
    Invalid(#[from] ValidationError),
    /// A cursor that this engine did not issue, or issued for another
    /// query order.
    #[error("invalid cursor")]
    InvalidCursor,
    /// A cursor of this query in a newer version than this engine reads:
    /// a newer server issued it (ADR 0038).
    #[error("the cursor comes from a newer version")]
    CursorVersionUnsupported,
    /// The write buffer is full; retry later.
    #[error("the write buffer is full")]
    Overloaded,
    /// One write is larger than the whole write buffer.
    #[error("the write is larger than the write buffer ({limit} bytes)")]
    TooLarge {
        /// The buffer size in bytes.
        limit: usize,
    },
    /// The storage is shutting down and accepts no more writes.
    #[error("storage is shutting down")]
    ShuttingDown,
    /// The engine could not be reached or timed out.
    #[error("storage unavailable: {summary}")]
    Unavailable {
        /// A message without stored values or query text.
        summary: String,
        /// The engine's full message (tests only).
        diagnostic: String,
    },
    /// The engine rejected a request.
    #[error("storage error: {summary}")]
    Backend {
        /// A message without stored values or query text.
        summary: String,
        /// The engine's full message (tests only).
        diagnostic: String,
    },
    /// Stored data that violates an invariant of the data model.
    #[error("corrupt stored data: {0}")]
    Corrupt(String),
}

impl StorageError {
    /// The engine's full error message, which may quote query text and
    /// stored values. For tests and local debugging only: never log it or
    /// return it to a client.
    pub fn diagnostic(&self) -> Option<&str> {
        match self {
            Self::Unavailable { diagnostic, .. } | Self::Backend { diagnostic, .. } => {
                Some(diagnostic)
            }
            _ => None,
        }
    }

    /// The kind of error, as a metric label.
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Invalid(_) => "invalid",
            Self::InvalidCursor => "invalid_cursor",
            Self::CursorVersionUnsupported => "cursor_version_unsupported",
            Self::Overloaded => "overloaded",
            Self::TooLarge { .. } => "too_large",
            Self::ShuttingDown => "shutting_down",
            Self::Unavailable { .. } => "unavailable",
            Self::Backend { .. } => "backend",
            Self::Corrupt(_) => "corrupt",
        }
    }

    /// Whether the same request may succeed when retried later.
    pub fn is_retryable(&self) -> bool {
        self.error_code().is_retryable()
    }
}

impl HasErrorCode for StorageError {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::Invalid(_) | Self::InvalidCursor => ErrorCode::InvalidRequest,
            Self::CursorVersionUnsupported => ErrorCode::CursorVersionUnsupported,
            Self::Overloaded => ErrorCode::Overloaded,
            Self::TooLarge { .. } => ErrorCode::PayloadTooLarge,
            Self::ShuttingDown | Self::Unavailable { .. } => ErrorCode::Unavailable,
            Self::Backend { .. } | Self::Corrupt(_) => ErrorCode::Internal,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_map_to_codes() {
        let invalid = StorageError::from(ValidationError::new("limit", "too big"));
        assert_eq!(invalid.error_code(), ErrorCode::InvalidRequest);
        assert_eq!(invalid.to_string(), "invalid request: limit: too big");
        assert_eq!(StorageError::Overloaded.error_code(), ErrorCode::Overloaded);
        assert!(StorageError::Overloaded.is_retryable());
        assert_eq!(
            StorageError::TooLarge { limit: 1 }.error_code(),
            ErrorCode::PayloadTooLarge
        );
        let backend = StorageError::Backend {
            summary: "ClickHouse error 62 (SYNTAX_ERROR)".to_owned(),
            diagnostic: "Code: 62 ... 'secret value'".to_owned(),
        };
        assert!(!backend.to_string().contains("secret"));
        assert_eq!(backend.diagnostic(), Some("Code: 62 ... 'secret value'"));
        assert_eq!(StorageError::InvalidCursor.diagnostic(), None);
    }
}
