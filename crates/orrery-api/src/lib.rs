//! HTTP API.
//!
//! The query and management API used by the UI and the SDKs: projects, runs,
//! traces, feedback, datasets, experiments, evaluators and annotation queues.
//! Every tenant-scoped handler takes an authenticated [`auth::Tenant`].

pub mod auth;
pub mod error;
pub mod health;
mod state;

use axum::Router;
use axum::routing::get;

pub use auth::{AuthConfig, AuthError, AuthMode, Authenticator, Principal, Tenant};
pub use error::{ApiError, LangSmithError};
pub use state::{AppParts, AppState};

/// Every HTTP route of the process.
pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/healthz", get(health::healthz))
        .route("/readyz", get(health::readyz))
        .with_state(state)
}
