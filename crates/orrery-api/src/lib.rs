//! HTTP API.
//!
//! The query and management API used by the UI and the SDKs: projects, runs,
//! traces, feedback, datasets, experiments, evaluators and annotation queues.
//! Every tenant-scoped handler takes an authenticated [`auth::Tenant`].

pub mod attachments;
pub mod auth;
pub mod error;
pub mod health;
pub mod langsmith;
pub mod otlp;
mod state;

use axum::Router;
use axum::routing::get;

pub use auth::{AuthConfig, AuthError, AuthMode, Authenticator, Principal, Tenant};
pub use error::{ApiError, LangSmithError};
pub use state::{AppParts, AppState};

/// Every HTTP route of the process. The LangSmith and OTLP ingest routes
/// are served only by processes that run ingest, and signed attachment
/// downloads only by processes that hold the URL signing key.
pub fn router(state: AppState) -> Router {
    let mut router = Router::new()
        .route("/healthz", get(health::healthz))
        .route("/readyz", get(health::readyz))
        .merge(langsmith::routes(&state))
        .merge(otlp::routes(&state));
    if state.url_signer().is_some() {
        router = router.route(attachments::ATTACHMENT_ROUTE, get(attachments::download));
    }
    router.with_state(state)
}
