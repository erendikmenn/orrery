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
        let deadline = tokio::time::Instant::now() + CHECK_TIMEOUT;
        let Ok(mut last) = tokio::time::timeout_at(deadline, self.last.lock()).await else {
            tracing::warn!(check = "blob_store_writable", "readiness check timed out");
            return false;
        };
        if let Some((at, ok)) = *last
            && at.elapsed() < self.interval
        {
            return ok;
        }
        let ok = check_until("blob_store_writable", deadline, blob.probe_write()).await;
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
    check_until(name, tokio::time::Instant::now() + CHECK_TIMEOUT, check).await
}

async fn check_until<E: std::fmt::Display>(
    name: &'static str,
    deadline: tokio::time::Instant,
    check: impl Future<Output = Result<(), E>>,
) -> bool {
    match tokio::time::timeout_at(deadline, check).await {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_write_probe_bounds_its_mutex_wait_by_the_readiness_deadline() {
        // AC:OPS-003 / K2: another request can hold the lock until cancelled.
        let probe = WriteProbe::new(WRITE_PROBE_INTERVAL);
        let held = probe.last.lock().await;
        let store = orrery_blob::BlobStore::in_memory();
        let result = tokio::time::timeout(
            CHECK_TIMEOUT + Duration::from_secs(1),
            probe.writable(&store),
        )
        .await;
        assert!(matches!(result, Ok(false)), "{result:?}");
        assert!(
            held.is_none(),
            "a caller that never probed must not cache a result"
        );
        drop(held);
        assert!(probe.writable(&store).await, "a later request can recover");
    }
}
