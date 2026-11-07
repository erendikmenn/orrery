//! The HTTP outcomes of deleting a dependency (data model 12.1, rows 1, 3, 4,
//! 5, 7, 8, 10, 13, 14, 16 and 17) over real Postgres/ClickHouse.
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
use orrery_core::job::{
    EvaluatorGrant, ExampleGrant, JobGrants, JobKind, ProjectGrant, TraceGrant,
};
use orrery_ingest::testing::dotted_order;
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

/// Sends `body` to `uri` while a transaction of the test holds `lock`, and
/// checks that it waits for that transaction, which commits `lock`.
async fn waits_for(f: &Fixture, router: &Router, lock: String, uri: String, body: Value) -> u16 {
    let mut tx = f.pg.meta.pool().begin().await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(lock))
        .execute(&mut *tx)
        .await
        .unwrap();
    let (router, key) = (router.clone(), f.key.clone());
    let mut waiting = tokio::spawn(async move {
        send(
            &router,
            request(Method::POST, &uri, Some(&key), Some(&body)),
        )
        .await
    });
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(150), &mut waiting)
            .await
            .is_err(),
        "the submission did not wait for the deletion"
    );
    tx.commit().await.unwrap();
    waiting.await.unwrap().status.as_u16()
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_submission_racing_its_default_dataset_deletion_writes_nothing_when_it_loses() {
    let f = Fixture::new().await;
    let router = f.router();
    let run = run(&f, &router, "row-7").await;
    let dataset = dataset(&f, &router, "row-7").await;
    let mut settings = rubric("row-7");
    settings["default_dataset_id"] = json!(dataset);
    let (base, items) = queue(&f, &router, &settings, &[&run]).await;
    let review = json!({"status": "completed", "add_to_dataset": true,
                        "scores": [{"key": "quality", "score": 1}]});
    let lock = format!("UPDATE datasets SET deleted_at = clock_timestamp() WHERE id = '{dataset}'");
    let status = waits_for(
        &f,
        &router,
        lock,
        format!("{base}/items/{}/submit", items[0]),
        review,
    )
    .await;
    assert_eq!(status, 404);
    assert_eq!(feedback_of(&f, &router, &run).await, 0);
    let read = call(&f, &router, Method::GET, &base, None, StatusCode::OK).await;
    assert_eq!(read["item_counts"]["pending"], 1);
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_submission_racing_its_queue_deletion_writes_nothing_when_it_loses() {
    let f = Fixture::new().await;
    let router = f.router();
    let run = run(&f, &router, "row-14").await;
    let (base, items) = queue(&f, &router, &rubric("row-14"), &[&run]).await;
    let id = base.rsplit('/').next().unwrap();
    let review = json!({"status": "completed", "scores": [{"key": "quality", "score": 1}]});
    let lock = format!("DELETE FROM annotation_queues WHERE id = '{id}'");
    let status = waits_for(
        &f,
        &router,
        lock,
        format!("{base}/items/{}/submit", items[0]),
        review,
    )
    .await;
    assert_eq!(status, 404);
    assert_eq!(feedback_of(&f, &router, &run).await, 0);
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_patch_before_the_deletion_and_one_after_it_end_the_same_run() {
    let f = Fixture::new().await;
    let router = f.router();
    let name = "row-4-orders";
    let start = ago(10);
    let (before, after) = (RunId::new_v7(), RunId::new_v7());
    for id in [before, after] {
        let body = json!({"post": [root_run(id, start, name, "open", "chain")]});
        f.ingest_batch(&router, &body).await;
    }
    let read = async |id: RunId, f: &Fixture, router: &Router| {
        let uri = format!("/api/v1/runs/{id}");
        call(f, router, Method::GET, &uri, None, StatusCode::OK).await
    };
    let early = read(before, &f, &router).await;
    let late = read(after, &f, &router).await;
    let project = early["project_id"].as_str().unwrap().to_owned();
    f.ingest_batch(&router, &named_patch(&early, name)).await;
    call(
        &f,
        &router,
        Method::DELETE,
        &format!("/api/v1/projects/{project}"),
        None,
        StatusCode::NO_CONTENT,
    )
    .await;
    f.ingest_batch(&router, &named_patch(&late, name)).await;
    for id in [before, after] {
        let stored = read(id, &f, &router).await;
        assert_eq!(stored["project_id"], project.as_str());
        assert_eq!(stored["status"], "success", "{stored}");
    }
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_rule_of_a_deleted_target_cannot_be_enabled_until_it_points_at_a_live_one() {
    let f = Fixture::new().await;
    let router = f.router();
    let target = run(&f, &router, "retargeted").await;
    let live = run(&f, &router, "retargeted-live").await;
    let project = target["project_id"].as_str().unwrap().to_owned();
    let (evaluator, rule) = project_rule(&f, &router, &project, "retargeted").await;
    let uri = format!("/api/v1/evaluator-rules/{rule}");
    call(
        &f,
        &router,
        Method::DELETE,
        &format!("/api/v1/projects/{project}"),
        None,
        StatusCode::NO_CONTENT,
    )
    .await;
    let body = json!({"name": "retargeted", "evaluator_id": evaluator, "enabled": true,
        "target_kind": "project", "project_id": project});
    call(
        &f,
        &router,
        Method::PUT,
        &uri,
        Some(&body),
        StatusCode::NOT_FOUND,
    )
    .await;
    let read = call(&f, &router, Method::GET, &uri, None, StatusCode::OK).await;
    assert_eq!(read["enabled"], false);

    let body = json!({"name": "retargeted", "evaluator_id": evaluator, "enabled": true,
        "target_kind": "project", "project_id": live["project_id"]});
    let replaced = call(&f, &router, Method::PUT, &uri, Some(&body), StatusCode::OK).await;
    assert_eq!(replaced["enabled"], true);
    let range = json!({"start_time": ago(600)});
    let started = call(
        &f,
        &router,
        Method::POST,
        &format!("{uri}/backfill"),
        Some(&range),
        StatusCode::ACCEPTED,
    )
    .await;
    assert_eq!(started["backfill"]["status"], "running");
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_dataset_rule_stops_like_a_project_rule_when_its_dataset_is_deleted() {
    let f = Fixture::new().await;
    let router = f.router();
    let dataset = dataset(&f, &router, "stopped-dataset").await;
    let body = json!({"name": "stopped-dataset", "kind": "code", "feedback_keys": ["score"],
        "config": {"source": "def evaluate(run, example):\n    return {'score': 1}\n"}});
    let evaluator = call(
        &f,
        &router,
        Method::POST,
        "/api/v1/evaluators",
        Some(&body),
        StatusCode::CREATED,
    )
    .await;
    let body = json!({"name": "stopped-dataset", "evaluator_id": evaluator["id"],
        "target_kind": "dataset", "dataset_id": dataset});
    let rule = call(
        &f,
        &router,
        Method::POST,
        "/api/v1/evaluator-rules",
        Some(&body),
        StatusCode::CREATED,
    )
    .await;
    let uri = format!("/api/v1/evaluator-rules/{}", rule["id"].as_str().unwrap());
    let range = json!({"start_time": ago(600)});
    let backfill = format!("{uri}/backfill");
    call(
        &f,
        &router,
        Method::POST,
        &backfill,
        Some(&range),
        StatusCode::ACCEPTED,
    )
    .await;
    call(
        &f,
        &router,
        Method::DELETE,
        &format!("/api/v1/datasets/{dataset}"),
        None,
        StatusCode::NO_CONTENT,
    )
    .await;
    let read = call(&f, &router, Method::GET, &uri, None, StatusCode::OK).await;
    assert_eq!(read["enabled"], false);
    assert_eq!(read["backfill"]["status"], "done");
    assert_eq!(read["backfill"]["stop_reason"], "target_deleted");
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

/// A batch of `patch`es naming `project`, as `RunTree.patch` sends them.
fn named_patch(run: &Value, project: &str) -> Value {
    json!({"patch": [{
        "id": run["id"], "trace_id": run["trace_id"], "session_name": project,
        "dotted_order": run["dotted_order"], "outputs": {"late": true},
        "end_time": orrery_core::time::Timestamp::now(),
    }]})
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_run_completed_under_a_tombstone_reads_by_id_and_in_no_project() {
    let f = Fixture::new().await;
    let router = f.router();
    let id = RunId::new_v7();
    let name = "tombstoned-reads";
    let body = json!({"post": [root_run(id, ago(10), name, "open", "chain")]});
    f.ingest_batch(&router, &body).await;
    let uri = format!("/api/v1/runs/{id}");
    let open = call(&f, &router, Method::GET, &uri, None, StatusCode::OK).await;
    let project = open["project_id"].as_str().unwrap().to_owned();
    call(
        &f,
        &router,
        Method::DELETE,
        &format!("/api/v1/projects/{project}"),
        None,
        StatusCode::NO_CONTENT,
    )
    .await;

    f.ingest_batch(&router, &named_patch(&open, name)).await;
    let read = call(&f, &router, Method::GET, &uri, None, StatusCode::OK).await;
    assert_eq!(read["project_id"], project.as_str());
    assert_eq!(read["status"], "success", "{read}");
    let langsmith = format!("/langsmith/runs/{id}");
    let read = call(&f, &router, Method::GET, &langsmith, None, StatusCode::OK).await;
    assert_eq!(read["outputs"]["late"], true, "{read}");
    let trace = format!("/api/v1/traces/{id}");
    call(&f, &router, Method::GET, &trace, None, StatusCode::OK).await;

    // No project read reaches it: the project itself is gone, and no name
    // came back for it.
    call(
        &f,
        &router,
        Method::GET,
        &format!("/api/v1/projects/{project}"),
        None,
        StatusCode::NOT_FOUND,
    )
    .await;
    let listed = call(
        &f,
        &router,
        Method::GET,
        "/api/v1/projects?limit=200",
        None,
        StatusCode::OK,
    )
    .await;
    assert!(
        listed["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["name"] != name),
        "{listed}"
    );
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_revoked_worker_token_gets_401_and_its_lease_is_reaped_normally() {
    let f = Fixture::new().await;
    let router = f.router();
    let queue = JobQueue::new(f.pg.meta.pool().clone(), QueueConfig::default());
    let job = NewJob::new(JobKind::new("evaluate_run").unwrap(), "revoked-lease");
    queue.enqueue(&f.scope, &[job]).await.unwrap();
    let created = f.pg.meta.worker_tokens().create("fleet").await.unwrap();
    let token = created.token.expose().clone();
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
    let job_id = leased.body["jobs"][0]["id"].as_str().unwrap().to_owned();

    let revoked =
        f.pg.meta
            .worker_tokens()
            .revoke(created.record.id)
            .await
            .unwrap()
            .unwrap();
    f.auth.forget_worker_token(&revoked.prefix);
    let body = json!({"worker_id": "w", "attempt": 1});
    let uri = format!("/api/v1/worker/jobs/{job_id}/heartbeat");
    let refused = send(
        &router,
        request(Method::POST, &uri, Some(&token), Some(&body)),
    )
    .await;
    assert_eq!(refused.status, StatusCode::UNAUTHORIZED, "{}", refused.body);

    let id = job_id.parse().unwrap();
    queue.expire_lease(id).await;
    assert_eq!(queue.reap().await.unwrap(), 1);
    let job = queue.get(&f.scope, id).await.unwrap().unwrap();
    assert_eq!(job.status, orrery_core::job::JobStatus::Queued);
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn feedback_on_a_run_of_a_deleted_project_follows_the_run_not_the_project() {
    let f = Fixture::new().await;
    let router = f.router();
    let target = run(&f, &router, "feedback-after").await;
    let project = target["project_id"].as_str().unwrap().to_owned();
    call(
        &f,
        &router,
        Method::DELETE,
        &format!("/api/v1/projects/{project}"),
        None,
        StatusCode::NO_CONTENT,
    )
    .await;
    let v1 = "/api/v1/feedback";
    // A tenant caller without the hint, and a LangSmith one with it.
    let plain = json!({"run_id": target["id"], "key": "human", "score": 1});
    call(
        &f,
        &router,
        Method::POST,
        v1,
        Some(&plain),
        StatusCode::CREATED,
    )
    .await;
    let hinted = json!({"run_id": target["id"], "key": "sdk", "score": 1,
                        "session_id": project});
    let written = send(
        &router,
        request(
            Method::POST,
            "/langsmith/feedback",
            Some(&f.key),
            Some(&hinted),
        ),
    )
    .await;
    assert!(written.status.is_success(), "{}", written.body);
    assert_eq!(feedback_of(&f, &router, &target).await, 2);
    // The orrery API refuses the deleted project as a hint and as a target.
    let named = json!({"run_id": target["id"], "project_id": project, "key": "n", "score": 1});
    call(
        &f,
        &router,
        Method::POST,
        v1,
        Some(&named),
        StatusCode::NOT_FOUND,
    )
    .await;
    let project_level = json!({"project_id": project, "key": "p", "score": 1});
    call(
        &f,
        &router,
        Method::POST,
        v1,
        Some(&project_level),
        StatusCode::NOT_FOUND,
    )
    .await;
    let session_level = json!({"session_id": project, "key": "s", "score": 1});
    let refused = send(
        &router,
        request(
            Method::POST,
            "/langsmith/feedback",
            Some(&f.key),
            Some(&session_level),
        ),
    )
    .await;
    assert!(refused.status.is_client_error(), "{}", refused.body);
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_job_trace_follows_the_same_rule_after_the_evaluators_project_is_deleted() {
    let f = Fixture::new().await;
    let router = f.router();
    let queue = JobQueue::new(f.pg.meta.pool().clone(), QueueConfig::default());
    let token = f.pg.meta.worker_tokens().create("fleet").await.unwrap();
    let token = token.token.expose().clone();
    let lease = json!({"worker_id": "w", "kinds": ["evaluate_run"], "max_jobs": 2,
                       "wait_seconds": 0});
    let (first, second) = (RunId::new_v7(), RunId::new_v7());
    let mut jobs = Vec::new();
    for (key, root) in [("first", first), ("second", second)] {
        let mut job = NewJob::new(JobKind::new("evaluate_run").unwrap(), key);
        job.grants = JobGrants {
            trace: Some(TraceGrant {
                trace_id: orrery_core::ids::TraceId::from_uuid(root.as_uuid()),
                project: ProjectGrant::Name("evaluators".to_owned()),
                reference_example_id: None,
            }),
            ..JobGrants::default()
        };
        jobs.push(job);
    }
    queue.enqueue(&f.scope, &jobs).await.unwrap();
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
    let key_of = |wanted: &str| {
        leased.body["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|job| job["idempotency_key"] == wanted)
            .unwrap()["job_key"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let (first_key, second_key) = (key_of("first"), key_of("second"));
    let batch = |key: String, body: Value| {
        let router = router.clone();
        async move {
            send(
                &router,
                request(
                    Method::POST,
                    "/langsmith/runs/batch",
                    Some(&key),
                    Some(&body),
                ),
            )
            .await
        }
    };
    let start = ago(5);
    let post = |id: RunId| json!({"post": [root_run(id, start, "evaluators", "judge", "chain")]});
    let written = batch(first_key.clone(), post(first)).await;
    assert_eq!(written.status, StatusCode::ACCEPTED, "{}", written.body);
    let projects = f.pg.meta.projects();
    let evaluators = projects
        .get_by_name(&f.scope, "evaluators")
        .await
        .unwrap()
        .unwrap();
    assert!(projects.delete(&f.scope, evaluators.id).await.unwrap());
    f.ingest.forget_project(&f.scope, evaluators.id);

    // Its open run stays where it started, and nothing recreates the name.
    let patch = json!({"patch": [{
        "id": first, "trace_id": first, "session_name": "evaluators",
        "dotted_order": dotted_order(None, start, first), "outputs": {"score": 1},
        "end_time": orrery_core::time::Timestamp::now(),
    }]});
    let written = batch(first_key, patch).await;
    assert_eq!(written.status, StatusCode::ACCEPTED, "{}", written.body);
    assert!(
        projects
            .get_by_name(&f.scope, "evaluators")
            .await
            .unwrap()
            .is_none()
    );
    let read = call(
        &f,
        &router,
        Method::GET,
        &format!("/api/v1/runs/{first}"),
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(read["status"], "success", "{read}");
    assert_eq!(read["project_id"], json!(evaluators.id));

    // A job's new trace is an ordinary create: it brings the project back.
    let written = batch(second_key, post(second)).await;
    assert_eq!(written.status, StatusCode::ACCEPTED, "{}", written.body);
    let reborn = projects
        .get_by_name(&f.scope, "evaluators")
        .await
        .unwrap()
        .unwrap();
    assert_ne!(reborn.id, evaluators.id);
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_job_keys_read_of_a_deleted_datasets_example_is_not_found() {
    let f = Fixture::new().await;
    let router = f.router();
    let dataset = dataset(&f, &router, "row-6-evaluator").await;
    let written = call(
        &f,
        &router,
        Method::POST,
        "/langsmith/examples/bulk",
        Some(&json!([{"dataset_id": dataset, "inputs": {"q": 1}, "outputs": {"a": 1}}])),
        StatusCode::OK,
    )
    .await;
    let example = written[0]["id"].as_str().unwrap().to_owned();
    let mut job = NewJob::new(JobKind::new("evaluate_run").unwrap(), "row-6-evaluator");
    job.grants = JobGrants {
        examples: vec![ExampleGrant {
            dataset_id: dataset.parse().unwrap(),
            example_id: example.parse().unwrap(),
        }],
        ..JobGrants::default()
    };
    let queue = JobQueue::new(f.pg.meta.pool().clone(), QueueConfig::default());
    queue.enqueue(&f.scope, &[job]).await.unwrap();
    let token = f.pg.meta.worker_tokens().create("fleet").await.unwrap();
    let lease = json!({"worker_id": "w", "kinds": ["evaluate_run"], "wait_seconds": 0});
    let leased = send(
        &router,
        request(
            Method::POST,
            "/api/v1/worker/jobs/lease",
            Some(token.token.expose()),
            Some(&lease),
        ),
    )
    .await;
    let key = leased.body["jobs"][0]["job_key"].as_str().unwrap();
    let uri = format!("/api/v1/datasets/{dataset}/examples/{example}");
    let read = send(&router, request(Method::GET, &uri, Some(key), None)).await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    call(
        &f,
        &router,
        Method::DELETE,
        &format!("/api/v1/datasets/{dataset}"),
        None,
        StatusCode::NO_CONTENT,
    )
    .await;
    // The worker turns this answer into error feedback on the run.
    let read = send(&router, request(Method::GET, &uri, Some(key), None)).await;
    assert_eq!(read.status, StatusCode::NOT_FOUND, "{}", read.body);
    f.drop().await;
}
