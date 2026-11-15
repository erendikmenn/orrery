//! Trace ingestion.
//!
//! Accepts LangSmith-SDK-compatible run payloads and OTLP traces,
//! normalizes them into run events and hands them to storage
//! (`docs/architecture.md` sections 5.1 and 5.2,
//! `docs/contracts/langsmith-compat.md` sections 2 to 4).
//!
//! - [`body`]: reading request bodies within size and memory limits, and
//!   decoding their `Content-Encoding` ([`budget`] bounds the memory of
//!   requests in flight).
//! - [`json`]: lenient JSON decoding (lone surrogates, invalid UTF-8) and
//!   canonical JSON text.
//! - [`langsmith`]: the LangSmith wire format: run operations, feedback
//!   objects, and how an operation becomes the fields and the placement of
//!   a run event; [`feedback`]: the checks of feedback against feedback
//!   configs and of where it is filed.
//! - [`otlp`]: OTLP trace requests (protobuf and JSON) and the mapping of
//!   spans to run events.
//! - [`shape`]: what a body decodes into, counted before decoding it, so
//!   the memory budget bounds what decoding builds.
//! - [`pipeline`]: [`Ingest`], which takes a request of either protocol from its
//!   body to acknowledged events: decode, place, price, offload, archive
//!   and write; [`resolve`] and [`deferred`] complete operations that do
//!   not carry their whole identity, and [`prices`] keeps the model prices
//!   that cost the events whose producer reported none.

pub mod body;
pub mod budget;
pub mod counters;
pub mod deferred;
pub mod error;
pub mod feedback;
pub mod json;
pub mod langsmith;
pub mod otlp;
pub mod parts;
pub mod pipeline;
pub mod prices;
pub mod resolve;
pub mod shape;
#[cfg(feature = "testing")]
pub mod testing;

pub use counters::CountersSnapshot;
pub use error::{IngestError, RejectReason};
pub use pipeline::{
    CORRUPT_SEGMENT, Ingest, IngestConfig, IngestOutcome, IngestStores, OtlpOutcome, OtlpRequest,
    OtlpTransport, PARTS_PER_OPERATION, ReplayMode, ReplayReport, Replayed, RequestInfo,
    ScrubError, Scrubbed, Scrubber, Tombstoned,
};
