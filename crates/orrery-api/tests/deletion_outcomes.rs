//! The HTTP outcomes of deleting a dependency (data model 12.1, rows 3, 7, 8,
//! 10, 13 and 14) over real Postgres/ClickHouse.
#![allow(
    clippy::expect_used,
    clippy::disallowed_methods,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::too_many_lines
)]
mod support;

use axum::{
    Router,
    http::{Method, StatusCode},
};
use orrery_core::ids::RunId;
use orrery_core::job::{EvaluatorGrant, JobGrants, JobKind};
use orrery_queue::{JobQueue, NewJob, QueueConfig};
use serde_json::{Value, json};
use support::{Fixture, ago, ended, request, root_run, send};

async fn call(
    f: &Fixture,
    router: &Router,
    method: Method,
    uri: &str,
    body: Option<&Value>,
    status: StatusCode,
) -> Value {
    let answer = send(router, request(method, uri, Some(&f.key), body)).await;
    assert_eq!(answer.status, status, "{uri}: {}", answer.body);
    answer.body
}

async fn run(f: &Fixture, router: &Router, name: &str) -> Value {
    let id = RunId::new_v7();
    let run = ended(
        root_run(id, ago(10), name, "answer", "chain"),
        5,
        &json!({"answer": "yes"}),
        None,
    );
    f.ingest_batch(router, &json!({"post": [run]})).await;
    let uri = format!("/api/v1/runs/{id}");
    call(f, router, Method::GET, &uri, None, StatusCode::OK).await
}

async fn dataset(f: &Fixture, router: &Router, name: &str) -> String {
    let body = json!({"name": name});
    let created = call(
        f,
        router,
        Method::POST,
        "/api/v1/datasets",
        Some(&body),
        StatusCode::CREATED,
    )
    .await;
    created["id"].as_str().unwrap().to_owned()
}

/// A queue of one rubric key, whose config exists, and one item per run.
async fn queue(
    f: &Fixture,
    router: &Router,
    settings: &Value,
    runs: &[&Value],
) -> (String, Vec<String>) {
    let config = json!({"config": {"type": "continuous", "min": 0, "max": 1}});
    call(
        f,
        router,
        Method::PUT,
        "/api/v1/feedback-configs/quality",
        Some(&config),
        StatusCode::OK,
    )
    .await;
    let created = call(
        f,
        router,
        Method::POST,
        "/api/v1/annotation-queues",
        Some(settings),
        StatusCode::CREATED,
    )
    .await;
    let base = format!(
        "/api/v1/annotation-queues/{}",
        created["id"].as_str().unwrap()
    );
    let ids: Vec<&Value> = runs.iter().map(|run| &run["id"]).collect();
    let added = call(
        f,
        router,
        Method::POST,
        &format!("{base}/items"),
        Some(&json!({"run_ids": ids})),
        StatusCode::CREATED,
    )
    .await;
    let items = added["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["id"].as_str().unwrap().to_owned())
        .collect();
    (base, items)
}

fn rubric(name: &str) -> Value {
    json!({"name": name, "rubric_items": [{"feedback_key": "quality", "is_required": true}]})
}

async fn feedback_of(f: &Fixture, router: &Router, run: &Value) -> usize {
    let uri = format!("/api/v1/feedback?run_id={}", run["id"].as_str().unwrap());
    let found = call(f, router, Method::GET, &uri, None, StatusCode::OK).await;
    found["items"].as_array().unwrap().len()
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn comparing_a_deleted_experiment_is_not_found_never_a_server_error() {
    let f = Fixture::new().await;
    let router = f.router();
    let dataset = dataset(&f, &router, "compared").await;
    let session = json!({"name": "compared", "reference_dataset_id": dataset});
    let experiment = call(
        &f,
        &router,
        Method::POST,
        "/langsmith/sessions",
        Some(&session),
        StatusCode::OK,
    )
    .await;
    let id = experiment["id"].as_str().unwrap();
    let compare = json!({"experiment_ids": [id]});
    let uri = "/api/v1/experiments/compare";
    call(
        &f,
        &router,
        Method::POST,
        uri,
        Some(&compare),
        StatusCode::OK,
    )
    .await;
    call(
        &f,
        &router,
        Method::DELETE,
        &format!("/api/v1/projects/{id}"),
        None,
        StatusCode::NO_CONTENT,
    )
    .await;
    call(
        &f,
        &router,
        Method::POST,
        uri,
        Some(&compare),
        StatusCode::NOT_FOUND,
    )
    .await;
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_deleted_default_dataset_refuses_copies_before_any_write() {
    let f = Fixture::new().await;
    let router = f.router();
    let run = run(&f, &router, "default-dataset").await;
    let dataset = dataset(&f, &router, "default-dataset").await;
    let mut settings = rubric("default-dataset");
    settings["default_dataset_id"] = json!(dataset);
    let (base, items) = queue(&f, &router, &settings, &[&run]).await;
    call(
        &f,
        &router,
        Method::DELETE,
        &format!("/api/v1/datasets/{dataset}"),
        None,
        StatusCode::NO_CONTENT,
    )
    .await;
    // The queue's metadata stays readable.
    let read = call(&f, &router, Method::GET, &base, None, StatusCode::OK).await;
    assert_eq!(read["name"], "default-dataset");

    let scores = json!([{"key": "quality", "score": 1}]);
    let uri = format!("{base}/items/{}/submit", items[0]);
    let copying = json!({"status": "completed", "add_to_dataset": true, "scores": scores});
    call(
        &f,
        &router,
        Method::POST,
        &uri,
        Some(&copying),
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_eq!(feedback_of(&f, &router, &run).await, 0);
    let read = call(&f, &router, Method::GET, &base, None, StatusCode::OK).await;
    assert_eq!(read["item_counts"]["pending"], 1);
    assert_eq!(read["item_counts"]["completed"], 0);

    // Without the copy the item is still reviewable.
    let plain = json!({"status": "completed", "scores": scores});
    call(
        &f,
        &router,
        Method::POST,
        &uri,
        Some(&plain),
        StatusCode::OK,
    )
    .await;
    assert_eq!(feedback_of(&f, &router, &run).await, 1);
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn from_runs_after_a_dataset_deletion_is_not_found_and_hides_earlier_copies() {
    let f = Fixture::new().await;
    let router = f.router();
    let run = run(&f, &router, "from-runs").await;
    let dataset = dataset(&f, &router, "from-runs").await;
    let base = format!("/api/v1/datasets/{dataset}");
    let body = json!({"runs": [{"run_id": run["id"], "trace_id": run["trace_id"]}]});
    let uri = format!("{base}/examples/from-runs");
    call(
        &f,
        &router,
        Method::POST,
        &uri,
        Some(&body),
        StatusCode::CREATED,
    )
    .await;
    call(
        &f,
        &router,
        Method::DELETE,
        &base,
        None,
        StatusCode::NO_CONTENT,
    )
    .await;
    call(
        &f,
        &router,
        Method::POST,
        &uri,
        Some(&body),
        StatusCode::NOT_FOUND,
    )
    .await;
    let examples = format!("{base}/examples");
    call(
        &f,
        &router,
        Method::GET,
        &examples,
        None,
        StatusCode::NOT_FOUND,
    )
    .await;
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn rubric_configs_are_fenced_and_queue_deletion_keeps_submitted_feedback() {
    let f = Fixture::new().await;
    let router = f.router();
    let first = run(&f, &router, "queue-deletion").await;
    let second = run(&f, &router, "queue-deletion").await;
    let (base, items) = queue(&f, &router, &rubric("queue-deletion"), &[&first, &second]).await;
    let config = "/api/v1/feedback-configs/quality";
    call(
        &f,
        &router,
        Method::DELETE,
        config,
        None,
        StatusCode::CONFLICT,
    )
    .await;
    let review = json!({"status": "completed", "scores": [{"key": "quality", "score": 1}]});
    call(
        &f,
        &router,
        Method::POST,
        &format!("{base}/items/{}/submit", items[0]),
        Some(&review),
        StatusCode::OK,
    )
    .await;
    call(
        &f,
        &router,
        Method::DELETE,
        &base,
        None,
        StatusCode::NO_CONTENT,
    )
    .await;
    call(
        &f,
        &router,
        Method::POST,
        &format!("{base}/items/{}/submit", items[1]),
        Some(&review),
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_eq!(feedback_of(&f, &router, &first).await, 1);
    assert_eq!(feedback_of(&f, &router, &second).await, 0);
    // Deleting the released config does not touch the feedback filed under it.
    call(
        &f,
        &router,
        Method::DELETE,
        config,
        None,
        StatusCode::NO_CONTENT,
    )
    .await;
    assert_eq!(feedback_of(&f, &router, &first).await, 1);
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_leased_job_keeps_its_pinned_revision_after_the_evaluator_is_deleted() {
    let f = Fixture::new().await;
    let router = f.router();
    let body = json!({"name": "pinned", "kind": "code", "feedback_keys": ["score"],
        "config": {"source": "def evaluate(run, example):\n    return {'score': 1}\n"}});
    let created = call(
        &f,
        &router,
        Method::POST,
        "/api/v1/evaluators",
        Some(&body),
        StatusCode::CREATED,
    )
    .await;
    let id = created["id"].as_str().unwrap();
    let mut job = NewJob::new(JobKind::new("evaluate_run").unwrap(), "pinned-revision");
    job.grants = JobGrants {
        evaluator: Some(EvaluatorGrant {
            evaluator_id: id.parse().unwrap(),
            revision: 1,
        }),
        ..JobGrants::default()
    };
    let queue = JobQueue::new(f.pg.meta.pool().clone(), QueueConfig::default());
    queue.enqueue(&f.scope, &[job]).await.unwrap();
    let token = f.pg.meta.worker_tokens().create("fleet").await.unwrap();
    let lease = json!({"worker_id": "w", "kinds": ["evaluate_run"], "wait_seconds": 0});
    let token = token.token.expose().clone();
    let leased = send(
        &router,
        request(
            Method::POST,
            "/api/v1/worker/jobs/lease",
            Some(&token),
            Some(&lease),
        ),
    )
    .await;
    assert_eq!(leased.status, StatusCode::OK, "{}", leased.body);
    let key = leased.body["jobs"][0]["job_key"].as_str().unwrap();

    call(
        &f,
        &router,
        Method::DELETE,
        &format!("/api/v1/evaluators/{id}"),
        None,
        StatusCode::NO_CONTENT,
    )
    .await;
    let uri = format!("/api/v1/evaluators/{id}/revisions/1");
    let read = send(&router, request(Method::GET, &uri, Some(key), None)).await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    call(&f, &router, Method::GET, &uri, None, StatusCode::NOT_FOUND).await;
    f.drop().await;
}
