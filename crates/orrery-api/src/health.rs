//! Liveness and readiness (`docs/architecture.md` section 15).
//!
//! - `GET /healthz`: the process serves HTTP. Answers `ok` without
//!   touching any dependency, so a slow database never gets a healthy
//!   process restarted.
//! - `GET /readyz`: the process can do its work. Checks the trace store,
//!   Postgres and the blob store concurrently, each within
//!   [`CHECK_TIMEOUT`], and answers 200 when all pass, 503 otherwise, with
//!   the result of each check (never an error message, which could name
//!   hosts or credentials' owners).

use std::time::Duration;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::json;

use crate::state::AppState;

/// How long each readiness check may take.
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(2);

/// `GET /healthz`.
pub async fn healthz() -> &'static str {
    "ok"
}

async fn check<E: std::fmt::Display>(
    name: &'static str,
    check: impl Future<Output = Result<(), E>>,
) -> bool {
    match tokio::time::timeout(CHECK_TIMEOUT, check).await {
        Ok(Ok(())) => true,
        Ok(Err(err)) => {
            tracing::warn!(check = name, error = %err, "readiness check failed");
            false
        }
        Err(_) => {
            tracing::warn!(check = name, "readiness check timed out");
            false
        }
    }
}

/// `GET /readyz`.
pub async fn readyz(State(state): State<AppState>) -> Response {
    let (trace_store, postgres, blob_store) = tokio::join!(
        check("trace_store", state.storage().ping()),
        check("postgres", state.meta().ping()),
        check("blob_store", state.blob().check()),
    );
    let ready = trace_store && postgres && blob_store;
    let word = |ok: bool| if ok { "ok" } else { "unavailable" };
    let body = Json(json!({
        "status": if ready { "ready" } else { "unavailable" },
        "checks": {
            "trace_store": word(trace_store),
            "postgres": word(postgres),
            "blob_store": word(blob_store),
        },
    }));
    let status = if ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (status, body).into_response()
}
