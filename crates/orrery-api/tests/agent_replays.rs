//! Edited steps that an agent is run again from (`api/openapi.yaml`, tag
//! Replays; ADR 0045), against real ClickHouse and Postgres. What deleting a
//! trace does to them is in `trace_deletion.rs`.

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

mod support;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use orrery_core::ids::RunId;
use orrery_core::job::JobKind;
use orrery_queue::{JobQueue, NewJob, QueueConfig};
use serde_json::{Value, json};
use support::{Answer, Child, Fixture, ago, child_run, ended, request, root_run, send};

/// An agent with one tool step in `project`: the root and the tool.
async fn agent(f: &Fixture, router: &Router, project: &str) -> (RunId, RunId) {
    let (root, tool) = (RunId::new_v7(), RunId::new_v7());
    let post = root_run(root, ago(60), project, "agent", "chain");
    let child = child_run(
        &Child {
            id: tool,
            trace: root,
            parent: root,
            parent_order: post["dotted_order"].as_str().unwrap(),
            start: ago(59),
        },
        project,
        "search",
        "tool",
    );
    let child = ended(child, 5, &json!({"output": "sunny"}), None);
    f.ingest_batch(router, &json!({"post": [post, child]}))
        .await;
    (root, tool)
}

async fn call(
    router: &Router,
    key: &str,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> Answer {
    let uri = format!("/api/v1{uri}");
    send(router, request(method, &uri, Some(key), body.as_ref())).await
}

/// `POST /replays` with `text` as its exact bytes.
async fn post_text(router: &Router, key: &str, text: String) -> Answer {
    let request = Request::post("/api/v1/replays")
        .header("x-api-key", key)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(text))
        .unwrap();
    send(router, request).await
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn an_edited_step_is_kept_exactly_and_listed_by_its_trace() {
    let f = Fixture::new().await;
    let router = f.router();
    let (root, tool) = agent(&f, &router, "app").await;

    let edit = r#"{"output":{"id":123456789012345678901234567890,"nul":"\u0000","price":1.10}}"#;
    let body = format!(r#"{{"trace_id":"{root}","run_id":"{tool}","outputs":{edit}}}"#);
    let created = post_text(&router, &f.key, body).await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    assert_eq!(created.body["edited"], "outputs");
    assert_eq!(created.body["inputs"], Value::Null);
    assert_eq!(created.body["project_name"], "app replays");
    let id = created.body["id"].as_str().unwrap().to_owned();

    let read = call(
        &router,
        &f.key,
        Method::GET,
        &format!("/replays/{id}"),
        None,
    )
    .await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    assert_eq!(
        read.bytes, created.bytes,
        "a read answers what the create did"
    );
    let text = String::from_utf8(read.bytes).unwrap();
    assert!(text.contains(edit), "the edit comes back as sent: {text}");

    // The second replay of the trace uses the project the first one made.
    let inputs = json!({"trace_id": root, "run_id": tool, "inputs": {"q": "Ankara"}});
    let second = call(&router, &f.key, Method::POST, "/replays", Some(inputs)).await;
    assert_eq!(second.status, StatusCode::CREATED, "{}", second.body);
    assert_eq!(second.body["edited"], "inputs");
    assert_eq!(second.body["inputs"], json!({"q": "Ankara"}));
    assert_eq!(second.body["outputs"], Value::Null);
    assert_eq!(second.body["project_id"], created.body["project_id"]);

    let uri = format!("/replays?trace_id={root}&limit=1");
    let page = call(&router, &f.key, Method::GET, &uri, None).await;
    assert_eq!(page.body["items"][0]["id"], second.body["id"]);
    assert!(
        page.body["items"][0].get("inputs").is_none(),
        "a list leaves the edits out: {}",
        page.body
    );
    let uri = format!(
        "{uri}&cursor={}",
        page.body["next_cursor"].as_str().unwrap()
    );
    let page = call(&router, &f.key, Method::GET, &uri, None).await;
    assert_eq!(page.body["items"][0]["id"], json!(id));
    assert_eq!(page.body["next_cursor"], Value::Null);

    // Without its project the agent has nowhere to write: the replay says so.
    let project = created.body["project_id"].as_str().unwrap();
    let gone = call(
        &router,
        &f.key,
        Method::DELETE,
        &format!("/projects/{project}"),
        None,
    )
    .await;
    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.body);
    let uri = format!("/replays/{id}");
    let read = call(&router, &f.key, Method::GET, &uri, None).await;
    assert_eq!(read.body["project_id"], Value::Null, "{}", read.body);
    assert_eq!(read.body["project_name"], Value::Null);

    let deleted = call(&router, &f.key, Method::DELETE, &uri, None).await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT);
    for method in [Method::GET, Method::DELETE] {
        let answer = call(&router, &f.key, method, &uri, None).await;
        assert_eq!(answer.status, StatusCode::NOT_FOUND, "{}", answer.body);
    }
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn an_edit_that_cannot_be_replayed_is_refused_and_leaves_no_project() {
    let f = Fixture::new().await;
    let router = f.router();
    let (root, tool) = agent(&f, &router, "app").await;
    let (_, elsewhere) = agent(&f, &router, "app").await;
    let absent = RunId::new_v7();
    let edit = json!({"a": 1});

    for (body, status, field) in [
        (json!({"trace_id": root, "run_id": tool}), 400, "inputs"),
        (
            json!({"trace_id": root, "run_id": tool, "inputs": edit, "outputs": edit}),
            400,
            "inputs",
        ),
        (
            json!({"trace_id": root, "run_id": tool, "inputs": {}}),
            400,
            "inputs",
        ),
        (
            json!({"trace_id": root, "run_id": tool, "outputs": "sunny"}),
            400,
            "outputs",
        ),
        // Nothing runs after the root.
        (
            json!({"trace_id": root, "run_id": root, "outputs": edit}),
            400,
            "outputs",
        ),
        (
            json!({"trace_id": root, "run_id": absent, "outputs": edit}),
            404,
            "",
        ),
        // A run of another trace is no step of this one.
        (
            json!({"trace_id": root, "run_id": elsewhere, "outputs": edit}),
            404,
            "",
        ),
    ] {
        let answer = call(
            &router,
            &f.key,
            Method::POST,
            "/replays",
            Some(body.clone()),
        )
        .await;
        assert_eq!(answer.status.as_u16(), status, "{body}: {}", answer.body);
        if !field.is_empty() {
            assert_eq!(answer.body["error"]["details"]["field"], field, "{body}");
        }
    }
    let project =
        f.pg.meta
            .projects()
            .get_by_name(&f.scope, "app replays")
            .await
            .unwrap();
    assert!(project.is_none(), "a refused edit makes no project");

    // The root's inputs may change: the agent runs with another question.
    let body = json!({"trace_id": root, "run_id": root, "inputs": edit});
    let answer = call(&router, &f.key, Method::POST, "/replays", Some(body)).await;
    assert_eq!(answer.status, StatusCode::CREATED, "{}", answer.body);

    let answer = call(&router, &f.key, Method::GET, "/replays", None).await;
    assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{}", answer.body);
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_job_key_neither_reads_nor_writes_replays() {
    let f = Fixture::new().await;
    let router = f.router();
    let (root, tool) = agent(&f, &router, "app").await;
    let body = json!({"trace_id": root, "run_id": tool, "outputs": {"output": "rain"}});
    let created = call(
        &router,
        &f.key,
        Method::POST,
        "/replays",
        Some(body.clone()),
    )
    .await;
    let one = format!("/replays/{}", created.body["id"].as_str().unwrap());

    JobQueue::new(f.pg.meta.pool().clone(), QueueConfig::default())
        .enqueue(
            &f.scope,
            &[NewJob::new(JobKind::new("credential_check").unwrap(), "k")],
        )
        .await
        .unwrap();
    let token = f.pg.meta.worker_tokens().create("fleet").await.unwrap();
    let lease = json!({"worker_id": "w", "kinds": ["credential_check"], "wait_seconds": 0});
    let leased = call(
        &router,
        token.token.expose(),
        Method::POST,
        "/worker/jobs/lease",
        Some(lease),
    )
    .await;
    let job_key = leased.body["jobs"][0]["job_key"].as_str().unwrap();

    for (method, uri, body) in [
        (Method::POST, "/replays".to_owned(), Some(body)),
        (Method::GET, format!("/replays?trace_id={root}"), None),
        (Method::GET, one.clone(), None),
        (Method::DELETE, one.clone(), None),
    ] {
        let answer = call(&router, job_key, method.clone(), &uri, body).await;
        assert_eq!(answer.status, StatusCode::FORBIDDEN, "{method} {uri}");
    }
    let kept = call(&router, &f.key, Method::GET, &one, None).await;
    assert_eq!(kept.status, StatusCode::OK, "{}", kept.body);
    f.drop().await;
}
