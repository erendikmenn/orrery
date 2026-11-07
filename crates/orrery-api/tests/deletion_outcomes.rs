//! The HTTP outcomes of deleting a dependency (data model 12.1, rows 3, 7, 8,
//! 10, 13, 14 and 17) over real Postgres/ClickHouse.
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
use orrery_core::ids::{FeedbackId, RuleId, RunId};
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

/// The evaluator of `rule`'s jobs and a rule of it on `project`.
async fn project_rule(f: &Fixture, router: &Router, project: &str, name: &str) -> (String, RuleId) {
    let body = json!({"name": name, "kind": "code", "feedback_keys": ["score"],
        "config": {"source": "def evaluate(run, example):\n    return {'score': 1}\n"}});
    let evaluator = call(
        f,
        router,
        Method::POST,
        "/api/v1/evaluators",
        Some(&body),
        StatusCode::CREATED,
    )
    .await;
    let evaluator = evaluator["id"].as_str().unwrap().to_owned();
    let body = json!({"name": name, "evaluator_id": evaluator, "target_kind": "project",
        "project_id": project});
    let rule = call(
        f,
        router,
        Method::POST,
        "/api/v1/evaluator-rules",
        Some(&body),
        StatusCode::CREATED,
    )
    .await;
    (evaluator, rule["id"].as_str().unwrap().parse().unwrap())
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_rule_of_a_deleted_target_reports_its_stopped_backfill_and_refuses_another() {
    let f = Fixture::new().await;
    let router = f.router();
    let target = run(&f, &router, "stopped-backfill").await;
    let project = target["project_id"].as_str().unwrap().to_owned();
    let (_, rule) = project_rule(&f, &router, &project, "stopped-backfill").await;
    let uri = format!("/api/v1/evaluator-rules/{rule}");
    let backfill = format!("{uri}/backfill");
    let range = json!({"start_time": ago(600)});
    let started = call(
        &f,
        &router,
        Method::POST,
        &backfill,
        Some(&range),
        StatusCode::ACCEPTED,
    )
    .await;
    assert_eq!(started["backfill"]["status"], "running");
    assert_eq!(started["backfill"]["stop_reason"], Value::Null);
    call(
        &f,
        &router,
        Method::DELETE,
        &format!("/api/v1/projects/{project}"),
        None,
        StatusCode::NO_CONTENT,
    )
    .await;
    let read = call(&f, &router, Method::GET, &uri, None, StatusCode::OK).await;
    assert_eq!(read["enabled"], false);
    assert_eq!(read["backfill"]["status"], "done");
    assert_eq!(read["backfill"]["stop_reason"], "target_deleted");
    assert!(read["backfill"]["finished_at"].is_string());
    call(
        &f,
        &router,
        Method::POST,
        &backfill,
        Some(&range),
        StatusCode::NOT_FOUND,
    )
    .await;
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_leased_rule_job_files_its_feedback_once_after_its_project_is_deleted() {
    let f = Fixture::new().await;
    let router = f.router();
    let target = run(&f, &router, "late-feedback").await;
    let run_id: RunId = target["id"].as_str().unwrap().parse().unwrap();
    let project = target["project_id"].as_str().unwrap().to_owned();
    let (_, rule) = project_rule(&f, &router, &project, "late-feedback").await;

    let idempotency = "rule:late-feedback";
    let mut job = NewJob::new(JobKind::new("evaluate_run").unwrap(), idempotency);
    job.rule_id = Some(rule);
    job.grants = JobGrants {
        runs: vec![run_id],
        feedback_runs: vec![run_id],
        ..JobGrants::default()
    };
    let queue = JobQueue::new(f.pg.meta.pool().clone(), QueueConfig::default());
    queue.enqueue(&f.scope, &[job]).await.unwrap();
    let token = f.pg.meta.worker_tokens().create("fleet").await.unwrap();
    let token = token.token.expose().clone();
    let lease = json!({"worker_id": "w", "kinds": ["evaluate_run"], "wait_seconds": 0});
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
    let job_id = leased.body["jobs"][0]["id"].as_str().unwrap();

    call(
        &f,
        &router,
        Method::DELETE,
        &format!("/api/v1/projects/{project}"),
        None,
        StatusCode::NO_CONTENT,
    )
    .await;

    // The worker names the project its job was enqueued with.
    let body = json!({"run_id": run_id, "project_id": project, "key": "score", "score": 1});
    let uri = "/api/v1/feedback";
    let first = send(&router, request(Method::POST, uri, Some(key), Some(&body))).await;
    assert_eq!(first.status, StatusCode::CREATED, "{}", first.body);
    assert_eq!(
        first.body["id"],
        FeedbackId::for_job(idempotency, "score").to_string()
    );
    // The hint is dropped; the row is filed by the run's own identity.
    assert_eq!(first.body["project_id"], project.as_str());
    // A second attempt overwrites the same feedback: it is filed once.
    let again = send(&router, request(Method::POST, uri, Some(key), Some(&body))).await;
    assert_eq!(again.status, StatusCode::CREATED, "{}", again.body);
    assert_eq!(feedback_of(&f, &router, &target).await, 1);

    let done = send(
        &router,
        request(
            Method::POST,
            &format!("/api/v1/worker/jobs/{job_id}/complete"),
            Some(&token),
            Some(&json!({"worker_id": "w", "attempt": 1, "result": {}})),
        ),
    )
    .await;
    assert_eq!(done.status, StatusCode::OK, "{}", done.body);
    assert_eq!(done.body["status"], "succeeded", "{}", done.body);

    // A tenant caller naming the deleted project stays refused, and
    // without that hint it may still write on the run (row 17).
    let human = json!({"run_id": run_id, "project_id": project, "key": "human", "score": 1});
    call(
        &f,
        &router,
        Method::POST,
        uri,
        Some(&human),
        StatusCode::NOT_FOUND,
    )
    .await;
    let human = json!({"run_id": run_id, "key": "human", "score": 1});
    call(
        &f,
        &router,
        Method::POST,
        uri,
        Some(&human),
        StatusCode::CREATED,
    )
    .await;
    assert_eq!(feedback_of(&f, &router, &target).await, 2);
    f.drop().await;
}
