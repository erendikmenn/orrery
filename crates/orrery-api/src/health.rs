//! Liveness and readiness (`docs/architecture.md` section 15).
//!
//! - `GET /healthz`: the process serves HTTP. Answers `ok` without
//!   touching any dependency, so a slow database never gets a healthy
//!   process restarted.
//! - `GET /readyz`: the process can do its work. Checks the trace store,
//!   Postgres and the blob store concurrently, each within
//!   [`CHECK_TIMEOUT`], and answers 200 when all pass, 503 otherwise, with
//!   the result of each check (never an error message, which could name
//!   hosts or credentials' owners). The roles that acknowledge writes
//!   (`all`, `ingest`) also check that the blob store takes a write: a
//!   probe write cached for [`WRITE_PROBE_INTERVAL`], so polling never
//!   writes per request, and a root that turned read-only makes the
//!   process unready within that interval (K2).

use std::time::Duration;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::json;

use crate::state::AppState;

/// How long each readiness check may take.
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(2);

/// How long the result of the blob-root write probe stands.
pub const WRITE_PROBE_INTERVAL: Duration = Duration::from_secs(3);

/// The blob-root write probe of `/readyz`: one probe write at a time, its
/// result reused until it is `interval` old.
#[derive(Debug)]
pub struct WriteProbe {
    interval: Duration,
    last: tokio::sync::Mutex<Option<(std::time::Instant, bool)>>,
}

impl WriteProbe {
    /// A probe whose result stands for `interval`.
    pub fn new(interval: Duration) -> Self {
        Self {
            interval,
            last: tokio::sync::Mutex::new(None),
        }
    }

    /// Whether the blob store took the probe write, as of at most
    /// `interval` ago. Concurrent callers wait for the one probe in flight.
    async fn writable(&self, blob: &orrery_blob::BlobStore) -> bool {
        let mut last = self.last.lock().await;
        if let Some((at, ok)) = *last
            && at.elapsed() < self.interval
        {
            return ok;
        }
        let ok = check("blob_store_writable", blob.probe_write()).await;
        *last = Some((std::time::Instant::now(), ok));
        ok
    }
}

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
    let writable = async {
        match state.write_probe() {
            Some(probe) => Some(probe.writable(state.blob()).await),
            None => None,
        }
    };
    let (trace_store, postgres, blob_store, writable) = tokio::join!(
        check("trace_store", state.storage().ping()),
        check("postgres", state.meta().ping()),
        check("blob_store", state.blob().check()),
        writable,
    );
    let ready = trace_store && postgres && blob_store && writable != Some(false);
    let word = |ok: bool| if ok { "ok" } else { "unavailable" };
    let mut checks = serde_json::Map::new();
    checks.insert("trace_store".to_owned(), word(trace_store).into());
    checks.insert("postgres".to_owned(), word(postgres).into());
    checks.insert("blob_store".to_owned(), word(blob_store).into());
    if let Some(writable) = writable {
        checks.insert("blob_store_writable".to_owned(), word(writable).into());
    }
    let body = Json(json!({
        "status": if ready { "ready" } else { "unavailable" },
        "checks": checks,
    }));
    let status = if ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (status, body).into_response()
}
