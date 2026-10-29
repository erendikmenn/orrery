//! Milestone 2b routes must hide foreign resources and leave their state intact.
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::too_many_lines)]
mod support;

use axum::{
    Router,
    http::{Method, StatusCode},
};
use orrery_core::{ids::RunId, job::JobKind};
use orrery_queue::{JobQueue, NewJob, QueueConfig};
use serde_json::{Value, json};
use support::{Fixture, ago, request, root_run, send};

async fn owner(
    f: &Fixture,
    router: &Router,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> Value {
    let response = send(router, request(method, path, Some(&f.key), body.as_ref())).await;
    assert!(
        response.status.is_success(),
        "owner setup/read {path}: {} {}",
        response.status,
        response.body
    );
    response.body
}

async fn snapshot(f: &Fixture, router: &Router, paths: &[String]) -> Vec<Value> {
    let mut values = Vec::new();
    for path in paths {
        let mut value = owner(f, router, Method::GET, path, None).await;
        // This elapsed-time gauge changes on every read without a database write.
        if path.ends_with("/stats") {
            value.as_object_mut().unwrap().remove("watermark_lag_ms");
        }
        values.push(value);
    }
    values
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn milestone_routes_hide_foreign_ids_and_do_not_mutate_the_owner() {
    let f = Fixture::new().await;
    let router = orrery_api::router(
        f.state(orrery_api::ApiConfig::default())
            .with_byok(support::local_byok()),
    );
    let foreign =
        f.pg.meta
            .workspaces()
            .create(f.organization, "foreign-caller")
            .await
            .unwrap();
    #[allow(clippy::disallowed_methods)]
    let foreign_scope = foreign.scope();
    let foreign_key =
        f.pg.meta
            .api_keys()
            .create(&foreign_scope, "matrix", None)
            .await
            .unwrap();

    // Count provider calls too: a foreign test must not use the credential,
    // even if the HTTP response ultimately hides the resource.
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let observed = calls.clone();
    let provider = Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(move || {
            observed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async { axum::Json(json!({"choices":[{"message":{"content":"OK"}}]})) }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let provider_task = tokio::spawn(async move { axum::serve(listener, provider).await.unwrap() });
    let run = RunId::new_v7();
    f.ingest_batch(
        &router,
        &json!({"post":[root_run(run, ago(60), "owner", "agent", "chain")]}),
    )
    .await;
    let run_path = format!("/api/v1/runs/{run}");
    let run_value = owner(&f, &router, Method::GET, &run_path, None).await;
    let project = run_value["project_id"].clone();
    let credential = owner(&f, &router, Method::POST, "/api/v1/provider-credentials", Some(json!({
        "name":"owner-provider", "api_key":"fake-isolation-test-only", "base_url":format!("http://{address}/v1"), "default_model":"fake"
    }))).await["id"].as_str().unwrap().to_owned();
    let definition = json!({"name":"owner-evaluator", "kind":"code", "feedback_keys":["quality"],
        "config":{"source":"def evaluate(run, example): return {'score': 1}"}});
    let evaluator = owner(
        &f,
        &router,
        Method::POST,
        "/api/v1/evaluators",
        Some(definition.clone()),
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let rule_definition = json!({"name":"owner-rule", "evaluator_id":evaluator, "target_kind":"project", "project_id":project});
    let rule = owner(
        &f,
        &router,
        Method::POST,
        "/api/v1/evaluator-rules",
        Some(rule_definition.clone()),
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let dataset = owner(
        &f,
        &router,
        Method::POST,
        "/api/v1/datasets",
        Some(json!({"name":"owner-data"})),
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let queue = JobQueue::new(f.pg.meta.pool().clone(), QueueConfig::default());
    let job = queue
        .enqueue(
            &f.scope,
            &[NewJob::new(
                JobKind::new(JobKind::CREDENTIAL_CHECK).unwrap(),
                "isolation",
            )],
        )
        .await
        .unwrap()[0]
        .id;
    let annotation = owner(
        &f,
        &router,
        Method::POST,
        "/api/v1/annotation-queues",
        Some(json!({"name":"owner-queue"})),
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let item = owner(
        &f,
        &router,
        Method::POST,
        &format!("/api/v1/annotation-queues/{annotation}/items"),
        Some(json!({"run_ids":[run]})),
    )
    .await["items"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    owner(&f, &router, Method::POST, "/langsmith/feedback-configs", Some(json!({"feedback_key":"private-quality", "feedback_config":{"type":"continuous","min":0,"max":1}}))).await;
    let experiment =
        f.pg.meta
            .projects()
            .create(
                &f.scope,
                orrery_meta::NewProject {
                    experiment: Some(orrery_meta::ExperimentDataset {
                        dataset_id: dataset.parse().unwrap(),
                        version: None,
                    }),
                    ..orrery_meta::NewProject::named("owner-experiment")
                },
            )
            .await
            .unwrap()
            .id;

    let reads = vec![
        format!("/api/v1/provider-credentials/{credential}"),
        format!("/api/v1/evaluators/{evaluator}"),
        format!("/api/v1/evaluators/{evaluator}/revisions/1"),
        format!("/api/v1/evaluator-rules/{rule}"),
        format!("/api/v1/evaluator-rules/{rule}/stats"),
        format!("/api/v1/jobs/{job}"),
        format!("/api/v1/experiments/{experiment}"),
        format!("/api/v1/annotation-queues/{annotation}"),
        format!("/api/v1/annotation-queues/{annotation}/items"),
        format!("/langsmith/annotation-queues/{annotation}"),
        format!("/langsmith/annotation-queues/{annotation}/size"),
        format!("/langsmith/annotation-queues/{annotation}/runs"),
        format!("/langsmith/annotation-queues/{annotation}/run/0"),
    ];
    let lists = [
        "/api/v1/provider-credentials",
        "/api/v1/evaluators",
        "/api/v1/evaluator-rules",
        "/api/v1/jobs",
        "/api/v1/annotation-queues",
        "/api/v1/experiments",
        "/langsmith/annotation-queues",
        "/langsmith/feedback-configs",
    ];
    let mut cases: Vec<(Method, String, Option<Value>)> = reads
        .iter()
        .map(|path| (Method::GET, path.clone(), None))
        .collect();
    for path in [
        format!("/api/v1/provider-credentials/{credential}"),
        format!("/api/v1/evaluators/{evaluator}"),
        format!("/api/v1/evaluator-rules/{rule}"),
        format!("/api/v1/annotation-queues/{annotation}"),
        format!("/api/v1/annotation-queues/{annotation}/items/{item}"),
        format!("/langsmith/annotation-queues/{annotation}"),
        format!("/langsmith/annotation-queues/{annotation}/runs/{item}"),
        "/langsmith/feedback-configs?feedback_key=private-quality".into(),
    ] {
        cases.push((Method::DELETE, path, None));
    }
    for action in ["cancel", "retry"] {
        cases.push((Method::POST, format!("/api/v1/jobs/{job}/{action}"), None));
        cases.push((
            Method::POST,
            format!("/api/v1/experiments/{experiment}/{action}"),
            None,
        ));
    }
    for through_worker in [false, true] {
        cases.push((
            Method::POST,
            format!("/api/v1/provider-credentials/{credential}/test"),
            Some(json!({"through_worker":through_worker})),
        ));
    }
    cases.extend([
        (Method::PATCH, format!("/api/v1/provider-credentials/{credential}"), Some(json!({"name":"changed"}))),
        (Method::PUT, format!("/api/v1/evaluators/{evaluator}"), Some(definition.clone())),
        (Method::POST, "/api/v1/evaluators/test".into(), Some(json!({"evaluator_id":evaluator,"run_id":run,"wait_seconds":0}))),
        (Method::POST, "/api/v1/evaluators/test".into(), Some(json!({"evaluator":definition,"run_id":run,"wait_seconds":0}))),
        (Method::PUT, format!("/api/v1/evaluator-rules/{rule}"), Some(rule_definition.clone())),
        (Method::POST, "/api/v1/evaluator-rules".into(), Some(rule_definition)),
        (Method::POST, format!("/api/v1/evaluator-rules/{rule}/backfill"), Some(json!({"start_time":ago(120),"end_time":ago(0)}))),
        (Method::POST, "/api/v1/experiments".into(), Some(json!({"dataset_id":dataset,"target":{"kind":"chat_completion", "provider_credential_id":credential,"model":"fake","messages":[{"role":"user","content":"hi"}]}}))),
        (Method::POST, "/api/v1/experiments/compare".into(), Some(json!({"experiment_ids":[experiment]}))),
        (Method::PUT, format!("/api/v1/annotation-queues/{annotation}"), Some(json!({"name":"changed"}))),
        (Method::POST, format!("/api/v1/annotation-queues/{annotation}/items"), Some(json!({"run_ids":[run]}))),
        (Method::POST, format!("/api/v1/annotation-queues/{annotation}/items/next"), Some(json!({}))),
        (Method::POST, format!("/api/v1/annotation-queues/{annotation}/items/{item}/submit"), Some(json!({"status":"skipped"}))),
        (Method::PATCH, format!("/langsmith/annotation-queues/{annotation}"), Some(json!({"name":"changed"}))),
        (Method::POST, format!("/langsmith/annotation-queues/{annotation}/runs"), Some(json!([run]))),
        (Method::POST, format!("/langsmith/annotation-queues/{annotation}/runs/by-key"), Some(json!([{"run_id":run,"session_id":project,"start_time":run_value["start_time"]}]))),
        (Method::PATCH, "/langsmith/feedback-configs".into(), Some(json!({"feedback_key":"private-quality","is_lower_score_better":true}))),
    ]);
    let mut snapshots = reads;
    snapshots.extend(lists.iter().map(|path| (*path).to_owned()));
    snapshots.push(run_path);
    let before = snapshot(&f, &router, &snapshots).await;
    let mut failures = Vec::new();
    for (method, path, body) in &cases {
        let answer = send(
            &router,
            request(
                method.clone(),
                path,
                Some(foreign_key.key.expose()),
                body.as_ref(),
            ),
        )
        .await;
        if answer.status != StatusCode::NOT_FOUND {
            failures.push(format!(
                "{method} {path}: expected 404, got {}",
                answer.status
            ));
        }
    }
    for path in lists {
        let answer = send(
            &router,
            request(Method::GET, path, Some(foreign_key.key.expose()), None),
        )
        .await;
        let empty = answer
            .body
            .as_array()
            .or_else(|| answer.body["items"].as_array())
            .is_some_and(Vec::is_empty);
        if answer.status != StatusCode::OK || !empty {
            failures.push(format!("GET {path}: expected an empty 200 page"));
        }
    }
    let after = snapshot(&f, &router, &snapshots).await;
    provider_task.abort();
    let _ = provider_task.await;
    f.drop().await;
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert_eq!(
        before, after,
        "foreign requests changed owner-visible state"
    );
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(cases.len(), 44, "keep the generated route matrix complete");
}
