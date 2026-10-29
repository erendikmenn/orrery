//! Errors of evaluation orchestration.

use orrery_meta::MetaError;
use orrery_queue::QueueError;
use orrery_storage::StorageError;

/// Why building or scheduling evaluation jobs failed. Messages never
/// carry run content or secrets.
#[derive(Debug, thiserror::Error)]
pub enum EvalError {
    /// The rule's evaluator was deleted.
    #[error("the rule's evaluator does not exist")]
    MissingEvaluator,
    /// A judge's provider credential was deleted.
    #[error("the evaluator's provider credential does not exist")]
    MissingCredential,
    /// An invariant did not hold.
    #[error("{0}")]
    Invalid(&'static str),
    /// The metadata store failed.
    #[error(transparent)]
    Meta(#[from] MetaError),
    /// The job queue failed.
    #[error(transparent)]
    Queue(#[from] QueueError),
    /// The trace store failed.
    #[error(transparent)]
    Storage(#[from] StorageError),
}

impl EvalError {
    /// The message a rule keeps as its last error: what users can act on,
    /// and only the kind of an infrastructure failure.
    pub fn rule_message(&self) -> String {
        match self {
            Self::MissingEvaluator | Self::MissingCredential | Self::Invalid(_) => self.to_string(),
            Self::Meta(_) => "the metadata store failed; the scan is retried".to_owned(),
            Self::Queue(_) => "the job queue failed; the scan is retried".to_owned(),
            Self::Storage(_) => "the trace store failed; the scan is retried".to_owned(),
        }
    }
}
