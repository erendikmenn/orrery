//! Blob store errors.
//!
//! Messages name what failed without blob contents or credentials. Backend
//! errors keep `object_store`'s message only as a diagnostic
//! ([`BlobError::diagnostic`]); it can name keys and endpoints, which are
//! not secret but have no place in API responses.

use orrery_core::error::{ErrorCode, HasErrorCode};

/// An error of the blob store.
#[derive(Debug, thiserror::Error)]
pub enum BlobError {
    /// The blob store URL is not usable.
    #[error("invalid blob store URL: {0}")]
    InvalidUrl(&'static str),
    /// No blob has this key.
    #[error("blob not found")]
    NotFound,
    /// The key does not belong to the caller's workspace, or is not a key
    /// of the expected kind.
    #[error("blob key outside the workspace")]
    ForeignKey,
    /// A stored blob does not match its pointer (size, hash or
    /// compression).
    #[error("corrupt blob: {0}")]
    Corrupt(&'static str),
    /// A value or record is larger than the limit.
    #[error("too large: more than {limit} bytes")]
    TooLarge {
        /// The limit in bytes.
        limit: u64,
    },
    /// The archive buffer is full; retry later.
    #[error("the archive buffer is full")]
    Overloaded,
    /// The archive writer is shutting down.
    #[error("the archive writer is shutting down")]
    ShuttingDown,
    /// The blob store failed or could not be reached.
    #[error("blob store unavailable: {summary}")]
    Unavailable {
        /// What failed, without the backend's message.
        summary: &'static str,
        /// The backend's message (tests and local debugging only).
        diagnostic: String,
    },
    /// A local task failed (compression or hashing on the blocking pool).
    #[error("internal blob store error: {0}")]
    Internal(&'static str),
}

impl BlobError {
    /// The kind of error, as a metric label.
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::InvalidUrl(_) => "invalid_url",
            Self::NotFound => "not_found",
            Self::ForeignKey => "foreign_key",
            Self::Corrupt(_) => "corrupt",
            Self::TooLarge { .. } => "too_large",
            Self::Overloaded => "overloaded",
            Self::ShuttingDown => "shutting_down",
            Self::Unavailable { .. } => "unavailable",
            Self::Internal(_) => "internal",
        }
    }

    /// The backend's full message, which can name keys and endpoints. For
    /// tests and local debugging; never return it to a client.
    pub fn diagnostic(&self) -> Option<&str> {
        match self {
            Self::Unavailable { diagnostic, .. } => Some(diagnostic),
            _ => None,
        }
    }

    /// Maps an `object_store` error of the operation `summary`.
    pub(crate) fn store(summary: &'static str, err: object_store::Error) -> Self {
        match err {
            object_store::Error::NotFound { .. } => Self::NotFound,
            err => Self::Unavailable {
                summary,
                diagnostic: err.to_string(),
            },
        }
    }
}

impl HasErrorCode for BlobError {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::NotFound => ErrorCode::NotFound,
            Self::ForeignKey => ErrorCode::Forbidden,
            Self::TooLarge { .. } => ErrorCode::PayloadTooLarge,
            Self::Overloaded => ErrorCode::Overloaded,
            Self::ShuttingDown | Self::Unavailable { .. } => ErrorCode::Unavailable,
            // Never a 500 (X8): the store answered, with bytes that are not
            // what the pointer recorded, so the read fails as a bad
            // upstream answer with its own code (K1).
            Self::Corrupt(_) => ErrorCode::BlobCorrupt,
            Self::InvalidUrl(_) | Self::Internal(_) => ErrorCode::Internal,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_map_to_codes() {
        let missing = BlobError::store(
            "get",
            object_store::Error::NotFound {
                path: "k".to_owned(),
                source: "gone".into(),
            },
        );
        assert!(matches!(missing, BlobError::NotFound));
        assert_eq!(missing.error_code(), ErrorCode::NotFound);
        let failed = BlobError::store(
            "put",
            object_store::Error::Generic {
                store: "S3",
                source: "endpoint https://s3.example.com refused".into(),
            },
        );
        assert_eq!(failed.error_code(), ErrorCode::Unavailable);
        assert_eq!(failed.to_string(), "blob store unavailable: put");
        assert!(failed.diagnostic().unwrap().contains("s3.example.com"));
        assert_eq!(BlobError::ForeignKey.error_code(), ErrorCode::Forbidden);
        assert_eq!(BlobError::Overloaded.error_code(), ErrorCode::Overloaded);
    }

    #[test]
    fn a_corrupt_blob_is_its_own_code_never_internal() {
        let corrupt = BlobError::Corrupt("hash differs from the pointer");
        assert_eq!(corrupt.error_code(), ErrorCode::BlobCorrupt);
        assert_eq!(corrupt.error_code().http_status(), 502);
    }

    #[test]
    fn kinds_are_metric_labels() {
        assert_eq!(BlobError::NotFound.kind(), "not_found");
        assert_eq!(BlobError::Overloaded.kind(), "overloaded");
    }
}
