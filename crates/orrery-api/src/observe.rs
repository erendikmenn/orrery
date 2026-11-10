//! Request ids, request spans and HTTP metrics (`docs/architecture.md`
//! section 15).
//!
//! Every HTTP request gets a request id: the client's `x-request-id` when
//! it is a short token of safe characters, else a fresh UUID v7. The id is
//! echoed in the response's `x-request-id`, and every log line of the
//! request carries it (the `http_request` span). Every response also gets
//! the hardening headers of [`finish_response`]. Requests are counted by
//! method, route template and status, and timed by method and route, so a
//! concrete path (with its run or project id) never becomes a label.

use std::time::Instant;

use axum::Router;
use axum::extract::{MatchedPath, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, header};
use axum::middleware::Next;
use axum::response::{IntoResponse as _, Response};
use axum::routing::get;
use orrery_core::metrics::{HttpLabels, RouteLabels, StateLabels, gauge_value, metrics};

use crate::state::AppState;
use tracing::Instrument as _;
use uuid::Uuid;

/// The request id header.
pub const REQUEST_ID: HeaderName = HeaderName::from_static("x-request-id");

/// The longest client request id that is kept.
pub const MAX_REQUEST_ID_LEN: usize = 128;

/// The route label of a request that matched no route.
const UNMATCHED: &str = "unmatched";

/// Whether `id` is a request id worth keeping: 1 to 128 characters of
/// letters, digits and `-_.:/+=`, so it can neither forge log lines nor
/// grow them without bound.
fn valid_request_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_REQUEST_ID_LEN
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.:/+=".contains(&b))
}

/// The request id of a request with `headers`: the client's, when valid,
/// else a fresh UUID v7.
pub fn request_id(headers: &HeaderMap) -> HeaderValue {
    headers
        .get(&REQUEST_ID)
        .filter(|value| value.to_str().is_ok_and(valid_request_id))
        .cloned()
        .unwrap_or_else(|| {
            // A hyphenated UUID is always a valid header value.
            HeaderValue::from_str(&Uuid::now_v7().to_string())
                .unwrap_or_else(|_| HeaderValue::from_static("invalid"))
        })
}

/// The headers every HTTP response carries (`docs/architecture.md` section
/// 11.1), unless its handler chose a value of its own.
const HARDENING: [(HeaderName, HeaderValue); 4] = [
    (
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    ),
    (
        HeaderName::from_static("cross-origin-resource-policy"),
        HeaderValue::from_static("same-origin"),
    ),
    (
        HeaderName::from_static("cross-origin-opener-policy"),
        HeaderValue::from_static("same-origin"),
    ),
    (
        HeaderName::from_static("cross-origin-embedder-policy"),
        HeaderValue::from_static("require-corp"),
    ),
];

/// Finishes `response` of a request with the id `id`: the id itself and the
/// hardening headers. Every response leaves the process through here.
pub fn finish_response(response: &mut Response, id: HeaderValue) {
    let headers = response.headers_mut();
    headers.insert(REQUEST_ID, id);
    for (name, value) in HARDENING {
        headers.entry(name).or_insert(value);
    }
}

/// The method label: the standard methods by name, anything else `OTHER`.
pub fn method_label(method: &Method) -> &'static str {
    match *method {
        Method::GET => "GET",
        Method::POST => "POST",
        Method::PUT => "PUT",
        Method::PATCH => "PATCH",
        Method::DELETE => "DELETE",
        Method::HEAD => "HEAD",
        Method::OPTIONS => "OPTIONS",
        _ => "OTHER",
    }
}

/// Middleware: assigns the request id, runs the request in its span,
/// echoes the id and records the request's metrics.
pub async fn observe(request: Request, next: Next) -> Response {
    let id = request_id(request.headers());
    let method = method_label(request.method());
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .map_or(UNMATCHED, MatchedPath::as_str)
        .to_owned();
    let span = tracing::info_span!(
        "http_request",
        request_id = %id.to_str().unwrap_or_default(),
        method,
        route = %route,
    );
    let m = metrics();
    m.http_in_flight.inc();
    let started = Instant::now();
    let mut response = next.run(request).instrument(span).await;
    let elapsed = started.elapsed();
    m.http_in_flight.dec();
    m.http_duration
        .get_or_create(&RouteLabels {
            method,
            route: route.clone(),
        })
        .observe(elapsed.as_secs_f64());
    m.http_requests
        .get_or_create(&HttpLabels {
            method,
            route,
            status: response.status().as_u16(),
        })
        .inc();
    finish_response(&mut response, id);
    response
}

/// Middleware of the routes outside [`observe`] (`/metrics`): a finished
/// response without the request metrics, so scrapes do not count themselves.
async fn finish(request: Request, next: Next) -> Response {
    let id = request_id(request.headers());
    let mut response = next.run(request).await;
    finish_response(&mut response, id);
    response
}

/// The route of the metrics endpoint.
pub const METRICS_ROUTE: &str = "/metrics";

/// `GET /metrics` alone: the process's metrics in the OpenMetrics text
/// format, unauthenticated (they hold no tenant data). Served on the HTTP
/// listener, or on `ORRERY_METRICS_LISTEN` when that is set.
pub fn metrics_router(state: AppState) -> Router {
    Router::new()
        .route(METRICS_ROUTE, get(metrics_endpoint))
        .layer(axum::middleware::from_fn(finish))
        .with_state(state)
}

/// `GET /metrics`: sets the gauges read from the process's state (memory
/// budgets, deferred updates, the Postgres pool), then renders every
/// metric.
async fn metrics_endpoint(State(state): State<AppState>) -> Response {
    if let Some(ingest) = state.ingest() {
        ingest.record_gauges();
    }
    if state.api().is_some() {
        state.read_budget().record_gauges();
    }
    let pool = state.meta().pool_stats();
    let m = metrics();
    let idle = gauge_value(pool.idle);
    m.postgres_connections
        .get_or_create(&StateLabels { state: "idle" })
        .set(idle);
    m.postgres_connections
        .get_or_create(&StateLabels { state: "busy" })
        .set(i64::from(pool.open).saturating_sub(idle).max(0));
    m.postgres_max_connections.set(i64::from(pool.max));
    (
        [(
            axum::http::header::CONTENT_TYPE,
            orrery_core::metrics::CONTENT_TYPE,
        )],
        orrery_core::metrics::encode(),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_standard_method_has_its_label_and_others_share_one() {
        for (method, label) in [
            (Method::GET, "GET"),
            (Method::POST, "POST"),
            (Method::PUT, "PUT"),
            (Method::PATCH, "PATCH"),
            (Method::DELETE, "DELETE"),
            (Method::HEAD, "HEAD"),
            (Method::OPTIONS, "OPTIONS"),
            (Method::TRACE, "OTHER"),
        ] {
            assert_eq!(method_label(&method), label);
        }
    }

    #[test]
    fn client_request_ids_are_kept_when_safe() {
        let mut headers = HeaderMap::new();
        headers.insert(REQUEST_ID, HeaderValue::from_static("abc-123_x.y:z/+="));
        assert_eq!(request_id(&headers), "abc-123_x.y:z/+=");
        for bad in ["", "has space", "new\tline", "quote\"", "é"] {
            let mut headers = HeaderMap::new();
            if let Ok(value) = HeaderValue::from_str(bad) {
                headers.insert(REQUEST_ID, value);
            }
            let id = request_id(&headers);
            assert_ne!(id, bad);
            assert!(Uuid::parse_str(id.to_str().unwrap()).is_ok(), "{id:?}");
        }
        let mut headers = HeaderMap::new();
        headers.insert(
            REQUEST_ID,
            HeaderValue::from_str(&"a".repeat(MAX_REQUEST_ID_LEN + 1)).unwrap(),
        );
        assert_eq!(request_id(&headers).len(), 36);
        let mut headers = HeaderMap::new();
        headers.insert(
            REQUEST_ID,
            HeaderValue::from_str(&"a".repeat(MAX_REQUEST_ID_LEN)).unwrap(),
        );
        assert_eq!(request_id(&headers).len(), MAX_REQUEST_ID_LEN);
    }

    #[test]
    fn methods_map_to_a_fixed_set() {
        assert_eq!(method_label(&Method::GET), "GET");
        assert_eq!(method_label(&Method::PATCH), "PATCH");
        assert_eq!(
            method_label(&Method::from_bytes(b"PROPFIND").unwrap()),
            "OTHER"
        );
    }
}
