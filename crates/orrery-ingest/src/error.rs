//! Errors of an ingest request as a whole, and the reasons single
//! operations are dropped.
//!
//! A batch request (`/runs/batch`, `/runs/multipart`) fails as a whole
//! only for an unreadable body or a server-side failure; an invalid
//! operation in it is dropped and counted under a [`RejectReason`]
//! (`docs/contracts/langsmith-compat.md` section 2.5). The single-operation
//! endpoints answer an invalid operation with an [`IngestError`]. Messages
//! never repeat request contents.

use orrery_blob::BlobError;
use orrery_core::error::{ErrorCode, HasErrorCode};
use orrery_meta::MetaError;
use orrery_storage::StorageError;

use crate::json::JsonError;
use crate::langsmith::op::OpError;

/// Why a request failed as a whole.
#[derive(Debug, thiserror::Error)]
pub enum IngestError {
    /// The body could not be read from the connection.
    #[error("the request body could not be read")]
    BodyRead,
    /// The client stopped sending the body, or sent it too slowly.
    #[error("the request body stalled or took too long to arrive")]
    BodyStalled,
    /// The body is larger than the limit.
    #[error("the request body is larger than {limit} bytes")]
    BodyTooLarge {
        /// The limit in bytes.
        limit: usize,
    },
    /// The decompressed body is larger than the limit.
    #[error("the decompressed request body is larger than {limit} bytes")]
    DecodedTooLarge {
        /// The limit in bytes.
        limit: usize,
    },
    /// The request holds more operations than the limit.
    #[error("the request holds more than {limit} operations; send them in several requests")]
    TooManyOperations {
        /// The limit.
        limit: usize,
    },
    /// The multipart request holds more parts than the limit.
    #[error("the request holds more than {limit} parts; send them in several requests")]
    TooManyParts {
        /// The limit.
        limit: usize,
    },
    /// What the body decodes into would not fit in the memory of all the
    /// requests in flight together.
    #[error(
        "the request decodes into more than {limit} bytes of memory; send it in several requests"
    )]
    ExpandsTooMuch {
        /// The limit in bytes.
        limit: usize,
    },
    /// A `Content-Encoding` other than gzip, zstd or identity.
    #[error("unsupported Content-Encoding (use gzip or zstd)")]
    UnsupportedEncoding,
    /// The body cannot be read at all: a corrupt compression stream, a
    /// broken multipart envelope, a body that is not JSON.
    #[error("the request body is not readable: {0}")]
    Unreadable(&'static str),
    /// The body parses but is invalid as a whole (an empty batch).
    #[error("{0}")]
    Invalid(&'static str),
    /// The operation of a single-operation endpoint is invalid.
    #[error("invalid run: {0}")]
    InvalidOperation(#[from] OpError),
    /// The operation names a project id that does not exist.
    #[error("unknown session_id")]
    UnknownProject,
    /// The run's start time is outside the accepted window.
    #[error("start_time is outside the accepted window")]
    OutOfWindow,
    /// `POST /runs` for a run that was already created.
    #[error("the run already exists")]
    Conflict,
    /// `PATCH /runs/{id}` without identity for a run that is not stored.
    #[error("run not found")]
    RunNotFound,
    /// The operation names a deleted trace (ADR 0034).
    #[error("the trace was deleted")]
    TraceDeleted,
    /// The ingest buffers are full; retry later.
    #[error("orrery is overloaded; retry later")]
    Overloaded,
    /// A store is unavailable or shutting down; retry later.
    #[error("{0} is unavailable; retry later")]
    Unavailable(&'static str),
    /// A leased job's key sent what its grants do not allow (another
    /// trace or project, feedback or attachments).
    #[error("the job key does not allow this: {0}")]
    Forbidden(&'static str),
    /// An unexpected failure.
    #[error("ingest failed: {0}")]
    Internal(&'static str),
    /// A stored blob failed its integrity check (the check that failed).
    #[error("a stored blob failed its integrity check: {0}")]
    BlobCorrupt(&'static str),
}

impl IngestError {
    /// The kind of error, as a metric label.
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::BodyRead => "body_read",
            Self::BodyStalled => "body_stalled",
            Self::BodyTooLarge { .. } => "body_too_large",
            Self::DecodedTooLarge { .. } => "decoded_too_large",
            Self::TooManyOperations { .. } => "too_many_operations",
            Self::TooManyParts { .. } => "too_many_parts",
            Self::ExpandsTooMuch { .. } => "expands_too_much",
            Self::UnsupportedEncoding => "unsupported_encoding",
            Self::Unreadable(_) => "unreadable",
            Self::Invalid(_) => "invalid",
            Self::InvalidOperation(_) => "invalid_operation",
            Self::UnknownProject => "unknown_project",
            Self::OutOfWindow => "out_of_window",
            Self::Conflict => "conflict",
            Self::RunNotFound => "run_not_found",
            Self::TraceDeleted => "trace_deleted",
            Self::Overloaded => "overloaded",
            Self::Unavailable(_) => "unavailable",
            Self::Forbidden(_) => "forbidden",
            Self::Internal(_) => "internal",
            Self::BlobCorrupt(_) => "blob_corrupt",
        }
    }
}

impl HasErrorCode for IngestError {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::BodyRead | Self::BodyStalled | Self::Invalid(_) => ErrorCode::InvalidRequest,
            Self::BodyTooLarge { .. }
            | Self::DecodedTooLarge { .. }
            | Self::TooManyOperations { .. }
            | Self::TooManyParts { .. }
            | Self::ExpandsTooMuch { .. } => ErrorCode::PayloadTooLarge,
            Self::UnsupportedEncoding
            | Self::Unreadable(_)
            | Self::InvalidOperation(_)
            | Self::UnknownProject
            | Self::OutOfWindow => ErrorCode::Unprocessable,
            Self::Conflict => ErrorCode::Conflict,
            Self::RunNotFound | Self::TraceDeleted => ErrorCode::NotFound,
            Self::Overloaded => ErrorCode::Overloaded,
            Self::Unavailable(_) => ErrorCode::Unavailable,
            Self::Forbidden(_) => ErrorCode::Forbidden,
            Self::Internal(_) => ErrorCode::Internal,
            Self::BlobCorrupt(_) => ErrorCode::BlobCorrupt,
        }
    }
}

impl From<StorageError> for IngestError {
    fn from(err: StorageError) -> Self {
        match err {
            StorageError::Overloaded => Self::Overloaded,
            StorageError::TooLarge { limit } => Self::BodyTooLarge { limit },
            StorageError::ShuttingDown | StorageError::Unavailable { .. } => {
                Self::Unavailable("the trace store")
            }
            other => {
                tracing::error!(error = %other, "trace store write failed");
                Self::Internal("the trace store failed")
            }
        }
    }
}

impl From<BlobError> for IngestError {
    fn from(err: BlobError) -> Self {
        match err {
            BlobError::Overloaded => Self::Overloaded,
            BlobError::TooLarge { limit } => Self::BodyTooLarge {
                limit: usize::try_from(limit).unwrap_or(usize::MAX),
            },
            BlobError::ShuttingDown | BlobError::Unavailable { .. } | BlobError::NotFound => {
                Self::Unavailable("the blob store")
            }
            // Never a 500 (K1): the bytes are not what their pointer recorded.
            BlobError::Corrupt(check) => Self::BlobCorrupt(check),
            other => {
                tracing::error!(error = %other, "blob store write failed");
                Self::Internal("the blob store failed")
            }
        }
    }
}

impl From<MetaError> for IngestError {
    fn from(err: MetaError) -> Self {
        if err.error_code() == ErrorCode::Unavailable {
            Self::Unavailable("the metadata store")
        } else {
            tracing::error!(error = %err, "metadata store request failed");
            Self::Internal("the metadata store failed")
        }
    }
}

/// Why one operation (or part) of a batch, or one OTLP span, was dropped
/// (`orrery_ingest_rejected_operations_total{reason}`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RejectReason {
    /// A part or operation that is not JSON (or not an object).
    InvalidJson,
    /// A field of the wrong type or value.
    InvalidField,
    /// A `dotted_order` that does not parse or contradicts the ids.
    InvalidDottedOrder,
    /// An unknown `session_id`.
    UnknownProject,
    /// A start time outside the accepted window.
    OutOfWindow,
    /// A field part or attachment without its operation's main part.
    MissingMainPart,
    /// An update without identity of a run that is not stored.
    UnknownRun,
    /// A part whose name or content cannot be used.
    InvalidPart,
    /// A feedback part that is not valid feedback.
    InvalidFeedback,
    /// An OTLP span whose trace, span or parent span id is invalid.
    InvalidId,
    /// An operation or feedback entry of a deleted trace.
    TraceDeleted,
    /// A part or operation whose JSON nests deeper than
    /// [`orrery_core::json::MAX_DEPTH`] levels.
    TooDeep,
}

impl RejectReason {
    /// Every reason.
    pub const ALL: [Self; 12] = [
        Self::InvalidJson,
        Self::InvalidField,
        Self::InvalidDottedOrder,
        Self::UnknownProject,
        Self::OutOfWindow,
        Self::MissingMainPart,
        Self::UnknownRun,
        Self::InvalidPart,
        Self::InvalidFeedback,
        Self::InvalidId,
        Self::TraceDeleted,
        Self::TooDeep,
    ];

    /// The metric label.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidJson => "invalid_json",
            Self::InvalidField => "invalid_field",
            Self::InvalidDottedOrder => "invalid_dotted_order",
            Self::UnknownProject => "unknown_project",
            Self::OutOfWindow => "start_time_out_of_window",
            Self::MissingMainPart => "missing_main_part",
            Self::UnknownRun => "unknown_run",
            Self::InvalidPart => "invalid_part",
            Self::InvalidFeedback => "invalid_feedback",
            Self::InvalidId => "invalid_id",
            Self::TraceDeleted => "trace_deleted",
            Self::TooDeep => "json_too_deep",
        }
    }

    /// The reason a part that does not parse is dropped for.
    pub const fn of_json(err: &JsonError) -> Self {
        match err {
            JsonError::Invalid { .. } => Self::InvalidJson,
            JsonError::TooDeep => Self::TooDeep,
        }
    }

    /// The reason an invalid operation is dropped for.
    pub fn of(err: &OpError) -> Self {
        if err.field == "dotted_order" {
            Self::InvalidDottedOrder
        } else {
            Self::InvalidField
        }
    }

    /// The position in [`RejectReason::ALL`].
    pub const fn index(self) -> usize {
        self as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_map_to_the_contract_statuses() {
        for (error, status) in [
            (IngestError::BodyRead, 400),
            (IngestError::BodyStalled, 400),
            (IngestError::Invalid("empty batch"), 400),
            (IngestError::BodyTooLarge { limit: 1 }, 413),
            (IngestError::DecodedTooLarge { limit: 1 }, 413),
            (IngestError::TooManyOperations { limit: 1 }, 413),
            (IngestError::TooManyParts { limit: 1 }, 413),
            (IngestError::ExpandsTooMuch { limit: 1 }, 413),
            (IngestError::UnsupportedEncoding, 422),
            (IngestError::Unreadable("multipart"), 422),
            (
                IngestError::InvalidOperation(OpError::new("id", "is required")),
                422,
            ),
            (IngestError::UnknownProject, 422),
            (IngestError::OutOfWindow, 422),
            (IngestError::Conflict, 409),
            (IngestError::RunNotFound, 404),
            (IngestError::TraceDeleted, 404),
            (IngestError::Overloaded, 429),
            (IngestError::Unavailable("x"), 503),
            (IngestError::Internal("x"), 500),
        ] {
            assert_eq!(error.error_code().http_status(), status, "{error:?}");
            assert!(
                error
                    .kind()
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b == b'_'),
                "{error:?}"
            );
        }
        assert_eq!(
            IngestError::from(StorageError::Overloaded).error_code(),
            ErrorCode::Overloaded
        );
        assert_eq!(
            IngestError::from(BlobError::ShuttingDown).error_code(),
            ErrorCode::Unavailable
        );
    }

    #[test]
    fn reasons_have_distinct_labels_in_order() {
        for (index, reason) in RejectReason::ALL.iter().enumerate() {
            assert_eq!(reason.index(), index);
        }
        let labels: std::collections::HashSet<_> =
            RejectReason::ALL.iter().map(|r| r.as_str()).collect();
        assert_eq!(labels.len(), RejectReason::ALL.len());
        assert_eq!(
            RejectReason::of(&OpError::new("dotted_order", "x")),
            RejectReason::InvalidDottedOrder
        );
    }
}
