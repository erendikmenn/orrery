//! HTTP API.
//!
//! The query and management API used by the UI and the SDKs: projects, runs,
//! traces, feedback, datasets, experiments, evaluators and annotation queues.
//! Every tenant-scoped handler takes an authenticated [`auth::Tenant`].

pub mod auth;
pub mod error;

pub use auth::{AuthConfig, AuthError, AuthMode, Authenticator, Principal, Tenant};
pub use error::{ApiError, LangSmithError};
