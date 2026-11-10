//! HTTP API.
//!
//! The query and management API used by the UI and the SDKs ([`v1`]), the
//! LangSmith-compatible API ([`langsmith`]) and OTLP ingest ([`otlp`]).
//! Every tenant-scoped handler takes an authenticated [`auth::Tenant`].

pub mod assets;
pub mod attachments;
pub mod auth;
pub mod caches;
pub mod datasets;
pub mod deletion;
pub mod error;
pub mod health;
pub mod langsmith;
pub mod observe;
pub mod otlp;
mod state;
pub mod v1;

use std::sync::Arc;

use axum::Router;
use axum::extract::Request;
use axum::http::StatusCode;
use axum::routing::get;

pub use auth::{
    Actor, AuthConfig, AuthError, AuthMode, Authenticator, Principal, Tenant, Worker,
    WorkerIdentity,
};
pub use error::{ApiError, LangSmithError};
pub use state::{ApiConfig, AppParts, AppState, Byok};

/// Every HTTP route of the process, with the UI embedded in the binary.
pub fn router(state: AppState) -> Router {
    router_with_assets(state, assets::embedded())
}

/// Every HTTP route of the process. The orrery API and the UI are served
/// only by processes that serve the API, the LangSmith and OTLP ingest
/// routes only by processes that run ingest, and signed attachment
/// downloads only by processes that hold the URL signing key. Every request
/// gets a request id, a log span and metrics ([`observe`]).
pub fn router_with_assets(state: AppState, assets: Arc<dyn assets::AssetSource>) -> Router {
    let serves_api = state.api().is_some();
    let mut router = Router::new()
        .route("/healthz", get(health::healthz))
        .route("/readyz", get(health::readyz))
        .merge(langsmith::routes(&state))
        .merge(otlp::routes(&state));
    router = if serves_api {
        router.merge(v1::routes())
    } else {
        router.merge(v1::not_served_routes())
    };
    if state.url_signer().is_some() && (serves_api || state.ingest().is_some()) {
        router = router.route(attachments::ATTACHMENT_ROUTE, get(attachments::download));
    }
    // An explicit fallback: merging a router with the default one (the
    // metrics route on the main listener) would replace the observed default.
    router = if serves_api {
        router.fallback(async move |request: Request| assets::serve(assets.as_ref(), &request))
    } else {
        router.fallback(async || StatusCode::NOT_FOUND)
    };
    router
        .layer(axum::middleware::from_fn(observe::observe))
        .with_state(state)
}
