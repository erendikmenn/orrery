//! Evaluation orchestration (`docs/architecture.md` sections 5.4 and 10,
//! `docs/adr/0016-evaluator-revisions-rules-and-the-rule-scheduler.md`).
//!
//! - [`jobs`] builds the `evaluate_run` jobs that rules, dry runs and the
//!   experiment runner enqueue: payload, grants, rate limits.
//! - [`scheduler`] is the rule scheduler of the `worker` role: one leader
//!   at a time scans each enabled rule's new runs (and its backfill) and
//!   enqueues their jobs, moving the rule's cursors in the same
//!   transaction.
//!
//! It issues no SQL of its own: the metadata store, the job queue and the
//! trace store do (`docs/architecture.md` section 3).

mod error;
pub mod jobs;
pub mod runner;
pub mod scheduler;

pub use error::EvalError;
pub use scheduler::{Scheduler, SchedulerClock, SchedulerConfig, TickReport};
