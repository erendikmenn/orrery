//! Errors of the metadata store.
//!
//! Postgres errors are classified once, here: constraint violations become
//! [`MetaError::Conflict`], [`MetaError::MissingReference`] or
//! [`MetaError::Invalid`] with the constraint's name, so callers can turn
//! them into 409, 404 or 400 without parsing messages; connection failures
//! become [`MetaError::Unavailable`], and so do the answers of a server that
//! is starting, stopping or out of resources, a retryable state whichever
//! step of a connection it shows at. Messages never contain stored values,
//! credentials or the connection URL.

use orrery_core::error::{ErrorCode, HasErrorCode};
use sqlx::error::ErrorKind;

/// Errors of the metadata store.
#[derive(Debug, thiserror::Error)]
pub enum MetaError {
    /// The connection URL does not parse. The URL is not repeated, since it
    /// may hold a password.
    #[error("invalid Postgres connection URL")]
    InvalidUrl,
    /// A unique constraint was violated (a taken name or id).
    #[error("conflicts with an existing row ({})", constraint_name(.constraint.as_deref()))]
    Conflict {
        /// The violated constraint or index.
        constraint: Option<String>,
    },
    /// A foreign key points at a row that does not exist (in this
    /// workspace).
    #[error("refers to a row that does not exist ({})", constraint_name(.constraint.as_deref()))]
    MissingReference {
        /// The violated foreign key.
        constraint: Option<String>,
    },
    /// A check or not-null constraint was violated.
    #[error("violates a constraint ({})", constraint_name(.constraint.as_deref()))]
    Invalid {
        /// The violated constraint.
        constraint: Option<String>,
    },
    /// A value for a `jsonb` column holds a number outside binary64.
    #[error("{field} holds a number outside the range of a 64-bit float")]
    NumberOutOfRange {
        /// The field the value came in.
        field: &'static str,
    },
    /// A cursor that this store did not issue.
    #[error("invalid cursor")]
    InvalidCursor,
    /// A cursor of this list in a newer version than this store reads: a
    /// newer server issued it (ADR 0038).
    #[error("the cursor comes from a newer version")]
    CursorVersionUnsupported,
    /// The system random number generator failed.
    #[error("the system random number generator failed")]
    RandomUnavailable,
    /// Postgres could not be reached, or no connection became free in time.
    #[error("Postgres unavailable: {0}")]
    Unavailable(sqlx::Error),
    /// Postgres rejected a request.
    #[error("Postgres error: {0}")]
    Database(sqlx::Error),
    /// Stored data that violates an invariant of the schema.
    #[error("corrupt stored data: {0}")]
    Corrupt(&'static str),
    /// Applying the migrations failed.
    #[error("Postgres migration failed: {0}")]
    Migrate(#[from] sqlx::migrate::MigrateError),
    /// A credential secret or data key could not be encrypted or
    /// decrypted (a shredded key, a master key this process lacks).
    #[error("credential encryption failed: {0}")]
    Encryption(#[from] orrery_core::crypto::CryptoError),
}

fn constraint_name(constraint: Option<&str>) -> &str {
    constraint.unwrap_or("unnamed")
}

impl MetaError {
    /// Whether this is a violation of `constraint`.
    pub fn violates(&self, constraint: &str) -> bool {
        match self {
            Self::Conflict { constraint: c }
            | Self::MissingReference { constraint: c }
            | Self::Invalid { constraint: c } => c.as_deref() == Some(constraint),
            _ => false,
        }
    }
}

/// Whether SQLSTATE `code` says the request may succeed later: a
/// serialization failure, deadlock or lock timeout, a lost connection (class
/// 08), a server that is shutting down or starting up (57P01 to 57P03), or
/// insufficient resources (class 53).
fn retryable_sqlstate(code: &str) -> bool {
    matches!(
        code,
        "40001" | "40P01" | "55P03" | "57P01" | "57P02" | "57P03"
    ) || code.starts_with("08")
        || code.starts_with("53")
}

impl From<sqlx::Error> for MetaError {
    fn from(err: sqlx::Error) -> Self {
        if let sqlx::Error::Database(db) = &err {
            if db.code().is_some_and(|code| retryable_sqlstate(&code)) {
                return Self::Unavailable(err);
            }
            let constraint = db.constraint().map(str::to_owned);
            // A value Postgres cannot hold (numeric_value_out_of_range) came
            // from the client, whichever column it reached.
            if db.code().as_deref() == Some("22003") {
                return Self::Invalid { constraint };
            }
            match db.kind() {
                ErrorKind::UniqueViolation => return Self::Conflict { constraint },
                ErrorKind::ForeignKeyViolation => return Self::MissingReference { constraint },
                ErrorKind::CheckViolation | ErrorKind::NotNullViolation => {
                    return Self::Invalid { constraint };
                }
                _ => {}
            }
        }
        match err {
            sqlx::Error::PoolTimedOut
            | sqlx::Error::PoolClosed
            | sqlx::Error::Io(_)
            | sqlx::Error::Tls(_)
            // A connection whose bytes make no sense, like a server restarting
            // answering an `SSLRequest` with an error message.
            | sqlx::Error::Protocol(_)
            | sqlx::Error::WorkerCrashed => Self::Unavailable(err),
            err => Self::Database(err),
        }
    }
}

impl HasErrorCode for MetaError {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::Conflict { .. } => ErrorCode::Conflict,
            Self::MissingReference { .. } => ErrorCode::NotFound,
            Self::Invalid { .. } | Self::NumberOutOfRange { .. } | Self::InvalidCursor => {
                ErrorCode::InvalidRequest
            }
            Self::CursorVersionUnsupported => ErrorCode::CursorVersionUnsupported,
            Self::Unavailable(_) => ErrorCode::Unavailable,
            Self::InvalidUrl
            | Self::RandomUnavailable
            | Self::Database(_)
            | Self::Corrupt(_)
            | Self::Migrate(_)
            | Self::Encryption(_) => ErrorCode::Internal,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_map_to_codes() {
        let conflict = MetaError::Conflict {
            constraint: Some("projects_name_idx".to_owned()),
        };
        assert_eq!(conflict.error_code(), ErrorCode::Conflict);
        assert!(conflict.violates("projects_name_idx"));
        assert!(!conflict.violates("projects_pkey"));
        assert_eq!(
            conflict.to_string(),
            "conflicts with an existing row (projects_name_idx)"
        );
        assert_eq!(
            MetaError::MissingReference { constraint: None }.error_code(),
            ErrorCode::NotFound
        );
        assert_eq!(
            MetaError::InvalidCursor.error_code(),
            ErrorCode::InvalidRequest
        );
        let unavailable = MetaError::from(sqlx::Error::PoolTimedOut);
        assert_eq!(unavailable.error_code(), ErrorCode::Unavailable);
        assert!(unavailable.error_code().is_retryable());
        assert_eq!(
            MetaError::from(sqlx::Error::RowNotFound).error_code(),
            ErrorCode::Internal
        );
    }
}
