//! The LangSmith-compatible API, mounted at `/langsmith`
//! (`docs/contracts/langsmith-compat.md`).
//!
//! - [`info`]: `GET /info`, served by every role, without authentication.
//! - [`sessions`]: projects as sessions, [`feedback`], [`datasets`] and
//!   [`examples`] (with the [`legacy_examples`] JSON writes), in the
//!   processes that serve the API.
//! - [`ingest`]: `POST /runs`, `PATCH /runs/{id}`, `POST /runs/batch` and
//!   `POST /runs/multipart`, in the processes that run ingest, which also
//!   serve [`runs`]: `GET /runs/{id}`, and [`query`]: `POST /runs/query`
//!   (the `/langsmith/runs` prefix is routed to them as a whole), and
//!   `POST /otel/v1/traces`, OTLP ingest for the SDK's OpenTelemetry mode
//!   ([`crate::otlp::http`]).
//!
//! Every other path under `/langsmith`, and every other method of a served
//! path (`POST /runs/stats` and `POST /runs/group` match
//! `/runs/{run_id}`), is answered **501** with a JSON `detail`, never 404
//! or an empty 405: the SDKs read a 404 from `/runs/multipart` as
//! "multipart is not supported" and give it up for good, and put the
//! `detail` in their exception messages.

pub mod annotations;
pub mod datasets;
pub mod examples;
pub mod feedback;
pub mod feedback_configs;
pub mod info;
pub mod ingest;
pub mod legacy_examples;
pub mod query;
pub mod request;
pub mod runs;
pub mod sessions;

use axum::Router;
use axum::response::{IntoResponse as _, Response};
use axum::routing::{any, get, post, put};
use orrery_core::error::ErrorCode;

use crate::error::LangSmithError;
use crate::state::AppState;

/// The answer to a LangSmith endpoint orrery does not implement.
pub async fn not_implemented() -> Response {
    LangSmithError::new(
        ErrorCode::NotImplemented,
        "this LangSmith endpoint is not implemented by orrery",
    )
    .into_response()
}

/// The `/langsmith` routes of a process with `state`.
pub fn routes(state: &AppState) -> Router<AppState> {
    let mut router = Router::new().route("/langsmith/info", get(info::info));
    if state.api().is_some() {
        router = router
            .route(
                "/langsmith/feedback-configs",
                get(feedback_configs::list)
                    .post(feedback_configs::create)
                    .patch(feedback_configs::update)
                    .delete(feedback_configs::delete),
            )
            .merge(annotations::routes())
            .route(
                "/langsmith/sessions",
                get(sessions::list).post(sessions::create),
            )
            .route(
                "/langsmith/sessions/{session_id}",
                get(sessions::read)
                    .patch(sessions::update)
                    .delete(sessions::delete),
            )
            .route(
                "/langsmith/feedback",
                get(feedback::list).post(feedback::create),
            )
            // P2, and not a feedback id: the id route below would answer 422.
            .route("/langsmith/feedback/tokens", any(not_implemented))
            .route(
                "/langsmith/feedback/{feedback_id}",
                get(feedback::read)
                    .patch(feedback::update)
                    .delete(feedback::delete),
            )
            .route(
                "/langsmith/datasets",
                get(datasets::list).post(datasets::create),
            )
            .route(
                "/langsmith/datasets/{dataset_id}",
                get(datasets::read)
                    .patch(datasets::update)
                    .delete(datasets::delete),
            )
            .route(
                "/langsmith/datasets/{dataset_id}/tags",
                put(datasets::put_tag),
            )
            .route(
                "/langsmith/datasets/{dataset_id}/versions",
                get(datasets::versions),
            )
            .route(
                "/langsmith/datasets/{dataset_id}/version",
                get(datasets::version),
            )
            .route(
                "/langsmith/v1/platform/datasets/{dataset_id}/examples",
                post(examples::create_multipart).patch(examples::update_multipart),
            )
            .route(
                "/langsmith/examples",
                get(examples::list)
                    .post(legacy_examples::create)
                    .delete(examples::delete_many),
            )
            .route(
                "/langsmith/examples/bulk",
                post(legacy_examples::create_bulk).patch(legacy_examples::update_bulk),
            )
            .route(
                "/langsmith/examples/{example_id}",
                get(examples::read)
                    .patch(legacy_examples::update)
                    .delete(examples::delete),
            );
    }
    if state.ingest().is_some() {
        router = router
            .route("/langsmith/runs", post(ingest::create_run))
            .route("/langsmith/runs/batch", post(ingest::batch))
            .route("/langsmith/runs/multipart", post(ingest::multipart))
            .route("/langsmith/runs/query", post(query::query))
            .route("/langsmith/runs/delete", post(ingest::delete_runs))
            .route(
                "/langsmith/runs/{run_id}",
                get(runs::read_run).patch(ingest::update_run),
            )
            .route(
                crate::otlp::http::LANGSMITH_TRACES_PATH,
                post(crate::otlp::http::langsmith_traces),
            );
    }
    router
        .route("/langsmith", any(not_implemented))
        .route("/langsmith/{*path}", any(not_implemented))
        .method_not_allowed_fallback(not_implemented)
}
