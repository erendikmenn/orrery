//! Annotation queue routes of the installed LangSmith SDKs.
pub mod items;
pub mod settings;

use crate::state::AppState;
use axum::{
    Router,
    routing::{get, post},
};

/// Queue management and membership routes.
pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/langsmith/annotation-queues",
            get(settings::list).post(settings::create),
        )
        .route(
            "/langsmith/annotation-queues/{queue_id}",
            get(settings::get)
                .patch(settings::update)
                .delete(settings::delete),
        )
        .route(
            "/langsmith/annotation-queues/{queue_id}/size",
            get(settings::size),
        )
        .route(
            "/langsmith/annotation-queues/{queue_id}/runs",
            get(items::list).post(items::add_ids),
        )
        .route(
            "/langsmith/annotation-queues/{queue_id}/runs/by-key",
            post(items::add_keys),
        )
        .route(
            "/langsmith/annotation-queues/{queue_id}/run/{index}",
            get(items::get),
        )
        .route(
            "/langsmith/annotation-queues/{queue_id}/runs/{item_id}",
            axum::routing::delete(items::delete),
        )
}
