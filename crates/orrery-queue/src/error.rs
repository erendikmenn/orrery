//! Errors of the job queue.

use std::time::Duration;

use orrery_core::error::{ErrorCode, HasErrorCode, ValidationError};
use orrery_meta::MetaError;

/// Why a queue operation failed. Messages never carry payloads, results
/// or keys.
#[derive(Debug, thiserror::Error)]
pub enum QueueError {
    /// No such job (in this workspace, for scoped calls).
    #[error("job not found")]
    NotFound,
    /// The lease named by a worker's call is not the job's current lease
    /// (it expired and the job was requeued or leased again, or the job
    /// was cancelled).
    #[error("the lease is no longer current")]
    LeaseLost,
    /// The job is not in a state that allows the change.
    #[error("{0}")]
    Conflict(&'static str),
    /// An invalid request.
    #[error(transparent)]
    Invalid(#[from] ValidationError),
    /// No rate-limit room for another LLM call of this lease yet.
    #[error("the credential's rate limit is exhausted; retry later")]
    RateLimited {
        /// When the bucket will hold enough again.
        retry_after: Duration,
    },
    /// The system random number generator failed (job keys).
    #[error("the system random number generator failed")]
    RandomUnavailable,
    /// Postgres failed or is unavailable.
    #[error(transparent)]
    Store(#[from] MetaError),
    /// Stored data that violates an invariant.
    #[error("corrupt stored job: {0}")]
    Corrupt(&'static str),
}

impl From<sqlx::Error> for QueueError {
    fn from(error: sqlx::Error) -> Self {
        Self::Store(MetaError::from(error))
    }
}

impl HasErrorCode for QueueError {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::NotFound => ErrorCode::NotFound,
            Self::LeaseLost | Self::Conflict(_) => ErrorCode::Conflict,
            Self::Invalid(_) => ErrorCode::InvalidRequest,
            Self::RateLimited { .. } => ErrorCode::Overloaded,
            Self::Store(error) => error.error_code(),
            Self::RandomUnavailable | Self::Corrupt(_) => ErrorCode::Internal,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_map_to_statuses() {
        assert_eq!(QueueError::NotFound.error_code().http_status(), 404);
        assert_eq!(QueueError::LeaseLost.error_code().http_status(), 409);
        assert_eq!(
            QueueError::RateLimited {
                retry_after: Duration::from_secs(1)
            }
            .error_code()
            .http_status(),
            429
        );
        assert_eq!(
            QueueError::from(sqlx::Error::PoolTimedOut)
                .error_code()
                .http_status(),
            503
        );
    }
}
