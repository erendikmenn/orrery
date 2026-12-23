//! orrery's own API, mounted at `/api/v1` (`api/openapi.yaml`).
//!
//! Every operation of the contract is routed to its handler.
//! [`operations`] lists them all, so a test can hold the router to
//! the contract. Unknown paths under the prefix are 404, known paths with
//! another method 405, both with an `Error` body.

pub(crate) mod annotations;
pub mod api_keys;
pub mod credential_chat;
pub mod credentials;
pub mod datasets;
pub mod evaluators;
pub mod examples;
pub mod experiment_runner;
pub mod experiments;
pub mod extract;
pub mod feedback;
pub mod feedback_configs;
pub mod jobs;
pub mod model_prices;
pub mod projects;
pub mod proxy;
pub mod replays;
pub mod rules;
pub mod runs;
pub mod threads;
pub mod traces;
pub mod worker;
pub mod workspaces;

use axum::Router;
use axum::handler::Handler;
use axum::http::Method;
use axum::response::{IntoResponse as _, Response};
use axum::routing::{MethodFilter, any, on};
use orrery_core::error::ErrorCode;

use crate::error::ApiError;
use crate::state::AppState;

/// Where the API is mounted.
pub const PREFIX: &str = "/api/v1";

/// One operation of the contract.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Operation {
    /// The HTTP method.
    pub method: Method,
    /// The path as written in `api/openapi.yaml` (without [`PREFIX`]).
    pub path: &'static str,
    /// Whether a handler serves it (else it answers 501).
    pub implemented: bool,
}

/// The router and the operations it serves, built together so they
/// cannot disagree.
struct Routes {
    router: Router<AppState>,
    operations: Vec<Operation>,
}

impl Routes {
    fn new() -> Self {
        Self {
            router: Router::new(),
            operations: Vec::new(),
        }
    }

    fn add<H, T>(mut self, method: &Method, path: &'static str, handler: H, done: bool) -> Self
    where
        H: Handler<T, AppState>,
        T: 'static,
    {
        let filter = match *method {
            Method::GET => MethodFilter::GET,
            Method::POST => MethodFilter::POST,
            Method::PUT => MethodFilter::PUT,
            Method::PATCH => MethodFilter::PATCH,
            _ => MethodFilter::DELETE,
        };
        self.router = self.router.route(path, on(filter, handler));
        self.operations.push(Operation {
            method: method.clone(),
            path,
            implemented: done,
        });
        self
    }

    /// An implemented operation.
    fn serve<H, T>(self, method: &Method, path: &'static str, handler: H) -> Self
    where
        H: Handler<T, AppState>,
        T: 'static,
    {
        self.add(method, path, handler, true)
    }

    /// The operations `group` adds.
    fn with(self, group: fn(Self) -> Self) -> Self {
        group(self)
    }
}

/// Every operation of the API with its handler.
fn table() -> Routes {
    let (get, post, put, patch, delete) = (
        &Method::GET,
        &Method::POST,
        &Method::PUT,
        &Method::PATCH,
        &Method::DELETE,
    );
    Routes::new()
        .serve(get, "/workspaces", workspaces::list)
        .serve(post, "/workspaces", workspaces::create)
        .serve(get, "/workspaces/{workspace_id}", workspaces::get)
        .serve(patch, "/workspaces/{workspace_id}", workspaces::update)
        .serve(
            get,
            "/workspaces/{workspace_id}/redaction-policy",
            workspaces::redaction_policy,
        )
        .serve(
            put,
            "/workspaces/{workspace_id}/redaction-policy",
            workspaces::set_redaction_policy,
        )
        .serve(get, "/projects", projects::list)
        .serve(post, "/projects", projects::create)
        .serve(get, "/projects/{project_id}", projects::get)
        .serve(patch, "/projects/{project_id}", projects::update)
        .serve(delete, "/projects/{project_id}", projects::delete)
        .serve(post, "/runs/query", runs::query)
        .serve(get, "/runs/{run_id}", runs::get)
        .serve(get, "/runs/{run_id}/payloads/{field}", runs::payload)
        .serve(get, "/runs/{run_id}/attachments/{name}", runs::attachment)
        .serve(post, "/traces/query", traces::query)
        .serve(post, "/traces/delete", traces::delete)
        .serve(get, "/trace-deletions/{deletion_id}", traces::deletion)
        .serve(get, "/traces/{trace_id}", traces::get)
        .serve(get, "/replays", replays::list)
        .serve(post, "/replays", replays::create)
        .serve(get, "/replays/{replay_id}", replays::get)
        .serve(delete, "/replays/{replay_id}", replays::delete)
        .serve(post, "/projects/{project_id}/threads/query", threads::query)
        .serve(
            get,
            "/projects/{project_id}/threads/{thread_id}",
            threads::get,
        )
        .serve(get, "/projects/{project_id}/stats", projects::stats)
        .serve(get, "/feedback", feedback::list)
        .serve(post, "/feedback", feedback::create)
        .serve(get, "/feedback/{feedback_id}", feedback::get)
        .serve(patch, "/feedback/{feedback_id}", feedback::update)
        .serve(delete, "/feedback/{feedback_id}", feedback::delete)
        .serve(get, "/feedback-configs", feedback_configs::list)
        .serve(
            put,
            "/feedback-configs/{feedback_key}",
            feedback_configs::put,
        )
        .serve(
            delete,
            "/feedback-configs/{feedback_key}",
            feedback_configs::delete,
        )
        .with(dataset_routes)
        .serve(get, "/experiments", experiments::list)
        // orrery's runner needs the job queue and the worker.
        .serve(post, "/experiments", experiment_runner::create)
        .serve(get, "/experiments/{experiment_id}", experiments::get)
        .serve(
            post,
            "/experiments/{experiment_id}/cancel",
            experiment_runner::cancel,
        )
        .serve(
            post,
            "/experiments/{experiment_id}/retry",
            experiment_runner::retry,
        )
        .serve(post, "/experiments/compare", experiments::compare)
        .with(evaluator_routes)
        .with(annotation_routes)
        .with(credential_routes)
        .serve(get, "/api-keys", api_keys::list)
        .serve(post, "/api-keys", api_keys::create)
        .serve(delete, "/api-keys/{api_key_id}", api_keys::revoke)
        .serve(get, "/model-prices", model_prices::list)
        .serve(post, "/model-prices", model_prices::create)
        .with(job_routes)
}

/// Annotation queue CRUD, membership and reviews.
fn annotation_routes(routes: Routes) -> Routes {
    let (get, post, put, delete) = (&Method::GET, &Method::POST, &Method::PUT, &Method::DELETE);
    routes
        .serve(get, "/annotation-queues", annotations::settings::list)
        .serve(post, "/annotation-queues", annotations::settings::create)
        .serve(
            get,
            "/annotation-queues/{queue_id}",
            annotations::settings::get,
        )
        .serve(
            put,
            "/annotation-queues/{queue_id}",
            annotations::settings::replace,
        )
        .serve(
            delete,
            "/annotation-queues/{queue_id}",
            annotations::settings::delete,
        )
        .serve(
            get,
            "/annotation-queues/{queue_id}/items",
            annotations::items::list,
        )
        .serve(
            post,
            "/annotation-queues/{queue_id}/items",
            annotations::items::add,
        )
        .serve(
            post,
            "/annotation-queues/{queue_id}/items/next",
            annotations::items::next,
        )
        .serve(
            delete,
            "/annotation-queues/{queue_id}/items/{item_id}",
            annotations::items::remove,
        )
        .serve(
            post,
            "/annotation-queues/{queue_id}/items/{item_id}/submit",
            annotations::reviews::submit,
        )
}

/// The evaluator and evaluator rule operations.
fn evaluator_routes(routes: Routes) -> Routes {
    let (get, post, put, delete) = (&Method::GET, &Method::POST, &Method::PUT, &Method::DELETE);
    routes
        .serve(get, "/evaluators", evaluators::list)
        .serve(post, "/evaluators", evaluators::create)
        .serve(post, "/evaluators/test", evaluators::test)
        .serve(get, "/evaluators/{evaluator_id}", evaluators::get)
        .serve(put, "/evaluators/{evaluator_id}", evaluators::replace)
        .serve(delete, "/evaluators/{evaluator_id}", evaluators::delete)
        .serve(
            get,
            "/evaluators/{evaluator_id}/revisions/{revision}",
            evaluators::revision,
        )
        .serve(get, "/evaluator-rules", rules::list)
        .serve(post, "/evaluator-rules", rules::create)
        .serve(get, "/evaluator-rules/{rule_id}", rules::get)
        .serve(put, "/evaluator-rules/{rule_id}", rules::replace)
        .serve(delete, "/evaluator-rules/{rule_id}", rules::delete)
        .serve(post, "/evaluator-rules/{rule_id}/backfill", rules::backfill)
        .serve(get, "/evaluator-rules/{rule_id}/stats", rules::stats)
}

/// The provider credential operations.
fn credential_routes(routes: Routes) -> Routes {
    let (get, post, patch, delete) = (&Method::GET, &Method::POST, &Method::PATCH, &Method::DELETE);
    routes
        .serve(get, "/provider-credentials", credentials::list)
        .serve(post, "/provider-credentials", credentials::create)
        .serve(
            get,
            "/provider-credentials/{credential_id}",
            credentials::get,
        )
        .serve(
            patch,
            "/provider-credentials/{credential_id}",
            credentials::update,
        )
        .serve(
            delete,
            "/provider-credentials/{credential_id}",
            credentials::delete,
        )
        .serve(
            post,
            "/provider-credentials/{credential_id}/test",
            credentials::test,
        )
        .serve(
            post,
            "/provider-credentials/{credential_id}/chat",
            credential_chat::chat,
        )
}

/// The jobs, the worker API and the LLM proxy.
fn job_routes(routes: Routes) -> Routes {
    let (get, post) = (&Method::GET, &Method::POST);
    routes
        .serve(get, "/jobs", jobs::list)
        .serve(get, "/jobs/{job_id}", jobs::get)
        .serve(post, "/jobs/{job_id}/retry", jobs::retry)
        .serve(post, "/jobs/{job_id}/cancel", jobs::cancel)
        .serve(post, "/worker/jobs/lease", worker::lease)
        .serve(post, "/worker/jobs/{job_id}/heartbeat", worker::heartbeat)
        .serve(post, "/worker/jobs/{job_id}/complete", worker::complete)
        .serve(post, "/worker/jobs/{job_id}/fail", worker::fail)
        .serve(
            post,
            "/worker/llm/chat/completions",
            proxy::chat_completions,
        )
}

/// The dataset and example operations.
fn dataset_routes(routes: Routes) -> Routes {
    let (get, post, put, patch, delete) = (
        &Method::GET,
        &Method::POST,
        &Method::PUT,
        &Method::PATCH,
        &Method::DELETE,
    );
    routes
        .serve(get, "/datasets", datasets::list)
        .serve(post, "/datasets", datasets::create)
        .serve(get, "/datasets/{dataset_id}", datasets::get)
        .serve(patch, "/datasets/{dataset_id}", datasets::update)
        .serve(delete, "/datasets/{dataset_id}", datasets::delete)
        .serve(get, "/datasets/{dataset_id}/versions", datasets::versions)
        .serve(put, "/datasets/{dataset_id}/tags/{tag}", datasets::put_tag)
        .serve(
            delete,
            "/datasets/{dataset_id}/tags/{tag}",
            datasets::delete_tag,
        )
        .serve(get, "/datasets/{dataset_id}/examples", examples::list)
        .serve(post, "/datasets/{dataset_id}/examples", examples::create)
        .serve(
            post,
            "/datasets/{dataset_id}/examples/from-runs",
            examples::from_runs,
        )
        .serve(
            get,
            "/datasets/{dataset_id}/examples/{example_id}",
            examples::get,
        )
        .serve(
            patch,
            "/datasets/{dataset_id}/examples/{example_id}",
            examples::update,
        )
        .serve(
            delete,
            "/datasets/{dataset_id}/examples/{example_id}",
            examples::delete,
        )
        .serve(
            get,
            "/datasets/{dataset_id}/examples/{example_id}/attachments/{name}",
            examples::attachment,
        )
}

/// Every operation of the API, implemented or not.
pub fn operations() -> Vec<Operation> {
    table().operations
}

/// `/api/v1` in a process that does not serve the API (the `ingest` and
/// `worker` roles): every path answers 501 with an `Error` body, as
/// `/langsmith` paths a role does not serve do, so a misrouted request
/// says why instead of looking like an unknown path.
pub fn not_served_routes() -> Router<AppState> {
    Router::new()
        .route(PREFIX, any(not_served))
        .route(&format!("{PREFIX}/{{*path}}"), any(not_served))
}

/// The answer of [`not_served_routes`].
pub async fn not_served() -> Response {
    ApiError::new(
        ErrorCode::NotImplemented,
        "this orrery process does not serve the orrery API (its role is ingest or worker)",
    )
    .into_response()
}

/// The `/api/v1` routes.
pub fn routes() -> Router<AppState> {
    let api = table()
        .router
        .fallback(not_found)
        .method_not_allowed_fallback(method_not_allowed);
    Router::new().nest(PREFIX, api)
}

async fn not_found() -> Response {
    ApiError::new(ErrorCode::NotFound, "no such endpoint").into_response()
}

async fn method_not_allowed() -> Response {
    ApiError::new(
        ErrorCode::MethodNotAllowed,
        "the endpoint does not support this method",
    )
    .into_response()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    /// The operations of api/openapi.yaml as `METHOD path`.
    fn contract() -> BTreeSet<String> {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../api/openapi.yaml");
        let text = std::fs::read_to_string(path).unwrap();
        let document: serde_json::Value = serde_norway::from_str(&text).unwrap();
        let mut operations = BTreeSet::new();
        for (path, item) in document["paths"].as_object().unwrap() {
            for method in ["get", "put", "post", "patch", "delete"] {
                if item.get(method).is_some() {
                    operations.insert(format!("{} {path}", method.to_uppercase()));
                }
            }
        }
        operations
    }

    #[test]
    fn every_operation_of_the_contract_is_routed_once() {
        let routed: Vec<String> = operations()
            .iter()
            .map(|op| format!("{} {}", op.method, op.path))
            .collect();
        let unique: BTreeSet<String> = routed.iter().cloned().collect();
        assert_eq!(unique.len(), routed.len(), "an operation is routed twice");
        assert_eq!(unique, contract());
        // Building the router checks that the paths do not conflict.
        let _ = routes();
    }
}
