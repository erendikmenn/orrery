//! Trace ingestion.
//!
//! Accepts LangSmith-SDK-compatible run payloads and OTLP traces, normalizes
//! them into run events and hands them to storage.
