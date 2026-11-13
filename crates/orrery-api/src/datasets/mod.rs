//! Datasets and examples as both APIs serve them
//! (`docs/contracts/data-model.md` section 11,
//! `docs/contracts/langsmith-compat.md` section 7, `api/openapi.yaml`).
//!
//! The LangSmith handlers (`crate::langsmith::datasets`,
//! `crate::langsmith::examples`) and the orrery API's (`crate::v1`) are
//! thin adapters onto these services:
//!
//! - [`write`]: turns example drafts into one all-or-nothing write of the
//!   metadata store: splits resolved, source runs copied, inputs and
//!   outputs canonicalized and offloaded, blobs of a failed write deleted;
//! - [`multipart`]: reads LangSmith's multipart example bodies as a
//!   stream, attachments straight to the blob store;
//! - [`render`]: reads stored examples back (offloaded payloads fetched
//!   within the read budget) for either API's JSON.
//!
//! Failures are a [`Failure`], which each API answers in its own shape.

pub mod multipart;
pub mod render;
pub mod write;

use orrery_core::error::{ErrorCode, HasErrorCode as _, ValidationError};
use orrery_ingest::IngestError;
use orrery_meta::{MetaError, WriteError, WriteRejection};

use crate::error::{ApiError, LangSmithError};

/// Why a dataset or example request failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    /// The category; [`ErrorCode::InvalidRequest`] for an invalid field,
    /// which LangSmith answers with 422 and the orrery API with 400.
    pub code: ErrorCode,
    /// The field at fault, for invalid requests.
    pub field: Option<String>,
    /// What is wrong, without submitted values or secrets.
    pub message: String,
}

impl Failure {
    /// An invalid `field`.
    pub fn invalid(field: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: ErrorCode::InvalidRequest,
            field: Some(field.into()),
            message: message.into(),
        }
    }

    /// A failure of category `code`.
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            field: None,
            message: message.into(),
        }
    }

    /// A missing `what`.
    pub fn not_found(what: &str) -> Self {
        Self::new(ErrorCode::NotFound, format!("{what} not found"))
    }

    /// The read budget has no room.
    pub fn busy() -> Self {
        Self::new(
            ErrorCode::Overloaded,
            "orrery is busy reading or writing other payloads; retry later",
        )
    }

    /// A failed dependency (`store` names it): 429 and 503 ask to retry,
    /// anything else is a 500 whose cause is logged, never returned.
    pub fn dependency(code: ErrorCode, store: &str, error: &dyn std::fmt::Display) -> Self {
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

    /// The failure in LangSmith's shape: an invalid field is 422, as
    /// `FastAPI` answers validation errors; a request that is invalid as a
    /// whole (a body that stopped arriving) stays 400.
    pub fn langsmith(self) -> LangSmithError {
        match self.field {
            Some(field) if self.code == ErrorCode::InvalidRequest => LangSmithError::new(
                ErrorCode::Unprocessable,
                format!("{field}: {}", self.message),
            ),
            Some(field) if self.code == ErrorCode::CursorVersionUnsupported => {
                LangSmithError::new(self.code, format!("{field}: {}", self.message))
            }
            _ => LangSmithError::new(self.code, self.message),
        }
    }

    /// The failure in the orrery API's shape (an invalid field is 400
    /// with `details.field`).
    pub fn api(self) -> ApiError {
        match self.field {
            Some(field) if self.code == ErrorCode::InvalidRequest => {
                ApiError::invalid(&ValidationError::new(field, self.message))
            }
            Some(_) if self.code == ErrorCode::CursorVersionUnsupported => {
                ApiError::cursor_version_unsupported()
            }
            _ => ApiError::new(self.code, self.message),
        }
    }
}

impl From<Failure> for LangSmithError {
    fn from(failure: Failure) -> Self {
        failure.langsmith()
    }
}

impl From<Failure> for ApiError {
    fn from(failure: Failure) -> Self {
        failure.api()
    }
}

impl From<ValidationError> for Failure {
    fn from(error: ValidationError) -> Self {
        Self::invalid(error.field, error.message)
    }
}

impl From<MetaError> for Failure {
    fn from(error: MetaError) -> Self {
        match error {
            MetaError::InvalidCursor => Self::invalid("cursor", "is not a cursor of this list"),
            MetaError::CursorVersionUnsupported => Self {
                code: ErrorCode::CursorVersionUnsupported,
                field: Some("cursor".to_owned()),
                message: "comes from a newer orrery version; restart from the first page"
                    .to_owned(),
            },
            MetaError::Conflict { .. } => {
                Self::new(ErrorCode::Conflict, "conflicts with an existing resource")
            }
            MetaError::MissingReference { .. } => {
                Self::new(ErrorCode::NotFound, "a referenced resource does not exist")
            }
            MetaError::Invalid { .. } => {
                Self::new(ErrorCode::InvalidRequest, "a value is out of range")
            }
            MetaError::NumberOutOfRange { field } => {
                Self::invalid(field, "holds a number outside the range of a 64-bit float")
            }
            other => Self::dependency(other.error_code(), "metadata store", &other),
        }
    }
}

impl From<WriteError> for Failure {
    fn from(error: WriteError) -> Self {
        match error {
            WriteError::Store(error) => error.into(),
            WriteError::Rejected(rejection) => {
                let code = match &rejection {
                    WriteRejection::DatasetNotFound(_) | WriteRejection::ExampleNotFound(_) => {
                        ErrorCode::NotFound
                    }
                    WriteRejection::ExampleExists(_)
                    | WriteRejection::ExampleInOtherDataset(_)
                    | WriteRejection::ExampleIdTaken => ErrorCode::Conflict,
                    WriteRejection::Empty
                    | WriteRejection::TooManyExamples
                    | WriteRejection::DuplicateExample(_)
                    | WriteRejection::UnknownAttachment(_)
                    | WriteRejection::AttachmentNameClash(_)
                    | WriteRejection::TooManyAttachments(_) => ErrorCode::InvalidRequest,
                };
                let field = (code == ErrorCode::InvalidRequest).then(|| "examples".to_owned());
                Self {
                    code,
                    field,
                    message: rejection.to_string(),
                }
            }
        }
    }
}

impl From<IngestError> for Failure {
    fn from(error: IngestError) -> Self {
        let code = error.error_code();
        match code {
            ErrorCode::Overloaded => Self::busy(),
            ErrorCode::Unavailable | ErrorCode::Internal => {
                Self::dependency(code, "blob store", &error)
            }
            ErrorCode::Unprocessable => Self::invalid("body", error.to_string()),
            code => Self::new(code, error.to_string()),
        }
    }
}

impl From<orrery_blob::BlobError> for Failure {
    fn from(error: orrery_blob::BlobError) -> Self {
        Self::dependency(error.error_code(), "blob store", &error)
    }
}

impl From<orrery_storage::StorageError> for Failure {
    fn from(error: orrery_storage::StorageError) -> Self {
        Self::dependency(error.error_code(), "trace store", &error)
    }
}

#[cfg(test)]
mod tests {
    use orrery_core::ids::ExampleId;

    use super::*;

    #[test]
    fn failures_answer_in_each_apis_shape() {
        let invalid = Failure::invalid("split", "must be a string or a list");
        assert_eq!(
            invalid.clone().langsmith(),
            LangSmithError::new(
                ErrorCode::Unprocessable,
                "split: must be a string or a list"
            )
        );
        let api = invalid.api();
        assert_eq!(api.code, ErrorCode::InvalidRequest);
        assert_eq!(api.details.unwrap()["field"], "split");
        let stalled = Failure::from(IngestError::BodyStalled).langsmith();
        assert_eq!(stalled.code, ErrorCode::InvalidRequest);
        let missing = Failure::not_found("dataset");
        assert_eq!(missing.clone().langsmith().code, ErrorCode::NotFound);
        assert_eq!(missing.api().message, "dataset not found");
    }

    #[test]
    fn dependency_failures_name_the_store_and_hide_the_cause() {
        let overloaded =
            Failure::dependency(ErrorCode::Overloaded, "trace store", &"private cause");
        assert_eq!(overloaded.code, ErrorCode::Overloaded);
        assert_eq!(
            overloaded.message,
            "the trace store is overloaded; retry later"
        );
        let down = Failure::dependency(ErrorCode::Unavailable, "blob store", &"private cause");
        assert_eq!(down.code, ErrorCode::Unavailable);
        assert_eq!(down.message, "the blob store is unavailable; retry later");
        let other = Failure::dependency(ErrorCode::Internal, "metadata store", &"private cause");
        assert_eq!(other.code, ErrorCode::Internal);
        assert_eq!(other.message, "internal error");
    }

    #[test]
    fn only_an_invalid_field_answers_as_a_field_error() {
        let conflict = || Failure {
            code: ErrorCode::Conflict,
            field: Some("name".to_owned()),
            message: "taken".to_owned(),
        };
        assert_eq!(
            conflict().langsmith(),
            LangSmithError::new(ErrorCode::Conflict, "taken")
        );
        let api = conflict().api();
        assert_eq!(api.code, ErrorCode::Conflict);
        assert_eq!(api.message, "taken");
        assert!(api.details.is_none());
    }

    #[test]
    fn rejections_map_to_statuses() {
        let id = ExampleId::new_v7();
        let code = |rejection| Failure::from(WriteError::Rejected(rejection)).code;
        assert_eq!(code(WriteRejection::ExampleExists(id)), ErrorCode::Conflict);
        assert_eq!(code(WriteRejection::ExampleIdTaken), ErrorCode::Conflict);
        assert_eq!(
            code(WriteRejection::ExampleNotFound(id)),
            ErrorCode::NotFound
        );
        assert_eq!(
            code(WriteRejection::UnknownAttachment(id)),
            ErrorCode::InvalidRequest
        );
        let message =
            Failure::from(WriteError::Rejected(WriteRejection::ExampleExists(id))).message;
        assert!(message.contains(&id.to_string()), "{message}");
        assert_eq!(
            Failure::from(IngestError::Overloaded).code,
            ErrorCode::Overloaded
        );
        assert_eq!(
            Failure::from(IngestError::DecodedTooLarge { limit: 1 }).code,
            ErrorCode::PayloadTooLarge
        );
        assert_eq!(
            Failure::from(IngestError::Unreadable("broken multipart envelope")).code,
            ErrorCode::InvalidRequest
        );
    }
}
