//! The worker API and job keys against real ClickHouse and Postgres
//! (`docs/adr/0014-worker-tokens-and-lease-bound-job-keys.md`): worker
//! tokens and only they lease jobs; a job key acts only in its job's
//! workspace, only while its lease is current, and only within its
//! grants.

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::too_many_lines
)]

mod support;

use axum::Router;
use axum::http::{Method, StatusCode};
use orrery_core::ids::{FeedbackId, RunId, TraceId, WorkspaceScope};
use orrery_core::job::{ExampleGrant, JobGrants, JobKind, ProjectGrant, TraceGrant};
use orrery_ingest::testing::{Multipart, dotted_order};
use orrery_queue::{JobQueue, NewJob, QueueConfig};
use orrery_storage::Storage as _;
use serde_json::{Value, json};
use support::{Answer, Fixture, ago, ended, request, root_run, send};

/// Leases `max_jobs` jobs with `token`.
async fn lease(router: &Router, token: &str, worker: &str, max_jobs: u32) -> Answer {
    let body = json!({"worker_id": worker, "kinds": ["evaluate_run", "credential_check"],
                      "max_jobs": max_jobs, "wait_seconds": 0});
    send(
        router,
        request(
            Method::POST,
            "/api/v1/worker/jobs/lease",
            Some(token),
            Some(&body),
        ),
    )
    .await
}

/// A LangSmith batch with `key`.
async fn batch(router: &Router, key: &str, posts: Vec<Value>) -> Answer {
    send(
        router,
        request(
            Method::POST,
            "/langsmith/runs/batch",
            Some(key),
            Some(&json!({"post": posts})),
        ),
    )
    .await
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn worker_tokens_alone_lease_and_report_jobs() {
    let f = Fixture::new().await;
    let router = f.router();
    let queue = JobQueue::new(f.pg.meta.pool().clone(), QueueConfig::default());
    let kind = JobKind::new("credential_check").unwrap();
    queue
        .enqueue(
            &f.scope,
            &[NewJob::new(kind.clone(), "a"), NewJob::new(kind, "b")],
        )
        .await
        .unwrap();
    let created = f.pg.meta.worker_tokens().create("fleet").await.unwrap();
    let token = created.token.expose().clone();

    // Nothing but a worker token leases.
    for credential in [None, Some(f.key.as_str()), Some("orrw_garbage")] {
        let body = json!({"worker_id": "w", "kinds": ["credential_check"], "wait_seconds": 0});
        let answer = send(
            &router,
            request(
                Method::POST,
                "/api/v1/worker/jobs/lease",
                credential,
                Some(&body),
            ),
        )
        .await;
        assert_eq!(answer.status, StatusCode::UNAUTHORIZED, "{credential:?}");
    }
    // And a worker token is accepted nowhere else.
    let answer = send(
        &router,
        request(Method::GET, "/api/v1/projects", Some(&token), None),
    )
    .await;
    assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
    assert!(
        answer.body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("worker API")
    );

    let leased = lease(&router, &token, "w1", 1).await;
    assert_eq!(leased.status, StatusCode::OK, "{}", leased.body);
    assert_eq!(leased.headers["cache-control"], "no-store");
    let job = leased.body["jobs"][0].clone();
    assert_eq!(job["status"], "leased");
    assert_eq!(job["attempts"], 1);
    assert!(job["job_key"].as_str().unwrap().starts_with("orrj_"));
    let job_id = job["id"].as_str().unwrap().to_owned();

    // Another fleet's token, or another worker of this one, does not hold
    // the lease.
    let other = f.pg.meta.worker_tokens().create("other").await.unwrap();
    let other = other.token.expose().clone();
    let heartbeat = format!("/api/v1/worker/jobs/{job_id}/heartbeat");
    for (credential, worker) in [(other.as_str(), "w1"), (token.as_str(), "w2")] {
        let body = json!({"worker_id": worker, "attempt": 1});
        let answer = send(
            &router,
            request(Method::POST, &heartbeat, Some(credential), Some(&body)),
        )
        .await;
        assert_eq!(answer.status, StatusCode::CONFLICT, "{worker}");
    }
    let body = json!({"worker_id": "w1", "attempt": 1, "extend_seconds": 120});
    let answer = send(
        &router,
        request(Method::POST, &heartbeat, Some(&token), Some(&body)),
    )
    .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);

    // A revoked token stops working (at once in the revoking process).
    let revoked =
        f.pg.meta
            .worker_tokens()
            .revoke(created.record.id)
            .await
            .unwrap()
            .unwrap();
    f.auth.forget_worker_token(&revoked.prefix);
    assert_eq!(
        lease(&router, &token, "w1", 1).await.status,
        StatusCode::UNAUTHORIZED
    );
    // The other fleet takes over the remaining job.
    let leased = lease(&router, &other, "w1", 5).await;
    assert_eq!(leased.body["jobs"].as_array().unwrap().len(), 1);
    f.drop().await;
}

/// A run of the workspace to evaluate, and a dataset example.
async fn setup(f: &Fixture, router: &Router) -> (RunId, RunId, String, String) {
    let (run, other) = (RunId::new_v7(), RunId::new_v7());
    let posts: Vec<Value> = [run, other]
        .iter()
        .map(|id| {
            ended(
                root_run(*id, ago(60), "app", "agent", "chain"),
                10,
                &json!({"answer": 42}),
                None,
            )
        })
        .collect();
    f.ingest_batch(router, &json!({ "post": posts })).await;
    let dataset = send(
        router,
        request(
            Method::POST,
            "/api/v1/datasets",
            Some(&f.key),
            Some(&json!({"name": "graded"})),
        ),
    )
    .await;
    let dataset = dataset.body["id"].as_str().unwrap().to_owned();
    let examples = send(
        router,
        request(
            Method::POST,
            &format!("/api/v1/datasets/{dataset}/examples"),
            Some(&f.key),
            Some(&json!({"examples": [{"inputs": {"q": 1}}, {"inputs": {"q": 2}}]})),
        ),
    )
    .await;
    assert_eq!(examples.status, StatusCode::CREATED, "{}", examples.body);
    let example = examples.body["example_ids"][0].as_str().unwrap().to_owned();
    (run, other, dataset, example)
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn job_keys_act_only_within_their_grants_and_lease() {
    let f = Fixture::new().await;
    let router = f.router();
    let (run, other_run, dataset, example) = setup(&f, &router).await;
    let idempotency = "rule:r:run:x:evaluator:e";
    let evaluator_trace = TraceId::from_uuid(RunId::for_job(idempotency).as_uuid());
    let mut job = NewJob::new(JobKind::new("evaluate_run").unwrap(), idempotency);
    job.grants = JobGrants {
        runs: vec![run],
        traces: vec![TraceId::from_uuid(run.as_uuid())],
        examples: vec![ExampleGrant {
            dataset_id: dataset.parse().unwrap(),
            example_id: example.parse().unwrap(),
        }],
        trace: Some(TraceGrant {
            trace_id: evaluator_trace,
            project: ProjectGrant::Name("evaluators".to_owned()),
            reference_example_id: None,
        }),
        feedback_runs: vec![run],
        llm: None,
        evaluator: None,
    };
    let queue = JobQueue::new(f.pg.meta.pool().clone(), QueueConfig::default());
    queue.enqueue(&f.scope, &[job]).await.unwrap();
    let token = f.pg.meta.worker_tokens().create("fleet").await.unwrap();
    let token = token.token.expose().clone();
    let leased = lease(&router, &token, "w1", 1).await.body["jobs"][0].clone();
    let key = leased["job_key"].as_str().unwrap().to_owned();
    let job_id = leased["id"].as_str().unwrap().to_owned();
    let get = |uri: String| {
        let router = router.clone();
        let key = key.clone();
        async move { send(&router, request(Method::GET, &uri, Some(&key), None)).await }
    };

    // Reads within the grants.
    assert_eq!(
        get(format!("/api/v1/runs/{run}")).await.status,
        StatusCode::OK
    );
    assert_eq!(
        get(format!("/api/v1/runs/{run}/payloads/outputs"))
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(
        get(format!("/api/v1/traces/{run}")).await.status,
        StatusCode::OK
    );
    let read = get(format!("/api/v1/datasets/{dataset}/examples/{example}")).await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    // Anything else is 403 before it is read, existing or not.
    for uri in [
        format!("/api/v1/runs/{other_run}"),
        format!("/api/v1/runs/{}", RunId::new_v7()),
        format!("/api/v1/runs/{other_run}/payloads/outputs"),
        format!("/api/v1/traces/{other_run}"),
        format!("/api/v1/runs/{run}/attachments/a"),
        "/api/v1/projects".to_owned(),
        "/api/v1/jobs".to_owned(),
        format!("/api/v1/datasets/{dataset}/examples"),
        format!("/api/v1/datasets/{dataset}"),
        "/api/v1/api-keys".to_owned(),
        format!("/langsmith/runs/{run}"),
        "/langsmith/sessions".to_owned(),
        "/langsmith/datasets".to_owned(),
        "/langsmith/examples".to_owned(),
        "/langsmith/feedback".to_owned(),
    ] {
        let answer = get(uri.clone()).await;
        assert_eq!(answer.status, StatusCode::FORBIDDEN, "{uri}");
    }
    let denied_query = send(
        &router,
        request(
            Method::POST,
            "/langsmith/runs/query",
            Some(&key),
            Some(&json!({"id": [run]})),
        ),
    )
    .await;
    assert_eq!(denied_query.status, StatusCode::FORBIDDEN);
    // In its own workspace only.
    let mut other_workspace = request(
        Method::GET,
        &format!("/api/v1/runs/{run}"),
        Some(&key),
        None,
    );
    other_workspace.headers_mut().insert(
        "x-workspace-id",
        uuid::Uuid::now_v7().to_string().parse().unwrap(),
    );
    let elsewhere = send(&router, other_workspace).await;
    assert_eq!(elsewhere.status, StatusCode::FORBIDDEN);

    // Feedback on its run, with the job's deterministic id.
    let post = |uri: &str, body: Value| {
        let router = router.clone();
        let key = key.clone();
        let uri = uri.to_owned();
        async move {
            send(
                &router,
                request(Method::POST, &uri, Some(&key), Some(&body)),
            )
            .await
        }
    };
    let written = post(
        "/api/v1/feedback",
        json!({"run_id": run, "key": "correct", "score": 1}),
    )
    .await;
    assert_eq!(written.status, StatusCode::CREATED, "{}", written.body);
    assert_eq!(
        written.body["id"],
        FeedbackId::for_job(idempotency, "correct").to_string()
    );
    assert_eq!(written.body["source_type"], "model");
    // Its source run is the root of the job's own trace.
    assert_eq!(
        written.body["source_run_id"],
        RunId::for_job(idempotency).to_string()
    );
    assert_eq!(
        written.body["source_metadata"]["__run"]["run_id"],
        RunId::for_job(idempotency).to_string()
    );
    for body in [
        json!({"run_id": run, "key": "correct", "source_run_id": uuid::Uuid::now_v7()}),
        json!({"run_id": other_run, "key": "correct", "score": 1}),
        json!({"run_id": run, "key": "correct", "id": uuid::Uuid::now_v7()}),
        json!({"project_id": uuid::Uuid::now_v7(), "key": "correct"}),
        json!({"run_id": run, "project_id": uuid::Uuid::now_v7(), "thread_id": "t", "key": "c"}),
    ] {
        assert_eq!(
            post("/api/v1/feedback", body.clone()).await.status,
            StatusCode::FORBIDDEN,
            "{body}"
        );
    }

    // Reconciliation deletes only this job's deterministic output. Check
    // ownership before lookup, including ids which do not exist.
    let feedback_id = FeedbackId::for_job(idempotency, "correct");
    for uri in [
        format!("/api/v1/feedback/{feedback_id}"),
        format!("/api/v1/feedback/{feedback_id}?key=wrong"),
        format!("/api/v1/feedback/{}?key=correct", FeedbackId::new_v7()),
    ] {
        let response = send(&router, request(Method::DELETE, &uri, Some(&key), None)).await;
        assert_eq!(response.status, StatusCode::FORBIDDEN);
    }
    let uri = format!("/api/v1/feedback/{feedback_id}?key=correct");
    for expected in [StatusCode::NO_CONTENT, StatusCode::NOT_FOUND] {
        let response = send(&router, request(Method::DELETE, &uri, Some(&key), None)).await;
        assert_eq!(response.status, expected, "{}", response.body);
    }
    assert!(
        f.ch.storage
            .get_feedback(&f.scope, feedback_id)
            .await
            .unwrap()
            .is_none()
    );

    // Its own trace, into its project.
    let root = RunId::for_job(idempotency);
    let start = ago(5);
    let mut own = root_run(root, start, "evaluators", "judge", "chain");
    own["extra"] = json!({"metadata": {"orrery_job_id": job_id}});
    let child = RunId::new_v7();
    let parent_order = own["dotted_order"].as_str().unwrap().to_owned();
    let llm = json!({
        "id": child, "trace_id": root, "parent_run_id": root,
        "dotted_order": dotted_order(Some(&parent_order), start.saturating_add_micros(5), child),
        "name": "llm", "run_type": "llm", "start_time": start.saturating_add_micros(5).to_rfc3339(),
        "session_name": "evaluators",
    });
    let answer = batch(&router, &key, vec![own.clone(), llm]).await;
    assert_eq!(answer.status, StatusCode::ACCEPTED, "{}", answer.body);
    let foreign = root_run(RunId::new_v7(), start, "evaluators", "x", "chain");
    let mut elsewhere = own.clone();
    elsewhere["session_name"] = json!("app");
    // Its grant names no reference example: its runs may name none.
    let mut referencing = own.clone();
    referencing["reference_example_id"] = json!(example);
    for posts in [vec![foreign], vec![elsewhere], vec![referencing]] {
        let answer = batch(&router, &key, posts).await;
        assert_eq!(answer.status, StatusCode::FORBIDDEN, "{}", answer.body);
    }

    // Nor feedback parts or attachments through multipart.
    for multipart in [
        Multipart::new().json(&format!("patch.{root}"), &own).json(
            &format!("feedback.{}", uuid::Uuid::now_v7()),
            &json!({"run_id": run, "trace_id": run, "key": "sneaky", "score": 1}),
        ),
        Multipart::new().json(&format!("patch.{root}"), &own).part(
            &format!("attachment.{root}.notes"),
            "text/plain",
            b"hi",
        ),
    ] {
        let request = axum::http::Request::post("/langsmith/runs/multipart")
            .header("x-api-key", &key)
            .header("content-type", multipart.content_type())
            .body(axum::body::Body::from(multipart.finish()))
            .unwrap();
        let answer = send(&router, request).await;
        assert_eq!(answer.status, StatusCode::FORBIDDEN, "{}", answer.body);
    }

    // Completion ends the lease, and the key with it.
    let done = send(
        &router,
        request(
            Method::POST,
            &format!("/api/v1/worker/jobs/{job_id}/complete"),
            Some(&token),
            Some(&json!({"worker_id": "w1", "attempt": 1,
                         "result": {"feedback_ids": [written.body["id"]]}})),
        ),
    )
    .await;
    assert_eq!(done.status, StatusCode::OK, "{}", done.body);
    let after = get(format!("/api/v1/runs/{run}")).await;
    assert_eq!(after.status, StatusCode::UNAUTHORIZED);
    let after = batch(&router, &key, vec![own]).await;
    assert_eq!(after.status, StatusCode::UNAUTHORIZED);
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_job_key_of_another_workspace_finds_nothing() {
    let f = Fixture::new().await;
    let router = f.router();
    let (run, _, _, _) = setup(&f, &router).await;
    // A job of another workspace naming this workspace's run.
    let org = f.pg.meta.organizations().create("other").await.unwrap();
    let workspace =
        f.pg.meta
            .workspaces()
            .create(org.id, "other")
            .await
            .unwrap();
    #[allow(clippy::disallowed_methods)]
    let scope: WorkspaceScope = workspace.scope();
    let mut job = NewJob::new(JobKind::new("evaluate_run").unwrap(), "elsewhere");
    job.grants = JobGrants {
        runs: vec![run],
        ..JobGrants::default()
    };
    let queue = JobQueue::new(f.pg.meta.pool().clone(), QueueConfig::default());
    queue.enqueue(&scope, &[job]).await.unwrap();
    let token = f.pg.meta.worker_tokens().create("fleet").await.unwrap();
    let leased = lease(&router, token.token.expose(), "w", 1).await;
    let key = leased.body["jobs"][0]["job_key"]
        .as_str()
        .unwrap()
        .to_owned();
    let answer = send(
        &router,
        request(
            Method::GET,
            &format!("/api/v1/runs/{run}"),
            Some(&key),
            None,
        ),
    )
    .await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
    // Its jobs are not this workspace's either.
    let job_id = leased.body["jobs"][0]["id"].as_str().unwrap();
    let answer = send(
        &router,
        request(
            Method::GET,
            &format!("/api/v1/jobs/{job_id}"),
            Some(&f.key),
            None,
        ),
    )
    .await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn an_experiment_targets_key_writes_runs_of_its_reference_example_only() {
    let f = Fixture::new().await;
    let router = f.router();
    let (_, _, _, example) = setup(&f, &router).await;
    let project =
        f.pg.meta
            .projects()
            .get_by_name(&f.scope, "default")
            .await
            .unwrap()
            .unwrap()
            .id;
    let idempotency = "experiment:e:example:x:rep:1";
    let root = RunId::for_job(idempotency);
    let mut job = NewJob::new(JobKind::new("run_experiment_target").unwrap(), idempotency);
    job.grants = JobGrants {
        trace: Some(TraceGrant {
            trace_id: TraceId::from_uuid(root.as_uuid()),
            project: ProjectGrant::Id(project),
            reference_example_id: Some(example.parse().unwrap()),
        }),
        ..JobGrants::default()
    };
    let queue = JobQueue::new(f.pg.meta.pool().clone(), QueueConfig::default());
    queue.enqueue(&f.scope, &[job]).await.unwrap();
    let token = f.pg.meta.worker_tokens().create("fleet").await.unwrap();
    let body = json!({"worker_id": "w", "kinds": ["run_experiment_target"], "wait_seconds": 0});
    let leased = send(
        &router,
        request(
            Method::POST,
            "/api/v1/worker/jobs/lease",
            Some(token.token.expose()),
            Some(&body),
        ),
    )
    .await;
    let key = leased.body["jobs"][0]["job_key"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut own = root_run(root, ago(5), "default", "target", "chain");
    own["session_id"] = json!(project);
    own.as_object_mut().unwrap().remove("session_name");
    let mut foreign = own.clone();
    foreign["reference_example_id"] = json!(uuid::Uuid::now_v7());
    let answer = batch(&router, &key, vec![foreign]).await;
    assert_eq!(answer.status, StatusCode::FORBIDDEN, "{}", answer.body);
    own["reference_example_id"] = json!(example);
    let answer = batch(&router, &key, vec![own]).await;
    assert_eq!(answer.status, StatusCode::ACCEPTED, "{}", answer.body);
    let stored = f.ch.storage.clone();
    let detail = orrery_storage::Storage::get_run(&stored, &f.scope, root, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        detail.summary.reference_example_id.map(|e| e.to_string()),
        Some(example)
    );
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn ephemeral_job_keys_require_the_same_live_local_issuer() {
    use orrery_api::auth::OrreryApi;
    use orrery_api::{AuthConfig, AuthMode, Authenticator};
    use orrery_core::worker_token::WorkerToken;
    use orrery_queue::{Holder, LeaseRequest};
    use std::time::Duration;

    let f = Fixture::new().await;
    let token = WorkerToken::generate().unwrap();
    let auth = || Authenticator::new(f.pg.meta.clone(), AuthMode::ApiKey, AuthConfig::default());
    let issuer = auth().with_local_worker_token(&token);
    let identity = issuer
        .authenticate_worker(Some(token.to_token_string().expose()))
        .await
        .unwrap();
    let queue = JobQueue::new(f.pg.meta.pool().clone(), QueueConfig::default());
    let kind = JobKind::new("credential_check").unwrap();
    queue
        .enqueue(&f.scope, &[NewJob::new(kind.clone(), "ephemeral-issuer")])
        .await
        .unwrap();
    let mut jobs = queue
        .lease(&LeaseRequest {
            holder: Holder::new(identity.token(), "local-worker").unwrap(),
            kinds: vec![kind],
            max_jobs: 1,
            lease_for: Duration::from_secs(60),
            wait: Duration::ZERO,
        })
        .await
        .unwrap();
    let job = jobs.pop().unwrap();
    let key = job.key.to_key_string();
    assert!(
        issuer
            .authenticate_actor::<OrreryApi>(Some(key.expose()), None)
            .await
            .is_ok()
    );
    let unrelated = auth();
    let replacement = auth().with_local_worker_token(&WorkerToken::generate().unwrap());
    let refused_without_issuer = unrelated
        .authenticate_actor::<OrreryApi>(Some(key.expose()), None)
        .await
        .is_err();
    let refused_after_rotation = replacement
        .authenticate_actor::<OrreryApi>(Some(key.expose()), None)
        .await
        .is_err();
    f.drop().await;
    assert!(
        refused_without_issuer,
        "another process accepted an ephemeral issuer's job key"
    );
    assert!(
        refused_after_rotation,
        "rotating the ephemeral token left its job key active"
    );
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn natural_expiry_rejects_reports_without_reviving_the_job_key() {
    use orrery_queue::{Holder, LeaseRequest};
    use std::time::Duration;

    let f = Fixture::new().await;
    let router = f.router();
    let queue = JobQueue::new(f.pg.meta.pool().clone(), QueueConfig::default());
    let kind = JobKind::new(JobKind::CREDENTIAL_CHECK).unwrap();
    queue
        .enqueue(&f.scope, &[NewJob::new(kind.clone(), "natural-expiry")])
        .await
        .unwrap();
    let issuer =
        f.pg.meta
            .worker_tokens()
            .create("expiry-fleet")
            .await
            .unwrap();
    let leased = queue
        .lease(&LeaseRequest {
            holder: Holder::new(&issuer.record.id.to_string(), "expiry-worker").unwrap(),
            kinds: vec![kind],
            max_jobs: 1,
            lease_for: Duration::from_secs(10),
            wait: Duration::ZERO,
        })
        .await
        .unwrap()
        .remove(0);
    let before = queue.get(&f.scope, leased.job.id).await.unwrap();
    tokio::time::sleep(Duration::from_millis(10_100)).await;
    let job_key = leased.key.to_key_string();
    let mut statuses = Vec::new();
    for action in [None, Some("heartbeat"), Some("complete"), Some("fail")] {
        if let Some(action) = action {
            let body = json!({"worker_id":"expiry-worker", "attempt":leased.job.attempts,
                "extend_seconds":60, "result":{}, "error":"late failure", "retryable":false});
            statuses.push(
                send(
                    &router,
                    request(
                        Method::POST,
                        &format!("/api/v1/worker/jobs/{}/{action}", leased.job.id),
                        Some(issuer.token.expose()),
                        Some(&body),
                    ),
                )
                .await
                .status,
            );
        }
        statuses.push(
            send(
                &router,
                request(
                    Method::GET,
                    &format!("/api/v1/runs/{}", RunId::new_v7()),
                    Some(job_key.expose()),
                    None,
                ),
            )
            .await
            .status,
        );
    }
    let after = queue.get(&f.scope, leased.job.id).await.unwrap();
    f.drop().await;
    assert_eq!(
        statuses,
        vec![
            StatusCode::UNAUTHORIZED,
            StatusCode::CONFLICT,
            StatusCode::UNAUTHORIZED,
            StatusCode::CONFLICT,
            StatusCode::UNAUTHORIZED,
            StatusCode::CONFLICT,
            StatusCode::UNAUTHORIZED
        ]
    );
    assert_eq!(
        before, after,
        "expired reports must have no persisted effect"
    );
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_failure_orrery_caused_requeues_without_consuming_an_attempt() {
    let f = Fixture::new().await;
    let router = f.router();
    let queue = JobQueue::new(f.pg.meta.pool().clone(), QueueConfig::default());
    let mut job = NewJob::new(JobKind::new("credential_check").unwrap(), "unanswered");
    job.max_attempts = 1;
    queue.enqueue(&f.scope, &[job]).await.unwrap();
    let created = f.pg.meta.worker_tokens().create("fleet").await.unwrap();
    let token = created.token.expose().clone();
    let leased = lease(&router, &token, "w1", 1).await;
    let id = leased.body["jobs"][0]["id"].as_str().unwrap().to_owned();
    assert_eq!(leased.body["jobs"][0]["charged_attempts"], 1);
    let fail = format!("/api/v1/worker/jobs/{id}/fail");
    let body = |cause: &str| {
        json!({"worker_id": "w1", "attempt": 1, "error": "orrery answered 503",
               "retryable": true, "cause": cause})
    };
    let answer = send(
        &router,
        request(Method::POST, &fail, Some(&token), Some(&body("elsewhere"))),
    )
    .await;
    assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{}", answer.body);
    assert_eq!(answer.body["error"]["details"]["field"], "cause");
    let answer = send(
        &router,
        request(
            Method::POST,
            &fail,
            Some(&token),
            Some(&body("orrery_unavailable")),
        ),
    )
    .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    // Its only attempt was not consumed: queued again, not failed.
    assert_eq!(answer.body["status"], "queued");
    assert_eq!(answer.body["attempts"], 1);
    assert_eq!(answer.body["requeues"], 1);
    assert_eq!(answer.body["charged_attempts"], 0);
    assert_eq!(answer.body["last_error"], "orrery answered 503");
    f.drop().await;
}
