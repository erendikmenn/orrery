//! The LangSmith wire format (`docs/contracts/langsmith-compat.md`
//! section 4).
//!
//! - [`op`]: a run operation as sent, with every field typed.
//! - [`fields`]: the run fields an operation's event provides.
//! - [`identity`]: where the run is in its trace (`trace_id`, start time,
//!   `dotted_order`).
//! - [`feedback`]: feedback objects (`feedback.{id}` parts).

pub mod feedback;
pub mod fields;
pub mod identity;
pub mod op;
