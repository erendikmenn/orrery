//! A leased job reads nothing of a deleted trace (data model 12.1 row 22,
//! ADR 0034), and project deletes write a tombstone before they answer.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::too_many_lines
)]

mod support;

use axum::http::{Method, StatusCode};
use orrery_core::ids::{RunId, TraceId};
use orrery_core::job::{JobGrants, JobKind};
use orrery_core::time::Timestamp;
use orrery_queue::{JobQueue, NewJob, QueueConfig};
use serde_json::json;
use support::{Fixture, ago, ended, request, root_run, send};

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_leased_job_reads_nothing_of_a_fenced_trace() {
    let f = Fixture::new().await;
    let router = f.router();
    let run = RunId::new_v7();
    let trace = TraceId::from_uuid(run.as_uuid());
    let posts = vec![ended(
        root_run(run, ago(60), "app", "agent", "chain"),
        10,
        &json!({"answer": 42}),
        None,
    )];
    f.ingest_batch(&router, &json!({ "post": posts })).await;
    let mut job = NewJob::new(JobKind::new("evaluate_run").unwrap(), "fence:job");
    job.grants = JobGrants {
        runs: vec![run],
        traces: vec![trace],
        feedback_runs: vec![run],
        ..JobGrants::default()
    };
    let queue = JobQueue::new(f.pg.meta.pool().clone(), QueueConfig::default());
    queue.enqueue(&f.scope, &[job]).await.unwrap();
    let token = f.pg.meta.worker_tokens().create("fleet").await.unwrap();
    let leased = send(
        &router,
        request(
            Method::POST,
            "/api/v1/worker/jobs/lease",
            Some(token.token.expose()),
            Some(&json!({"worker_id": "w", "kinds": ["evaluate_run"], "wait_seconds": 0})),
        ),
    )
    .await;
    let key = leased.body["jobs"][0]["job_key"]
        .as_str()
        .unwrap()
        .to_owned();
    let run_url = format!("/api/v1/runs/{run}");
    let trace_url = format!("/api/v1/traces/{trace}");
    let payload_url = format!("/api/v1/runs/{run}/payloads/outputs");
    let urls = [&run_url, &trace_url, &payload_url];
    for url in urls {
        let read = send(&router, request(Method::GET, url, Some(&key), None)).await;
        assert_eq!(read.status, StatusCode::OK, "{url}: {}", read.body);
    }
    f.pg.meta
        .trace_deletions()
        .fence(&f.scope, None, &[trace], "test", Timestamp::now())
        .await
        .unwrap();
    for url in urls {
        let read = send(&router, request(Method::GET, url, Some(&key), None)).await;
        assert_eq!(read.status, StatusCode::NOT_FOUND, "{url}: {}", read.body);
    }
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn deleting_a_project_writes_its_tombstone_first() {
    let f = Fixture::new().await;
    let router = f.router();
    let project = send(
        &router,
        request(
            Method::POST,
            "/api/v1/projects",
            Some(&f.key),
            Some(&json!({"name": "doomed"})),
        ),
    )
    .await;
    let id = project.body["id"].as_str().unwrap().to_owned();
    let answer = send(
        &router,
        request(
            Method::DELETE,
            &format!("/api/v1/projects/{id}"),
            Some(&f.key),
            None,
        ),
    )
    .await;
    assert_eq!(answer.status, StatusCode::NO_CONTENT, "{}", answer.body);
    let tombstones = f
        .blob
        .list_tombstones(f.scope.workspace_id())
        .await
        .unwrap();
    assert_eq!(tombstones.len(), 1, "{tombstones:?}");
    assert_eq!(tombstones[0].kind, orrery_blob::TombstoneKind::Project);
    assert_eq!(tombstones[0].project_id.unwrap().to_string(), id);
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_langsmith_session_delete_writes_its_tombstone_first() {
    let f = Fixture::new().await;
    let router = f.router();
    let project = send(
        &router,
        request(
            Method::POST,
            "/api/v1/projects",
            Some(&f.key),
            Some(&json!({"name": "doomed-session"})),
        ),
    )
    .await;
    let id = project.body["id"].as_str().unwrap().to_owned();
    let answer = send(
        &router,
        request(
            Method::DELETE,
            &format!("/langsmith/sessions/{id}"),
            Some(&f.key),
            None,
        ),
    )
    .await;
    assert_eq!(answer.status, StatusCode::NO_CONTENT, "{}", answer.body);
    let tombstones = f
        .blob
        .list_tombstones(f.scope.workspace_id())
        .await
        .unwrap();
    assert_eq!(tombstones.len(), 1, "{tombstones:?}");
    assert_eq!(tombstones[0].kind, orrery_blob::TombstoneKind::Project);
    assert_eq!(tombstones[0].project_id.unwrap().to_string(), id);
    f.drop().await;
}
