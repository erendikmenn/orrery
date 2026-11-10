//! LLM-015: useful structured call logs without request/response secrets.
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::too_many_lines)]

mod support;

use std::sync::{Arc, Mutex};

use axum::http::{Method, StatusCode};
use axum::{Json, Router, routing::post};
use orrery_api::ApiConfig;
use orrery_core::job::{JobGrants, JobKind, LlmGrant};
use orrery_queue::{JobQueue, NewJob, QueueConfig};
use serde_json::{Value, json};
use support::{Fixture, request, send};
use tracing::instrument::WithSubscriber;

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_proxy_logs_counts_without_prompt_completion_or_keys() {
    let f = Fixture::new().await;
    let app = orrery_api::router(
        f.state(ApiConfig::default())
            .with_byok(support::local_byok()),
    );
    let provider = Router::new().route(
        "/chat/completions",
        post(|| async {
            Json(
                json!({"choices":[{"message":{"content":"private-completion-canary"}}],
            "usage":{"prompt_tokens":2,"completion_tokens":1}}),
            )
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider_url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, provider).await.unwrap();
    });
    let credential = send(
        &app,
        request(
            Method::POST,
            "/api/v1/provider-credentials",
            Some(&f.key),
            Some(&json!({
                "name":"log-control", "base_url":provider_url, "default_model":"test-model",
                "api_key":"fake-private-provider-canary"
            })),
        ),
    )
    .await;
    assert_eq!(credential.status, StatusCode::CREATED);
    let queue = JobQueue::new(f.pg.meta.pool().clone(), QueueConfig::default());
    let mut job = NewJob::new(JobKind::new("credential_check").unwrap(), "log-control");
    job.grants = JobGrants {
        llm: Some(LlmGrant {
            credential_id: credential.body["id"].as_str().unwrap().parse().unwrap(),
            model: "test-model".into(),
        }),
        ..JobGrants::default()
    };
    let id = queue.enqueue(&f.scope, &[job]).await.unwrap()[0].id;
    let token =
        f.pg.meta
            .worker_tokens()
            .create("log-control")
            .await
            .unwrap();
    let leased = send(&app, request(Method::POST, "/api/v1/worker/jobs/lease", Some(token.token.expose()), Some(&json!({
        "worker_id":"log-control", "kinds":["credential_check"], "max_jobs":1, "wait_seconds":0
    })))).await;
    assert_eq!(leased.status, StatusCode::OK);
    assert_eq!(leased.body["jobs"][0]["id"], id.to_string());
    let captured = Captured::default();
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || writer.clone())
        .finish();
    let mut call = request(
        Method::POST,
        "/api/v1/worker/llm/chat/completions",
        None,
        Some(&json!({
            "messages":[{"role":"user","content":"private-prompt-canary"}], "max_tokens":1
        })),
    );
    call.headers_mut().insert(
        "authorization",
        format!(
            "Bearer {}",
            leased.body["jobs"][0]["job_key"].as_str().unwrap()
        )
        .parse()
        .unwrap(),
    );
    let answer = send(&app, call).with_subscriber(subscriber).await;
    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(
        answer.body["choices"][0]["message"]["content"],
        "private-completion-canary"
    );
    let logs = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    let records = logs
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    let calls = records
        .iter()
        .filter(|row| row["fields"]["message"] == "LLM call proxied")
        .collect::<Vec<_>>();
    assert_eq!(calls.len(), 1);
    let fields = &calls[0]["fields"];
    assert_eq!(fields["job"], id.to_string());
    assert_eq!(fields["status"], 200);
    assert!(
        fields["latency_ms"]
            .as_str()
            .unwrap()
            .parse::<u128>()
            .is_ok()
    );
    assert_eq!(fields["prompt_tokens"], 2);
    assert_eq!(fields["completion_tokens"], 1);
    assert!(!logs.contains("private-prompt-canary"));
    assert!(!logs.contains("private-completion-canary"));
    assert!(!logs.contains("fake-private-provider-canary"));
    assert!(!logs.contains(token.token.expose()));
    assert!(!logs.contains(leased.body["jobs"][0]["job_key"].as_str().unwrap()));
    let stored = queue.get(&f.scope, id).await.unwrap().unwrap();
    assert_eq!(stored.usage.llm_calls, 1);
    assert_eq!(stored.usage.prompt_tokens, 2);
    assert_eq!(stored.usage.completion_tokens, 1);
    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
    f.drop().await;
}
