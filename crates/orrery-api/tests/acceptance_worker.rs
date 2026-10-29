//! Campaign B-2: worker API admission and lease fences with real stores.
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::too_many_lines)]

mod support;

use axum::Router;
use axum::http::{Method, StatusCode};
use orrery_core::ids::JobId;
use orrery_core::job::{JobKind, JobStatus};
use orrery_queue::{JobQueue, NewJob, QueueConfig};
use serde_json::{Value, json};
use support::{Answer, Fixture, request, send};

async fn post(app: &Router, token: &str, uri: &str, body: &Value) -> Answer {
    send(app, request(Method::POST, uri, Some(token), Some(body))).await
}

fn lease_body() -> Value {
    json!({"worker_id": "w", "kinds": ["acceptance"], "wait_seconds": 0})
}

async fn enqueue(f: &Fixture, queue: &JobQueue, name: &str) -> JobId {
    queue
        .enqueue(
            &f.scope,
            &[NewJob::new(JobKind::new("acceptance").unwrap(), name)],
        )
        .await
        .unwrap()[0]
        .id
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_invalid_leases_leave_jobs_queued() {
    let f = Fixture::new().await;
    let app = f.router();
    let queue = JobQueue::new(f.pg.meta.pool().clone(), QueueConfig::default());
    let id = enqueue(&f, &queue, "waiting").await;
    let token =
        f.pg.meta
            .worker_tokens()
            .create("acceptance")
            .await
            .unwrap()
            .token;
    let before = queue.get(&f.scope, id).await.unwrap().unwrap();
    // WRK-001: adjacent lower/upper refusals and wrong JSON types.
    for (field, invalid) in [
        (
            "worker_id",
            vec![
                json!(""),
                json!("w".repeat(129)),
                json!("contains space"),
                json!(1),
            ],
        ),
        (
            "kinds",
            vec![
                json!([]),
                json!(vec!["acceptance"; 33]),
                json!("acceptance"),
            ],
        ),
        ("max_jobs", vec![json!(0), json!(33), json!("1")]),
        ("wait_seconds", vec![json!(-1), json!(21), json!(false)]),
        ("lease_seconds", vec![json!(9), json!(601), json!("60")]),
    ] {
        for value in invalid {
            let mut body = lease_body();
            body[field] = value;
            let answer = post(&app, token.expose(), "/api/v1/worker/jobs/lease", &body).await;
            assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{field}");
            assert!(answer.body["error"]["message"].is_string());
            let after = queue.get(&f.scope, id).await.unwrap().unwrap();
            assert_eq!(after.status, JobStatus::Queued);
            assert_eq!(after.attempts, 0);
            assert_eq!(after.updated_at, before.updated_at);
            assert_eq!(after.locked_until, None);
        }
    }
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_inclusive_lease_bounds_return_only_requested_kinds() {
    let f = Fixture::new().await;
    let app = f.router();
    let queue = JobQueue::new(f.pg.meta.pool().clone(), QueueConfig::default());
    let token =
        f.pg.meta
            .worker_tokens()
            .create("acceptance")
            .await
            .unwrap()
            .token;
    let foreign = queue
        .enqueue(
            &f.scope,
            &[NewJob::new(JobKind::new("other_kind").unwrap(), "other")],
        )
        .await
        .unwrap()[0]
        .id;
    // WRK-001 and QUE-019: lower and upper bounds; the upper waiting
    // limit returns immediately because matching work is already present.
    for (index, seconds, count, wait, worker) in [
        (0, 10, 1, 0, "w".to_owned()),
        (1, 600, 32, 20, "w".repeat(128)),
    ] {
        for number in 0..count {
            enqueue(&f, &queue, &format!("job-{index}-{number}")).await;
        }
        let mut body = lease_body();
        body["lease_seconds"] = json!(seconds);
        body["max_jobs"] = json!(count);
        body["wait_seconds"] = json!(wait);
        body["worker_id"] = json!(worker);
        if index == 1 {
            body["kinds"] = json!(
                (0..31)
                    .map(|n| format!("absent_{n}"))
                    .chain(["acceptance".to_owned()])
                    .collect::<Vec<_>>()
            );
        }
        let answer = post(&app, token.expose(), "/api/v1/worker/jobs/lease", &body).await;
        assert_eq!(answer.status, StatusCode::OK);
        assert_eq!(answer.headers["cache-control"], "no-store");
        let jobs = answer.body["jobs"].as_array().unwrap();
        assert_eq!(jobs.len(), count);
        for job in jobs {
            assert_eq!(job["kind"], "acceptance");
            assert_eq!(job["attempts"], 1);
            assert_eq!(job["status"], "leased");
            assert!(job["job_key"].as_str().unwrap().starts_with("orrj_"));
        }
        let unleased = queue.get(&f.scope, foreign).await.unwrap().unwrap();
        assert_eq!(unleased.status, JobStatus::Queued);
        assert_eq!(unleased.attempts, 0);
    }
    let empty = post(
        &app,
        token.expose(),
        "/api/v1/worker/jobs/lease",
        &lease_body(),
    )
    .await;
    assert_eq!(empty.status, StatusCode::OK);
    assert_eq!(empty.body, json!({"jobs": []}));
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_heartbeat_bounds_and_stale_reports_preserve_the_lease() {
    let f = Fixture::new().await;
    let app = f.router();
    let queue = JobQueue::new(f.pg.meta.pool().clone(), QueueConfig::default());
    let id = enqueue(&f, &queue, "leased").await;
    let token =
        f.pg.meta
            .worker_tokens()
            .create("acceptance")
            .await
            .unwrap()
            .token;
    let leased = post(
        &app,
        token.expose(),
        "/api/v1/worker/jobs/lease",
        &lease_body(),
    )
    .await;
    assert_eq!(leased.status, StatusCode::OK);
    let uri = format!("/api/v1/worker/jobs/{id}/heartbeat");
    for seconds in [10, 600] {
        let body = json!({"worker_id": "w", "attempt": 1, "extend_seconds": seconds});
        let answer = post(&app, token.expose(), &uri, &body).await;
        assert_eq!(answer.status, StatusCode::OK);
        let stored = queue.get(&f.scope, id).await.unwrap().unwrap();
        assert_eq!(json!(stored.locked_until), answer.body["locked_until"]);
    }
    let before = queue.get(&f.scope, id).await.unwrap().unwrap();
    for seconds in [json!(9), json!(601), json!("60")] {
        let answer = post(
            &app,
            token.expose(),
            &uri,
            &json!({"worker_id": "w", "attempt": 1, "extend_seconds": seconds}),
        )
        .await;
        assert_eq!(answer.status, StatusCode::BAD_REQUEST);
        assert!(answer.body["error"]["message"].is_string());
        assert_eq!(
            queue.get(&f.scope, id).await.unwrap().unwrap().locked_until,
            before.locked_until
        );
    }
    // WRK-002/003/004: a wrong worker or attempt cannot change any state.
    for (worker, attempt) in [("other", 1), ("w", 2)] {
        for (operation, mut body) in [
            ("heartbeat", json!({"extend_seconds": 60})),
            ("complete", json!({"result": {"proof": "must not persist"}})),
            (
                "fail",
                json!({"error": "must not persist", "retryable": false}),
            ),
        ] {
            body["worker_id"] = json!(worker);
            body["attempt"] = json!(attempt);
            let answer = post(
                &app,
                token.expose(),
                &format!("/api/v1/worker/jobs/{id}/{operation}"),
                &body,
            )
            .await;
            assert_eq!(answer.status, StatusCode::CONFLICT);
            assert_eq!(answer.body["error"]["code"], "conflict");
            let after = queue.get(&f.scope, id).await.unwrap().unwrap();
            assert_eq!(after.status, JobStatus::Leased);
            assert_eq!(after.updated_at, before.updated_at);
            assert_eq!(after.result, before.result);
            assert_eq!(after.last_error, before.last_error);
            assert_eq!(after.locked_until, before.locked_until);
        }
    }
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_result_and_failure_limits_are_atomic() {
    let f = Fixture::new().await;
    let app = f.router();
    let queue = JobQueue::new(f.pg.meta.pool().clone(), QueueConfig::default());
    let token =
        f.pg.meta
            .worker_tokens()
            .create("acceptance")
            .await
            .unwrap()
            .token;
    for operation in ["complete", "fail"] {
        let id = enqueue(&f, &queue, operation).await;
        let answer = post(
            &app,
            token.expose(),
            "/api/v1/worker/jobs/lease",
            &lease_body(),
        )
        .await;
        assert_eq!(answer.status, StatusCode::OK);
        let before = queue.get(&f.scope, id).await.unwrap().unwrap();
        let uri = format!("/api/v1/worker/jobs/{id}/{operation}");
        let invalid = if operation == "complete" {
            vec![
                json!({"result": {"x": "x".repeat(65529)}}),
                json!({"result": []}),
            ]
        } else {
            vec![
                json!({"error": "", "retryable": false}),
                json!({"error": "x".repeat(2049), "retryable": false}),
                json!({"error": "x", "retryable": true, "retry_after_seconds": 3601}),
                json!({"error": 1, "retryable": false}),
            ]
        };
        for mut body in invalid {
            body["worker_id"] = json!("w");
            body["attempt"] = json!(1);
            let answer = post(&app, token.expose(), &uri, &body).await;
            assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{operation}");
            assert!(answer.body["error"]["message"].is_string());
            let after = queue.get(&f.scope, id).await.unwrap().unwrap();
            assert_eq!(after.updated_at, before.updated_at);
            assert_eq!(after.status, JobStatus::Leased);
            assert_eq!(after.result, before.result);
            assert_eq!(after.last_error, before.last_error);
        }
        let mut valid = if operation == "complete" {
            let result = json!({"x": "x".repeat(65528)});
            assert_eq!(serde_json::to_vec(&result).unwrap().len(), 65536);
            json!({"result": result})
        } else {
            json!({"error": "x".repeat(2048), "retryable": false, "retry_after_seconds": 3600})
        };
        valid["worker_id"] = json!("w");
        valid["attempt"] = json!(1);
        let answer = post(&app, token.expose(), &uri, &valid).await;
        assert_eq!(answer.status, StatusCode::OK);
        let stored = queue.get(&f.scope, id).await.unwrap().unwrap();
        if operation == "complete" {
            assert_eq!(stored.status, JobStatus::Succeeded);
            assert_eq!(stored.result, Some(valid["result"].clone()));
        } else {
            assert_eq!(stored.status, JobStatus::Failed);
            assert_eq!(stored.last_error.as_deref(), valid["error"].as_str());
        }
        // A second report after a successful transition cannot overwrite it.
        let late = post(&app, token.expose(), &uri, &valid).await;
        assert_eq!(late.status, StatusCode::CONFLICT);
        assert_eq!(late.body["error"]["code"], "conflict");
        assert_eq!(
            queue.get(&f.scope, id).await.unwrap().unwrap().updated_at,
            stored.updated_at
        );
    }
    f.drop().await;
}
