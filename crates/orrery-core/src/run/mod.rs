//! Runs and run events.
//!
//! A run (an OpenTelemetry span) is never updated in place: every create,
//! update, end or heartbeat becomes an immutable run event, and a run's
//! current state is the deterministic merge of its events
//! (`docs/contracts/data-model.md` sections 4 and 5).

mod event;
mod merge;
mod payload;
mod run_type;
mod selection;
mod view;

pub use event::{
    EventKind, EventSource, MAX_CLOCK_SKEW_MICROS, METADATA_VALUE_MAX_BYTES, RunEvent, RunFields,
    RunIdentity, UnknownName, event_time, metadata_index,
};
pub use merge::{EventStats, MergeKey, MergedRun, RunStatus, latency_ms};
pub use payload::{
    BlobPointer, BlobPointerError, LIST_PREVIEW_CHARS, OFFLOAD_PREVIEW_BYTES,
    OFFLOAD_THRESHOLD_BYTES, Payload, PayloadField, truncate_chars, truncate_utf8,
};
pub use run_type::{InferredRunType, RunType, classify_otlp_run_type, infer_otlp_run_type};
pub use selection::{IdentityPreference, identity_preference};
pub use view::{Attachment, RunAttachment, RunDetail, RunSummary, list_preview};
