//! Feedback (`docs/contracts/data-model.md` section 10,
//! `docs/contracts/langsmith-compat.md` section 6).
//!
//! - [`checks`]: the checks every way feedback arrives applies: feedback
//!   configs, and the hints that file feedback whose run is not stored
//!   yet. Batched feedback (`feedback.*` parts of `/runs/multipart`) goes
//!   through the ingest pipeline with them.
//! - [`writer`]: single feedback changes ([`FeedbackWriter`]): LangSmith's
//!   `POST /feedback`, `PATCH` and `DELETE /feedback/{id}`, and orrery's
//!   own API. Each change is archived and stored, and replayed from the
//!   archive like ingest requests.

pub mod checks;
pub mod writer;

pub use checks::{StartWindow, check_configs, check_hints};
pub use writer::{FeedbackError, FeedbackRequest, FeedbackWriter, MAX_FEEDBACK_BODY};
