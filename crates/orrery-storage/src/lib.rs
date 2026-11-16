//! Trace storage.
//!
//! Persists run events and serves run, trace and statistics queries. The
//! first implementation targets ClickHouse; everything engine-specific stays
//! behind a storage trait so another engine can replace it later.
//!
//! The ClickHouse schema lives in `migrations/` and is applied by
//! [`migrations::migrate`]. Its semantics (the run event model and the merge
//! rule) are specified in `docs/contracts/data-model.md`.

mod ch;
mod error;
pub mod migrations;
mod storage;
#[cfg(feature = "testing")]
pub mod testing;

#[cfg(feature = "fuzzing")]
pub use ch::fuzzing;
pub use ch::{ClickHouseConfig, ClickHouseStorage, ReadLimits, WriterConfig};
pub use error::StorageError;
pub use storage::{
    FeedbackFootprint, FeedbackWrite, MAX_PROJECT_LOOKUP, MAX_RUN_LOOKUP, MAX_TRACE_DELETE,
    MAX_TRACE_LOOKUP, MAX_TRACE_RUNS, RunKey, RunLocation, SettledOrphan, Storage, StoredIdentity,
    TraceFootprint, WriteBatch,
};
