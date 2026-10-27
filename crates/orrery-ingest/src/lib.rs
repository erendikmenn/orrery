//! Trace ingestion.
//!
//! Accepts LangSmith-SDK-compatible run payloads (and, later, OTLP
//! traces), normalizes them into run events and hands them to storage
//! (`docs/architecture.md` section 5.1, `docs/contracts/langsmith-compat.md`
//! sections 2 to 4).
//!
//! - [`json`]: lenient JSON decoding (lone surrogates, invalid UTF-8) and
//!   canonical JSON text.
//! - [`langsmith`]: the LangSmith wire format: run operations, feedback
//!   objects, and how an operation becomes the fields and the placement of
//!   a run event.

pub mod json;
pub mod langsmith;
