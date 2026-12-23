//! Provider credentials and the LLM proxy against real ClickHouse and
//! Postgres and a local fake provider (ADR 0013): secrets are write-only,
//! a leased job's key calls only its credential and model, provider
//! errors come back as retryable or not, the rate-limit buckets are
//! settled with the provider's usage, and the key appears in no response,
//! log line, metric, job or archive file.

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::too_many_lines
)]

mod support;

use std::io::Write as _;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::IntoResponse;
use axum::routing::post;
use orrery_api::{ApiConfig, Byok};
use orrery_core::crypto::{LocalKeyWrapper, MasterKey};
use orrery_core::job::{JobGrants, JobKind};
use orrery_llm::{EgressPolicy, LlmClient, LlmConfig};
use orrery_queue::{JobQueue, NewJob, QueueConfig};
use serde_json::{Value, json};
use support::{Answer, Fixture, request, send};

/// The provider secret of these tests; it must never come back.
const KEY: &str = "sk-or-v1-FAKEKEY-must-never-appear-4f1c2a";

/// What the fake provider saw: the authorization of each call.
#[derive(Clone, Default)]
struct Seen(Arc<Mutex<Vec<String>>>);

/// A fake OpenAI-compatible provider: `/ok` answers with usage, the
/// others with errors or late.
async fn provider(seen: Seen) -> SocketAddr {
    let ok = move |headers: HeaderMap| {
        let seen = seen.clone();
        async move {
            seen.0
                .lock()
                .unwrap()
                .push(headers["authorization"].to_str().unwrap().to_owned());
            (
                [("content-type", "application/json")],
                r#"{"id": "c1", "choices": [{"message": {"role": "assistant", "content": "OK"}}], "usage": {"prompt_tokens": 12, "completion_tokens": 2}}"#,
            )
        }
    };
    let status = |code: StatusCode, retry: Option<&'static str>| {
        move || async move {
            let mut response = (code, format!(r#"{{"error": "echo {KEY}"}}"#)).into_response();
            if let Some(retry) = retry {
                response
                    .headers_mut()
                    .insert("retry-after", retry.parse().unwrap());
            }
            response
        }
    };
    let app = Router::new()
        .route("/ok/chat/completions", post(ok))
        .route(
            "/limited/chat/completions",
            post(status(StatusCode::TOO_MANY_REQUESTS, Some("9"))),
        )
        .route(
            "/broken/chat/completions",
            post(status(StatusCode::BAD_GATEWAY, None)),
        )
        .route(
            "/refused/chat/completions",
            post(status(StatusCode::UNAUTHORIZED, None)),
        )
        .route(
            "/slow/chat/completions",
            post(|| async {
                tokio::time::sleep(Duration::from_secs(5)).await;
                "late"
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    addr
}

fn byok(with_keys: bool) -> Byok {
    let policy = EgressPolicy::new(&["127.0.0.1".to_owned()], true).unwrap();
    // The fake provider speaks plain http: no roots needed.
    let client = LlmClient::with_resolver(
        policy.clone(),
        LlmConfig {
            timeout: Duration::from_millis(800),
            ..LlmConfig::default()
        },
        Arc::new(orrery_llm::SystemResolver),
        orrery_llm::Roots::Empty,
    )
    .unwrap();
    Byok {
        keys: with_keys.then(|| {
            Arc::new(LocalKeyWrapper::new(
                MasterKey::new(&[9; 32]).unwrap(),
                Vec::new(),
            )) as Arc<dyn orrery_core::crypto::KeyWrapper>
        }),
        policy,
        client: Some(client),
    }
}

fn app(f: &Fixture, with_keys: bool) -> Router {
    orrery_api::router(f.state(ApiConfig::default()).with_byok(byok(with_keys)))
}

async fn call(
    router: &Router,
    method: Method,
    uri: &str,
    key: &str,
    body: Option<Value>,
) -> Answer {
    send(router, request(method, uri, Some(key), body.as_ref())).await
}

/// Stores a credential for the fake provider's `path`.
async fn credential(
    f: &Fixture,
    router: &Router,
    addr: SocketAddr,
    path: &str,
    rpm: Option<u32>,
) -> Value {
    let answer = call(
        router,
        Method::POST,
        "/api/v1/provider-credentials",
        &f.key,
        Some(json!({
            "name": format!("fake-{path}-{}", uuid::Uuid::now_v7().simple()),
            "base_url": format!("http://{addr}/{path}"),
            "default_model": "fake/model",
            "extra_headers": {"X-Title": "orrery tests"},
            "requests_per_minute": rpm,
            "tokens_per_minute": 1_000,
            "api_key": KEY,
        })),
    )
    .await;
    assert_eq!(answer.status, StatusCode::CREATED, "{}", answer.body);
    answer.body
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn credentials_are_write_only_and_checked() {
    let f = Fixture::new().await;
    let seen = Seen::default();
    let addr = provider(seen.clone()).await;
    let router = app(&f, true);
    let stored = credential(&f, &router, addr, "ok", Some(60)).await;
    assert!(stored.get("api_key").is_none());
    assert!(!stored.to_string().contains(KEY));
    assert_eq!(stored["extra_headers"]["X-Title"], "orrery tests");
    let id = stored["id"].as_str().unwrap().to_owned();

    let listed = call(
        &router,
        Method::GET,
        "/api/v1/provider-credentials",
        &f.key,
        None,
    )
    .await;
    assert_eq!(listed.body["items"].as_array().unwrap().len(), 1);
    assert!(!listed.body.to_string().contains(KEY));
    let read = call(
        &router,
        Method::GET,
        &format!("/api/v1/provider-credentials/{id}"),
        &f.key,
        None,
    )
    .await;
    assert_eq!(read.body["id"], stored["id"]);

    // Base URLs and headers the policy refuses.
    for (field, value) in [
        ("base_url", json!("http://example.com/v1")),
        ("base_url", json!("https://user:pw@example.com/v1")),
        ("base_url", json!("https://example.com/v1?x=1")),
        ("extra_headers", json!({"Authorization": "Bearer other"})),
        ("extra_headers", json!({"X-Forwarded-For": "1.2.3.4"})),
        ("api_key", json!("")),
    ] {
        let mut body = json!({"name": "bad", "base_url": "https://example.com/v1", "api_key": "k"});
        body[field] = value;
        let answer = call(
            &router,
            Method::POST,
            "/api/v1/provider-credentials",
            &f.key,
            Some(body),
        )
        .await;
        assert_eq!(
            answer.status,
            StatusCode::BAD_REQUEST,
            "{field}: {}",
            answer.body
        );
        assert_eq!(answer.body["error"]["details"]["field"], field);
    }
    // Names are unique; secrets rotate.
    let mut duplicate =
        json!({"name": stored["name"], "base_url": "https://example.com/v1", "api_key": "k"});
    let answer = call(
        &router,
        Method::POST,
        "/api/v1/provider-credentials",
        &f.key,
        Some(duplicate.clone()),
    )
    .await;
    assert_eq!(answer.status, StatusCode::CONFLICT);
    let rotated = send(&router, {
        let mut r = request(
            Method::PATCH,
            &format!("/api/v1/provider-credentials/{id}"),
            Some(&f.key),
            Some(&json!({"api_key": "sk-rotated", "default_model": null})),
        );
        r.headers_mut().insert(
            "content-type",
            "application/merge-patch+json".parse().unwrap(),
        );
        r
    })
    .await;
    assert_eq!(rotated.status, StatusCode::OK, "{}", rotated.body);
    assert_eq!(rotated.body["default_model"], Value::Null);
    // Null clears only nullable fields, and a refused patch changes nothing.
    for field in ["name", "base_url", "extra_headers", "api_key"] {
        let mut body = json!({"default_model": "must-not-apply"});
        body[field] = Value::Null;
        let refused = call(
            &router,
            Method::PATCH,
            &format!("/api/v1/provider-credentials/{id}"),
            &f.key,
            Some(body),
        )
        .await;
        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{field}");
    }
    // The direct test calls with the rotated secret.
    let tested = call(
        &router,
        Method::POST,
        &format!("/api/v1/provider-credentials/{id}/test"),
        &f.key,
        Some(json!({"model": "fake/model"})),
    )
    .await;
    assert_eq!(tested.status, StatusCode::OK, "{}", tested.body);
    assert_eq!(tested.body["ok"], true);
    assert_eq!(seen.0.lock().unwrap().last().unwrap(), "Bearer sk-rotated");
    // Without a model and a default one, a test says so.
    let answer = call(
        &router,
        Method::POST,
        &format!("/api/v1/provider-credentials/{id}/test"),
        &f.key,
        None,
    )
    .await;
    assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{}", answer.body);

    // Without a master key, credentials are refused.
    let keyless = app(&f, false);
    duplicate["name"] = json!("other");
    let answer = call(
        &keyless,
        Method::POST,
        "/api/v1/provider-credentials",
        &f.key,
        Some(duplicate),
    )
    .await;
    assert_eq!(answer.status, StatusCode::SERVICE_UNAVAILABLE);

    let gone = call(
        &router,
        Method::DELETE,
        &format!("/api/v1/provider-credentials/{id}"),
        &f.key,
        None,
    )
    .await;
    assert_eq!(gone.status, StatusCode::NO_CONTENT);
    let gone = call(
        &router,
        Method::DELETE,
        &format!("/api/v1/provider-credentials/{id}"),
        &f.key,
        None,
    )
    .await;
    assert_eq!(gone.status, StatusCode::NOT_FOUND);
    f.drop().await;
}

/// A merge patch of a credential.
async fn patch(router: &Router, f: &Fixture, id: &str, body: &Value) -> Answer {
    send(router, {
        let mut r = request(
            Method::PATCH,
            &format!("/api/v1/provider-credentials/{id}"),
            Some(&f.key),
            Some(body),
        );
        r.headers_mut().insert(
            "content-type",
            "application/merge-patch+json".parse().unwrap(),
        );
        r
    })
    .await
}

/// CWE-522 (red-team RT-01): a stored secret goes only to the origin it was
/// entered for. Moving the base URL to another origin without the secret is
/// refused and changes nothing, so a key of the workspace cannot send the
/// stored secret to a server of its own; a path on the same origin moves
/// freely, and another origin with the secret again is a rotation.
#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_base_url_on_another_origin_needs_the_secret_again() {
    let f = Fixture::new().await;
    let (home_seen, away_seen) = (Seen::default(), Seen::default());
    let home = provider(home_seen.clone()).await;
    let away = provider(away_seen.clone()).await;
    let router = app(&f, true);
    let stored = credential(&f, &router, home, "ok", None).await;
    let id = stored["id"].as_str().unwrap().to_owned();
    let test = |router: Router, id: String, key: String| async move {
        call(
            &router,
            Method::POST,
            &format!("/api/v1/provider-credentials/{id}/test"),
            &key,
            None,
        )
        .await
    };

    let moved = json!({"base_url": format!("http://{away}/ok"), "name": "renamed"});
    let refused = patch(&router, &f, &id, &moved).await;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
    assert_eq!(refused.body["error"]["details"]["field"], "api_key");
    let read = call(
        &router,
        Method::GET,
        &format!("/api/v1/provider-credentials/{id}"),
        &f.key,
        None,
    )
    .await;
    assert_eq!(read.body["base_url"], format!("http://{home}/ok"));
    assert_eq!(read.body["name"], stored["name"]);
    let tested = test(router.clone(), id.clone(), f.key.clone()).await;
    assert_eq!(tested.body["ok"], true, "{}", tested.body);
    assert!(away_seen.0.lock().unwrap().is_empty());
    assert_eq!(
        home_seen.0.lock().unwrap().last().unwrap(),
        &format!("Bearer {KEY}")
    );

    // Another path of the same origin keeps the secret.
    let same = patch(
        &router,
        &f,
        &id,
        &json!({"base_url": format!("http://{home}/ok/")}),
    )
    .await;
    assert_eq!(same.status, StatusCode::OK, "{}", same.body);

    // Another origin with the secret again is a rotation.
    let rotated = patch(
        &router,
        &f,
        &id,
        &json!({"base_url": format!("http://{away}/ok"), "api_key": "sk-moved"}),
    )
    .await;
    assert_eq!(rotated.status, StatusCode::OK, "{}", rotated.body);
    let tested = test(router.clone(), id.clone(), f.key.clone()).await;
    assert_eq!(tested.body["ok"], true, "{}", tested.body);
    assert_eq!(*away_seen.0.lock().unwrap(), ["Bearer sk-moved"]);
    f.drop().await;
}

/// Leases every queued job with a fresh worker token; returns the jobs.
async fn lease_all(f: &Fixture, router: &Router) -> (String, Vec<Value>) {
    let token = f.pg.meta.worker_tokens().create("tests").await.unwrap();
    let token = token.token.expose().clone();
    let answer = call(
        router,
        Method::POST,
        "/api/v1/worker/jobs/lease",
        &token,
        Some(
            json!({"worker_id": "w", "kinds": ["credential_check", "evaluate_run"],
                    "max_jobs": 32, "wait_seconds": 0}),
        ),
    )
    .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    (token, answer.body["jobs"].as_array().unwrap().clone())
}

async fn proxy(router: &Router, key: &str, body: Value) -> Answer {
    send(router, {
        let mut r = request(
            Method::POST,
            "/api/v1/worker/llm/chat/completions",
            None,
            Some(&body),
        );
        r.headers_mut()
            .insert("authorization", format!("Bearer {key}").parse().unwrap());
        r
    })
    .await
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "needs containers: just test-integration"]
async fn the_proxy_calls_only_the_jobs_credential_and_never_leaks_the_key() {
    // Every log line of this test binary, at every level, is captured here.
    // A global subscriber, not a scoped one: with a single scoped dispatcher,
    // a parallel test reaching the proxy's log call first caches "never" for
    // that callsite, and this test would then see no line at all.
    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Captured {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let captured = Captured::default();
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || writer.clone())
        .finish();
    tracing::subscriber::set_global_default(subscriber).unwrap();

    let f = Fixture::new().await;
    let seen = Seen::default();
    let addr = provider(seen.clone()).await;
    let router = app(&f, true);
    let ok = credential(&f, &router, addr, "ok", Some(600)).await;
    let id = ok["id"].as_str().unwrap();

    // A check through a worker: a job whose key may call the credential.
    let queued = call(
        &router,
        Method::POST,
        &format!("/api/v1/provider-credentials/{id}/test"),
        &f.key,
        Some(json!({"model": "fake/model", "through_worker": true, "max_tokens": 400})),
    )
    .await;
    assert_eq!(queued.status, StatusCode::ACCEPTED, "{}", queued.body);
    assert_eq!(queued.body["kind"], "credential_check");
    assert_eq!(queued.body["priority"], "interactive");
    // And a job without an LLM grant.
    let queue = JobQueue::new(f.pg.meta.pool().clone(), QueueConfig::default());
    queue
        .enqueue(
            &f.scope,
            &[NewJob::new(JobKind::new("evaluate_run").unwrap(), "no-llm")],
        )
        .await
        .unwrap();
    let (token, jobs) = lease_all(&f, &router).await;
    let job = |kind: &str| jobs.iter().find(|j| j["kind"] == kind).unwrap().clone();
    let check = job("credential_check");
    let key = check["job_key"].as_str().unwrap().to_owned();
    let no_llm = job("evaluate_run")["job_key"].as_str().unwrap().to_owned();
    let message = json!({"messages": [{"role": "user", "content": "Reply with the word OK."}],
                         "max_tokens": 400});
    let tokens = format!("cred:{id}:model:fake/model:tokens");

    // The job's own model, by default.
    let answer = proxy(&router, &key, message.clone()).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert_eq!(answer.body["choices"][0]["message"]["content"], "OK");
    assert_eq!(
        seen.0.lock().unwrap().last().unwrap(),
        &format!("Bearer {KEY}")
    );
    // 14 tokens used of 432 reserved: the bucket holds about 986.
    let level = queue.bucket_level(&tokens).await.unwrap();
    assert!((986.0..1_000.0).contains(&level), "{level}");
    let stored = queue
        .get(&f.scope, check["id"].as_str().unwrap().parse().unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.usage.prompt_tokens, 12);
    assert_eq!(stored.usage.completion_tokens, 2);
    assert_eq!(stored.usage.llm_calls, 1);

    // What the key may not do.
    let mut other_model = message.clone();
    other_model["model"] = json!("other/model");
    let mut streaming = message.clone();
    streaming["stream"] = json!(true);
    for (credential, body, status) in [
        (key.as_str(), other_model, StatusCode::FORBIDDEN),
        (key.as_str(), streaming, StatusCode::BAD_REQUEST),
        (no_llm.as_str(), message.clone(), StatusCode::FORBIDDEN),
        (f.key.as_str(), message.clone(), StatusCode::FORBIDDEN),
        (token.as_str(), message.clone(), StatusCode::UNAUTHORIZED),
    ] {
        let answer = proxy(&router, credential, body).await;
        assert_eq!(answer.status, status, "{}", answer.body);
    }

    // Provider failures: retryable or not, never echoing the provider.
    for (path, status, retry_after) in [
        ("limited", StatusCode::TOO_MANY_REQUESTS, Some("9")),
        ("broken", StatusCode::BAD_GATEWAY, None),
        ("refused", StatusCode::UNPROCESSABLE_ENTITY, None),
        ("slow", StatusCode::GATEWAY_TIMEOUT, None),
    ] {
        let failing = credential(&f, &router, addr, path, None).await;
        let mut job = NewJob::new(
            JobKind::new("evaluate_run").unwrap(),
            format!("fail-{path}"),
        );
        job.grants = JobGrants {
            llm: Some(orrery_core::job::LlmGrant {
                credential_id: failing["id"].as_str().unwrap().parse().unwrap(),
                model: "fake/model".to_owned(),
            }),
            ..JobGrants::default()
        };
        queue.enqueue(&f.scope, &[job]).await.unwrap();
        let (_, leased) = lease_all(&f, &router).await;
        let failing_key = leased[0]["job_key"].as_str().unwrap();
        let answer = proxy(&router, failing_key, message.clone()).await;
        assert_eq!(answer.status, status, "{path}: {}", answer.body);
        if let Some(retry_after) = retry_after {
            assert_eq!(answer.headers["retry-after"], retry_after);
        }
        assert!(!answer.body.to_string().contains("echo"), "{}", answer.body);
    }

    // The key stays within its grants: it may not make a person's own call.
    let calls = seen.0.lock().unwrap().len();
    let refused = call(
        &router,
        Method::POST,
        &format!("/api/v1/provider-credentials/{id}/chat"),
        &key,
        Some(message.clone()),
    )
    .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    assert_eq!(seen.0.lock().unwrap().len(), calls);

    // The key ends with its lease.
    let done = call(
        &router,
        Method::POST,
        &format!(
            "/api/v1/worker/jobs/{}/complete",
            check["id"].as_str().unwrap()
        ),
        &token,
        Some(json!({"worker_id": "w", "attempt": 1,
                    "result": {"ok": true, "model": "fake/model", "latency_ms": 1.0}})),
    )
    .await;
    assert_eq!(done.status, StatusCode::OK, "{}", done.body);
    assert_eq!(
        proxy(&router, &key, message).await.status,
        StatusCode::UNAUTHORIZED
    );

    // Ingest awaits the archive's group commit, so the secrecy assertion
    // below must inspect a flushed segment, not an empty directory.
    f.ingest_batch(
        &router,
        &json!({"post": [support::root_run(
            orrery_core::ids::RunId::new_v7(), support::ago(5),
            "archive-secrecy", "archive-proof", "chain"
        )]}),
    )
    .await;

    // A person's own call keeps the same secrets, and its messages too.
    let id = ok["id"].as_str().unwrap();
    let asked = call(
        &router,
        Method::POST,
        &format!("/api/v1/provider-credentials/{id}/chat"),
        &f.key,
        Some(json!({"messages": [{"role": "user", "content": "PRIVATE-QUESTION"}]})),
    )
    .await;
    assert_eq!(asked.body["ok"], true, "{}", asked.body);

    // The key is nowhere: not in log lines, metrics, jobs or files.
    let logs = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    assert!(logs.contains("LLM call proxied"), "nothing was logged");
    assert!(!logs.contains(KEY), "the key was logged");
    assert!(logs.contains("a chat completion was asked for"));
    assert!(!logs.contains("PRIVATE-QUESTION"), "a message was logged");
    assert!(!orrery_core::metrics::encode().contains(KEY));
    let listed = queue
        .list(&f.scope, &orrery_queue::JobFilter::default(), 200, None)
        .await
        .unwrap();
    for job in listed.items {
        let text = format!("{:?} {:?} {:?}", job.payload, job.result, job.last_error);
        assert!(!text.contains(KEY), "{text}");
    }
    let segments = f
        .blob
        .list_archive_segments(f.scope.workspace_id())
        .await
        .unwrap();
    let mut archived = 0;
    for segment in &segments {
        let records = f.blob.read_archive_segment(segment).await.unwrap();
        assert!(!records.is_empty(), "empty archive segment");
        for record in records {
            let _: Value = serde_json::from_slice(&record.body).expect("archive JSON decodes");
            assert!(
                !record
                    .body
                    .windows(KEY.len())
                    .any(|bytes| bytes == KEY.as_bytes())
            );
            archived += 1;
        }
    }
    assert!(
        archived > 0,
        "secrecy check must inspect actual archive records"
    );
    let mut files = vec![f.blob_dir().to_path_buf()];
    while let Some(path) = files.pop() {
        if path.is_dir() {
            files.extend(std::fs::read_dir(&path).unwrap().map(|e| e.unwrap().path()));
        } else {
            let bytes = std::fs::read(&path).unwrap();
            let decoded = zstd::decode_all(bytes.as_slice()).unwrap_or_default();
            for content in [&bytes, &decoded] {
                assert!(
                    !content.windows(KEY.len()).any(|w| w == KEY.as_bytes()),
                    "{}",
                    path.display()
                );
            }
        }
    }
    let _ = std::io::stderr().flush();
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn missing_master_key_is_unavailable_without_retry_or_side_effects() {
    let f = Fixture::new().await;
    let seen = Seen::default();
    let addr = provider(seen.clone()).await;
    let router = app(&f, true);
    let keyless = app(&f, false);
    let stored = credential(&f, &router, addr, "ok", None).await;
    let id = stored["id"].as_str().unwrap();
    let uri = format!("/api/v1/provider-credentials/{id}");
    let test_uri = format!("{uri}/test");
    let chat_uri = format!("{uri}/chat");
    for (method, path, body) in [
        (
            Method::POST,
            "/api/v1/provider-credentials",
            json!({"name":"not-written","base_url":format!("http://{addr}/ok"),"api_key":"fake-rejected"}),
        ),
        (
            Method::PATCH,
            uri.as_str(),
            json!({"name":"not-renamed","api_key":"fake-rejected"}),
        ),
        (Method::POST, test_uri.as_str(), json!({})),
        (
            Method::POST,
            chat_uri.as_str(),
            json!({"messages": [{"role": "user", "content": "hi"}]}),
        ),
        (
            Method::POST,
            test_uri.as_str(),
            json!({"through_worker":true}),
        ),
    ] {
        let answer = call(&keyless, method, path, &f.key, Some(body)).await;
        assert_eq!(answer.status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(answer.body["error"]["code"], "unavailable");
        assert!(!answer.headers.contains_key("retry-after"));
    }
    let read = call(&keyless, Method::GET, &uri, &f.key, None).await;
    assert_eq!(read.status, StatusCode::OK);
    assert_eq!(read.body, stored, "refused rotation changes no metadata");
    let list = call(
        &keyless,
        Method::GET,
        "/api/v1/provider-credentials",
        &f.key,
        None,
    )
    .await;
    assert_eq!(list.body["items"].as_array().unwrap().len(), 1);
    let jobs = call(&router, Method::GET, "/api/v1/jobs", &f.key, None).await;
    assert!(jobs.body["items"].as_array().unwrap().is_empty());
    assert!(seen.0.lock().unwrap().is_empty());

    let queued = call(
        &router,
        Method::POST,
        &test_uri,
        &f.key,
        Some(json!({"through_worker":true})),
    )
    .await;
    assert_eq!(queued.status, StatusCode::ACCEPTED);
    let (_, jobs) = lease_all(&f, &router).await;
    let job = &jobs[0];
    let queue = JobQueue::new(f.pg.meta.pool().clone(), QueueConfig::default());
    let job_id = job["id"].as_str().unwrap().parse().unwrap();
    let before = queue.get(&f.scope, job_id).await.unwrap().unwrap();
    let answer = proxy(
        &keyless,
        job["job_key"].as_str().unwrap(),
        json!({"messages":[{"role":"user","content":"OK"}]}),
    )
    .await;
    assert_eq!(answer.status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(!answer.headers.contains_key("retry-after"));
    assert_eq!(queue.get(&f.scope, job_id).await.unwrap().unwrap(), before);
    assert!(seen.0.lock().unwrap().is_empty());

    let mut wrong = byok(true);
    wrong.keys = Some(Arc::new(LocalKeyWrapper::new(
        MasterKey::new(&[7; 32]).unwrap(),
        Vec::new(),
    )));
    let wrong = orrery_api::router(f.state(ApiConfig::default()).with_byok(wrong));
    for through_worker in [false, true] {
        let answer = call(
            &wrong,
            Method::POST,
            &test_uri,
            &f.key,
            Some(json!({"through_worker":through_worker})),
        )
        .await;
        assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(!answer.headers.contains_key("retry-after"));
    }
    let answer = call(
        &wrong,
        Method::POST,
        &chat_uri,
        &f.key,
        Some(json!({"messages": [{"role": "user", "content": "hi"}]})),
    )
    .await;
    assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY);
    f.pg.meta
        .provider_credentials()
        .shred(&f.scope)
        .await
        .unwrap();
    for through_worker in [false, true] {
        let answer = call(
            &router,
            Method::POST,
            &test_uri,
            &f.key,
            Some(json!({"through_worker":through_worker})),
        )
        .await;
        assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY);
    }
    let jobs = call(&router, Method::GET, "/api/v1/jobs", &f.key, None).await;
    assert_eq!(jobs.body["items"].as_array().unwrap().len(), 1);
    assert!(seen.0.lock().unwrap().is_empty());
    assert_eq!(
        call(&keyless, Method::GET, &uri, &f.key, None).await.status,
        StatusCode::OK
    );
    assert_eq!(
        call(&keyless, Method::DELETE, &uri, &f.key, None)
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn proxy_validation_order_preserves_the_call_reservation() {
    let f = Fixture::new().await;
    let seen = Seen::default();
    let addr = provider(seen.clone()).await;
    let router = app(&f, true);
    let stored = credential(&f, &router, addr, "ok", None).await;
    let uri = format!(
        "/api/v1/provider-credentials/{}/test",
        stored["id"].as_str().unwrap()
    );
    assert_eq!(
        call(
            &router,
            Method::POST,
            &uri,
            &f.key,
            Some(json!({"through_worker":true}))
        )
        .await
        .status,
        StatusCode::ACCEPTED
    );
    let (_, jobs) = lease_all(&f, &router).await;
    let job = &jobs[0];
    let queue = JobQueue::new(f.pg.meta.pool().clone(), QueueConfig::default());
    let job_id = job["id"].as_str().unwrap().parse().unwrap();
    let before = queue.get(&f.scope, job_id).await.unwrap().unwrap();
    assert!(queue.holds_reservation(job_id).await);
    for (body, status) in [
        (
            json!({"messages":[{}],"stream":true,"model":"wrong"}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"messages":[{}],"stream":"false","model":7}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"messages":[],"model":"wrong"}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"messages":[{}],"stream":false,"model":"wrong"}),
            StatusCode::FORBIDDEN,
        ),
        (
            json!({"messages":[{}],"stream":null,"model":7}),
            StatusCode::FORBIDDEN,
        ),
    ] {
        let answer = proxy(&router, job["job_key"].as_str().unwrap(), body).await;
        assert_eq!(answer.status, status);
        assert_eq!(queue.get(&f.scope, job_id).await.unwrap().unwrap(), before);
        assert!(queue.holds_reservation(job_id).await);
        assert!(seen.0.lock().unwrap().is_empty());
    }
    let answer = proxy(
        &router,
        job["job_key"].as_str().unwrap(),
        json!({"messages":[{"role":"user","content":"OK"}],"model":null,"stream":null}),
    )
    .await;
    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(seen.0.lock().unwrap().len(), 1);
    queue.expire_lease(job_id).await;
    let expired = proxy(
        &router,
        job["job_key"].as_str().unwrap(),
        json!({"stream":true,"model":"wrong"}),
    )
    .await;
    assert_eq!(
        expired.status,
        StatusCode::UNAUTHORIZED,
        "authentication precedes body validation"
    );
    assert_eq!(seen.0.lock().unwrap().len(), 1);
    f.drop().await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "needs containers: just test-integration"]
async fn a_leased_job_outliving_its_credential_gets_422_naming_no_provider() {
    let f = Fixture::new().await;
    let seen = Seen::default();
    let addr = provider(seen.clone()).await;
    let router = app(&f, true);
    let stored = credential(&f, &router, addr, "ok", None).await;
    let uri = format!(
        "/api/v1/provider-credentials/{}",
        stored["id"].as_str().unwrap()
    );
    let queued = call(
        &router,
        Method::POST,
        &format!("{uri}/test"),
        &f.key,
        Some(json!({"model": "fake/model", "through_worker": true, "max_tokens": 400})),
    )
    .await;
    assert_eq!(queued.status, StatusCode::ACCEPTED, "{}", queued.body);
    let (_token, jobs) = lease_all(&f, &router).await;
    let key = jobs[0]["job_key"].as_str().unwrap().to_owned();

    // A historical job does not hold the credential.
    let deleted = call(&router, Method::DELETE, &uri, &f.key, None).await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.body);

    let message = json!({"messages": [{"role": "user", "content": "Reply with the word OK."}]});
    let answer = proxy(&router, &key, message).await;
    assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        answer.body["error"]["details"]["provider_status"].is_null(),
        "the worker reads this absence as an unusable credential: {}",
        answer.body
    );
    assert!(seen.0.lock().unwrap().is_empty());
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_person_runs_one_model_call_and_only_its_outcome_comes_back() {
    let f = Fixture::new().await;
    let seen = Seen::default();
    let addr = provider(seen.clone()).await;
    let router = app(&f, true);
    let ask = async |path: &str, body: Value| {
        let stored = credential(&f, &router, addr, path, None).await;
        let uri = format!(
            "/api/v1/provider-credentials/{}/chat",
            stored["id"].as_str().unwrap()
        );
        call(&router, Method::POST, &uri, &f.key, Some(body)).await
    };
    let messages = json!([
        {"role": "system", "content": "Be brief."},
        {"role": "user", "content": "PRIVATE-QUESTION"},
    ]);

    let answer = ask("ok", json!({"messages": messages, "model": "fake/other"})).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert_eq!(answer.headers["cache-control"], "no-store");
    assert_eq!(answer.body["ok"], true);
    assert_eq!(answer.body["model"], "fake/other");
    assert_eq!(
        answer.body["message"],
        json!({"role": "assistant", "content": "OK"})
    );
    assert_eq!(
        answer.body["usage"],
        json!({"prompt_tokens": 12, "completion_tokens": 2})
    );
    assert_eq!(
        *seen.0.lock().unwrap(),
        [format!("Bearer {KEY}")],
        "one call, with the stored secret"
    );

    // The provider's failures are outcomes, without its words: it repeats
    // the key in them.
    for (path, status) in [
        ("limited", json!(429)),
        ("broken", json!(502)),
        ("refused", json!(401)),
        ("slow", Value::Null),
    ] {
        let answer = ask(path, json!({"messages": messages})).await;
        assert_eq!(answer.status, StatusCode::OK, "{path}: {}", answer.body);
        assert_eq!(answer.body["ok"], false, "{path}");
        assert_eq!(answer.body["message"], Value::Null, "{path}");
        assert_eq!(answer.body["provider_status"], status, "{path}");
        assert!(answer.body["error"].is_string(), "{path}");
        assert!(!answer.body.to_string().contains(KEY), "{path}");
    }

    // A refused body calls nobody.
    let calls = seen.0.lock().unwrap().len();
    for (field, body) in [
        ("messages", json!({"messages": []})),
        ("messages[0].role", json!({"messages": [{"content": "x"}]})),
        ("model", json!({"messages": messages, "model": ""})),
        ("stream", json!({"messages": messages, "stream": true})),
    ] {
        let answer = ask("ok", body).await;
        assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{}", answer.body);
        assert_eq!(answer.body["error"]["details"]["field"], field);
    }
    assert_eq!(seen.0.lock().unwrap().len(), calls);

    // It leaves no job behind.
    let jobs = call(&router, Method::GET, "/api/v1/jobs", &f.key, None).await;
    assert!(jobs.body["items"].as_array().unwrap().is_empty());
    f.drop().await;
}
