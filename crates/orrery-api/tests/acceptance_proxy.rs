//! B-2 provider response boundaries and credential/header separation.
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::too_many_lines)]

mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::Path;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse as _, Response};
use axum::routing::post;
use orrery_api::{ApiConfig, Byok};
use orrery_core::job::{JobGrants, JobKind, LlmGrant};
use orrery_llm::{EgressPolicy, LlmClient, LlmConfig, Roots, SystemResolver};
use orrery_queue::{JobQueue, NewJob, QueueConfig};
use serde_json::{Value, json};
use support::{Answer, Fixture, request, send};

const FAKE_SECRET: &str = "fake-acceptance-provider-key";
const LIMIT: usize = 256;

type Captured = Arc<Mutex<Vec<(String, HeaderMap, Value)>>>;

fn response_body(size: usize) -> String {
    let base = json!({"choices": [{"message": {"content": "ok"}}],
        "usage": {"prompt_tokens": 3, "completion_tokens": 2}, "padding": ""});
    let mut body = base.clone();
    body["padding"] = json!("x".repeat(size - base.to_string().len()));
    let encoded = body.to_string();
    assert_eq!(encoded.len(), size);
    encoded
}

/// Starts the provider on a free port and returns the port with its server.
async fn provider(captured: Captured) -> (u16, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    let app = Router::new().route(
        "/{case}/chat/completions",
        post(
            move |Path(case): Path<String>,
                  headers: HeaderMap,
                  axum::Json(body): axum::Json<Value>| {
                let captured = Arc::clone(&captured);
                async move {
                    captured.lock().unwrap().push((case.clone(), headers, body));
                    match case.as_str() {
                        "at-limit" | "destination" => {
                            (StatusCode::OK, response_body(LIMIT)).into_response()
                        }
                        "over-limit" => (StatusCode::OK, response_body(LIMIT + 1)).into_response(),
                        "redirect" => (
                            StatusCode::TEMPORARY_REDIRECT,
                            [(
                                "location",
                                format!("http://127.0.0.1:{port}/destination/chat/completions"),
                            )],
                            "fake-provider-error-body",
                        )
                            .into_response(),
                        "refused" => {
                            (StatusCode::UNAUTHORIZED, "fake-provider-error-body").into_response()
                        }
                        "broken" => (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "fake-provider-error-body",
                        )
                            .into_response(),
                        "slow-body" => {
                            let stream = futures_util::stream::once(async {
                                tokio::time::sleep(Duration::from_secs(2)).await;
                                Ok::<_, std::convert::Infallible>(response_body(LIMIT))
                            });
                            Response::new(Body::from_stream(stream))
                        }
                        _ => StatusCode::NOT_FOUND.into_response(),
                    }
                }
            },
        ),
    );
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (port, server)
}

fn router(f: &Fixture) -> Router {
    let policy = EgressPolicy::new(&["127.0.0.1".into()], true).unwrap();
    let client = LlmClient::with_resolver(
        policy.clone(),
        LlmConfig {
            timeout: Duration::from_millis(500),
            max_response_bytes: LIMIT,
            ..LlmConfig::default()
        },
        Arc::new(SystemResolver),
        Roots::Empty,
    )
    .unwrap();
    orrery_api::router(f.state(ApiConfig::default()).with_byok(Byok {
        keys: support::local_byok().keys,
        policy,
        client: Some(client),
    }))
}

async fn credential(f: &Fixture, app: &Router, port: u16, case: &str) -> String {
    let answer = send(
        app,
        request(
            Method::POST,
            "/api/v1/provider-credentials",
            Some(&f.key),
            Some(&json!({
                "name": case, "base_url": format!("http://127.0.0.1:{port}/{case}"),
                "default_model": "test-model", "api_key": FAKE_SECRET,
                "extra_headers": {"X-Title": "acceptance-provider"}
            })),
        ),
    )
    .await;
    assert_eq!(answer.status, StatusCode::CREATED);
    assert_eq!(answer.body["name"], case);
    answer.body["id"].as_str().unwrap().to_owned()
}

async fn leased_key(f: &Fixture, app: &Router, credential: &str, case: &str) -> Value {
    let queue = JobQueue::new(f.pg.meta.pool().clone(), QueueConfig::default());
    let mut job = NewJob::new(JobKind::new("credential_check").unwrap(), case);
    job.grants = JobGrants {
        llm: Some(LlmGrant {
            credential_id: credential.parse().unwrap(),
            model: "test-model".into(),
        }),
        ..JobGrants::default()
    };
    queue.enqueue(&f.scope, &[job]).await.unwrap();
    let token = f.pg.meta.worker_tokens().create(case).await.unwrap();
    let answer = send(app, request(Method::POST, "/api/v1/worker/jobs/lease", Some(token.token.expose()), Some(&json!({
        "worker_id": "acceptance", "kinds": ["credential_check"], "max_jobs": 1, "wait_seconds": 0,
    })))).await;
    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(answer.body["jobs"].as_array().unwrap().len(), 1);
    assert_eq!(answer.body["jobs"][0]["status"], "leased");
    answer.body["jobs"][0].clone()
}

async fn proxy(app: &Router, key: &str, body: &Value) -> Answer {
    let mut call = request(
        Method::POST,
        "/api/v1/worker/llm/chat/completions",
        Some(key),
        Some(body),
    );
    call.headers_mut()
        .insert("authorization", format!("Bearer {key}").parse().unwrap());
    call.headers_mut()
        .insert("x-private-canary", "must-not-forward".parse().unwrap());
    send(app, call).await
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_proxy_size_status_and_body_timeout_boundaries() {
    let f = Fixture::new().await;
    let app = router(&f);
    let captured = Captured::default();
    let (port, server) = provider(Arc::clone(&captured)).await;
    let message = json!({"messages": [{"role": "user", "content": "tiny"}], "max_tokens": 1});
    for (case, expected, provider_status) in [
        ("at-limit", StatusCode::OK, None),
        ("over-limit", StatusCode::BAD_GATEWAY, None),
        ("redirect", StatusCode::BAD_GATEWAY, Some(307)),
        ("refused", StatusCode::UNPROCESSABLE_ENTITY, Some(401)),
        ("broken", StatusCode::BAD_GATEWAY, Some(500)),
        ("slow-body", StatusCode::GATEWAY_TIMEOUT, None),
    ] {
        let id = credential(&f, &app, port, case).await;
        let job = leased_key(&f, &app, &id, case).await;
        let answer = proxy(&app, job["job_key"].as_str().unwrap(), &message).await;
        assert_eq!(answer.status, expected, "case {case}");
        if expected == StatusCode::OK {
            assert_eq!(answer.bytes, response_body(LIMIT).as_bytes());
            assert_eq!(answer.headers["cache-control"], "no-store");
            let queue = JobQueue::new(f.pg.meta.pool().clone(), QueueConfig::default());
            let stored = queue
                .get(&f.scope, job["id"].as_str().unwrap().parse().unwrap())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                (
                    stored.usage.prompt_tokens,
                    stored.usage.completion_tokens,
                    stored.usage.llm_calls
                ),
                (3, 2, 1)
            );
        } else {
            assert!(answer.body["error"]["message"].is_string());
            assert!(!answer.body.to_string().contains("fake-provider-error-body"));
            assert!(!answer.body.to_string().contains(FAKE_SECRET));
            if let Some(status) = provider_status {
                assert_eq!(answer.body["error"]["details"]["provider_status"], status);
            }
        }
    }
    assert_eq!(captured.lock().unwrap().len(), 6);
    assert!(
        !captured
            .lock()
            .unwrap()
            .iter()
            .any(|(case, _, _)| case == "destination")
    );
    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_proxy_forwards_body_but_substitutes_provider_auth() {
    let f = Fixture::new().await;
    let app = router(&f);
    let captured = Captured::default();
    let (port, server) = provider(Arc::clone(&captured)).await;
    let id = credential(&f, &app, port, "at-limit").await;
    let job = leased_key(&f, &app, &id, "forward").await;
    let body = json!({"model": "test-model", "messages": [{"role": "user", "content": "tiny"}],
        "stream": false, "temperature": 0.25, "max_tokens": 1, "custom": {"nested": [1, "x"]}});
    let answer = proxy(&app, job["job_key"].as_str().unwrap(), &body).await;
    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(answer.bytes, response_body(LIMIT).as_bytes());
    {
        let requests = captured.lock().unwrap();
        assert_eq!(requests.len(), 1);
        let (_, headers, received) = &requests[0];
        assert_eq!(*received, body);
        assert!(headers["authorization"] == format!("Bearer {FAKE_SECRET}"));
        assert_eq!(headers["x-title"], "acceptance-provider");
        assert!(!headers.contains_key("x-api-key"));
        assert!(!headers.contains_key("x-private-canary"));
        assert!(
            !headers
                .values()
                .any(|v| v.as_bytes() == job["job_key"].as_str().unwrap().as_bytes())
        );
    }
    // The same allowed destination succeeds through the connection-test path.
    let checked = send(
        &app,
        request(
            Method::POST,
            &format!("/api/v1/provider-credentials/{id}/test"),
            Some(&f.key),
            Some(&json!({"max_tokens": 1})),
        ),
    )
    .await;
    assert_eq!(checked.status, StatusCode::OK);
    assert_eq!(checked.body["ok"], true);
    assert_eq!(checked.body["provider_status"], 200);
    assert_eq!(checked.body["model"], "test-model");
    assert_eq!(checked.body["error"], Value::Null);
    assert_eq!(captured.lock().unwrap().len(), 2);
    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
    f.drop().await;
}
