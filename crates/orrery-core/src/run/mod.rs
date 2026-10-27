//! Runs and run events.
//!
//! A run (an OpenTelemetry span) is never updated in place: every create,
//! update, end or heartbeat becomes an immutable run event, and a run's
//! current state is the deterministic merge of its events
//! (`docs/contracts/data-model.md` sections 4 and 5).

mod run_type;

pub use run_type::{InferredRunType, RunType, infer_otlp_run_type};
