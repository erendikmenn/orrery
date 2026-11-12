//! Domain types shared by every orrery crate.
//!
//! Runs, run events, traces, projects, feedback, datasets and the other core
//! concepts are defined here, independent of any storage engine or transport.
//! The semantics follow `docs/contracts/data-model.md`; storage engines
//! implement them and are tested against the reference implementations in
//! this crate.

pub mod api_key;
pub mod crypto;
pub mod dataset;
pub mod dotted_order;
pub mod error;
pub mod evaluator;
pub mod experiment;
pub mod failpoint;
pub mod feedback;
pub mod feedback_config;
pub mod filter;
pub mod ids;
pub mod job;
pub mod json;
pub mod langsmith_filter;
pub mod metrics;
pub mod page;
pub mod patch;
mod prefixed;
pub mod pricing;
pub mod query;
pub mod redaction;
pub mod rollup;
pub mod rule;
pub mod run;
pub mod runner;
pub mod secret;
pub mod seq;
pub mod stats;
pub mod test_clock;
pub mod thread;
pub mod time;
pub mod trace;
pub mod usage;
pub mod worker_token;
