//! Trace ingestion.
//!
//! Accepts LangSmith-SDK-compatible run payloads (and, later, OTLP
//! traces), normalizes them into run events and hands them to storage
//! (`docs/architecture.md` section 5.1, `docs/contracts/langsmith-compat.md`
//! sections 2 to 4).
//!
//! - [`body`]: reading request bodies within size and memory limits, and
//!   decoding their `Content-Encoding` ([`budget`] bounds the memory of
//!   requests in flight).
//! - [`json`]: lenient JSON decoding (lone surrogates, invalid UTF-8) and
//!   canonical JSON text.
//! - [`langsmith`]: the LangSmith wire format: run operations, feedback
//!   objects, and how an operation becomes the fields and the placement of
//!   a run event.
//! - [`pipeline`]: [`LangSmithIngest`], which takes a request from its
//!   body to acknowledged events: decode, place, offload, archive and
//!   write; [`resolve`] and [`deferred`] complete operations that do not
//!   carry their whole identity.

pub mod body;
pub mod budget;
pub mod counters;
pub mod deferred;
pub mod error;
pub mod json;
pub mod langsmith;
pub mod pipeline;
pub mod resolve;
#[cfg(feature = "testing")]
pub mod testing;

pub use counters::CountersSnapshot;
pub use error::{IngestError, RejectReason};
pub use pipeline::{IngestConfig, IngestOutcome, IngestStores, LangSmithIngest, RequestInfo};
