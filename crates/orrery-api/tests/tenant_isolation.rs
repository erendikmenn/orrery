//! Milestone 2b routes must hide foreign resources and leave their state intact,
//! and a deletion in one workspace must leave another's same-named work alone
//! (data model 12.1).
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::too_many_lines)]
mod support;

use axum::{
    Router,
    http::{Method, StatusCode},
};
use orrery_core::{
    ids::{RuleId, RunId, WorkspaceScope},
    job::{JobKind, JobStatus},
};
use orrery_eval::runner::ExperimentRunner;
use orrery_queue::{JobQueue, NewJob, QueueConfig};
use serde_json::{Value, json};
use support::{Fixture, ago, ended, request, root_run, send};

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
    let replay_body = json!({"trace_id":run, "run_id":run, "inputs":{"question":"changed"}});
    let replay = owner(
        &f,
        &router,
        Method::POST,
        "/api/v1/replays",
        Some(replay_body.clone()),
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let replays_of_run = format!("/api/v1/replays?trace_id={run}");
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
        format!("/api/v1/replays/{replay}"),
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
        &replays_of_run,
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
        format!("/api/v1/replays/{replay}"),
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
    cases.push((
        Method::POST,
        format!("/api/v1/provider-credentials/{credential}/chat"),
        Some(json!({"messages": [{"role": "user", "content": "hi"}]})),
    ));
    cases.push((Method::POST, "/api/v1/replays".into(), Some(replay_body)));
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
    assert_eq!(cases.len(), 48, "keep the generated route matrix complete");
}

/// A workspace of the deletion cases (data model 12.1, "tenant isolation per
/// row"): both workspaces build the same names, one deletes, and the other
/// must read as if nothing happened.
struct Tenant {
    scope: WorkspaceScope,
    key: String,
}

impl Tenant {
    fn first(f: &Fixture) -> Self {
        Self {
            scope: f.scope,
            key: f.key.clone(),
        }
    }

    async fn second(f: &Fixture) -> Self {
        let workspaces = f.pg.meta.workspaces();
        let workspace = workspaces.create(f.organization, "second").await.unwrap();
        #[allow(clippy::disallowed_methods)]
        let scope = workspace.scope();
        let keys = f.pg.meta.api_keys();
        let key = keys.create(&scope, "second", None).await.unwrap();
        let key = key.key.expose().clone();
        Self { scope, key }
    }

    async fn call(
        &self,
        router: &Router,
        method: Method,
        uri: &str,
        body: Option<&Value>,
        status: StatusCode,
    ) -> Value {
        let answer = send(router, request(method, uri, Some(&self.key), body)).await;
        assert_eq!(answer.status, status, "{uri}: {}", answer.body);
        answer.body
    }

    async fn delete(&self, router: &Router, uri: &str) {
        self.call(router, Method::DELETE, uri, None, StatusCode::NO_CONTENT)
            .await;
    }

    /// An ended run of `project`, as `GET /runs/{id}` shows it.
    async fn run(&self, router: &Router, project: &str) -> Value {
        let id = RunId::new_v7();
        let run = ended(
            root_run(id, ago(10), project, "answer", "chain"),
            5,
            &json!({"answer": "yes"}),
            None,
        );
        let batch = json!({"post": [run]});
        self.call(
            router,
            Method::POST,
            "/langsmith/runs/batch",
            Some(&batch),
            StatusCode::ACCEPTED,
        )
        .await;
        let uri = format!("/api/v1/runs/{id}");
        self.call(router, Method::GET, &uri, None, StatusCode::OK)
            .await
    }

    /// A running experiment of a dataset of three examples, with one target
    /// in flight, and all its names shared with the other workspace.
    async fn experiment(&self, router: &Router) -> Mirrored {
        let dataset = json!({"name": "same-dataset"});
        let dataset = self
            .call(
                router,
                Method::POST,
                "/langsmith/datasets",
                Some(&dataset),
                StatusCode::OK,
            )
            .await["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let examples: Vec<Value> = (0..3)
            .map(|i| json!({"dataset_id": dataset, "inputs": {"q": i}, "outputs": {"a": i}}))
            .collect();
        self.call(
            router,
            Method::POST,
            "/langsmith/examples/bulk",
            Some(&Value::Array(examples)),
            StatusCode::OK,
        )
        .await;
        let credential = json!({"name": "same-provider", "api_key": "fake-isolation-test-only",
            "base_url": "http://127.0.0.1:9/v1"});
        let credential = self
            .call(
                router,
                Method::POST,
                "/api/v1/provider-credentials",
                Some(&credential),
                StatusCode::CREATED,
            )
            .await["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let target = json!({"kind": "chat_completion", "provider_credential_id": credential,
            "model": "fake", "messages": [{"role": "user", "content": "{{inputs.q}}"}]});
        let body = json!({"dataset_id": dataset, "name": "same-experiment", "target": target,
            "max_concurrency": 1});
        let experiment = self
            .call(
                router,
                Method::POST,
                "/api/v1/experiments",
                Some(&body),
                StatusCode::ACCEPTED,
            )
            .await["id"]
            .as_str()
            .unwrap()
            .to_owned();
        Mirrored {
            dataset,
            credential,
            experiment,
        }
    }

    async fn progress(&self, router: &Router, experiment: &str) -> Value {
        let uri = format!("/api/v1/experiments/{experiment}");
        self.call(router, Method::GET, &uri, None, StatusCode::OK)
            .await["progress"]
            .clone()
    }

    /// A code evaluator named as in the other workspace, and a rule of it.
    async fn rule(&self, router: &Router, project: &str) -> (String, RuleId) {
        let body = json!({"name": "same-evaluator", "kind": "code", "feedback_keys": ["score"],
            "config": {"source": "def evaluate(run, example):\n    return {'score': 1}\n"}});
        let evaluator = self
            .call(
                router,
                Method::POST,
                "/api/v1/evaluators",
                Some(&body),
                StatusCode::CREATED,
            )
            .await["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let body = json!({"name": "same-rule", "evaluator_id": evaluator,
            "target_kind": "project", "project_id": project});
        let rule = self
            .call(
                router,
                Method::POST,
                "/api/v1/evaluator-rules",
                Some(&body),
                StatusCode::CREATED,
            )
            .await;
        (evaluator, rule["id"].as_str().unwrap().parse().unwrap())
    }
}

/// What [`Tenant::experiment`] created.
struct Mirrored {
    dataset: String,
    credential: String,
    experiment: String,
}

fn runner_router(f: &Fixture) -> Router {
    orrery_api::router(
        f.state(orrery_api::ApiConfig::default())
            .with_byok(support::local_byok()),
    )
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn row_3_deleting_an_experiment_cancels_only_its_own_workspaces_runner() {
    let f = Fixture::new().await;
    let router = runner_router(&f);
    let (mine, theirs) = (Tenant::first(&f), Tenant::second(&f).await);
    let my_run = mine.experiment(&router).await;
    let their_run = theirs.experiment(&router).await;
    let before = theirs.progress(&router, &their_run.experiment).await;

    let uri = format!("/api/v1/projects/{}", my_run.experiment);
    mine.delete(&router, &uri).await;
    let queue = JobQueue::new(f.pg.meta.pool().clone(), QueueConfig::default());
    ExperimentRunner::new(f.pg.meta.clone(), queue)
        .tick()
        .await
        .unwrap();

    let uri = format!("/api/v1/experiments/{}", my_run.experiment);
    mine.call(&router, Method::GET, &uri, None, StatusCode::NOT_FOUND)
        .await;
    let after = theirs.progress(&router, &their_run.experiment).await;
    assert_eq!(after, before);
    assert_eq!(after["state"], "running", "{after}");
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn row_6_deleting_a_dataset_stops_only_its_own_workspaces_runner() {
    let f = Fixture::new().await;
    let router = runner_router(&f);
    let (mine, theirs) = (Tenant::first(&f), Tenant::second(&f).await);
    let my_run = mine.experiment(&router).await;
    let their_run = theirs.experiment(&router).await;
    let before = theirs.progress(&router, &their_run.experiment).await;

    let uri = format!("/api/v1/datasets/{}", my_run.dataset);
    mine.delete(&router, &uri).await;
    let queue = JobQueue::new(f.pg.meta.pool().clone(), QueueConfig::default());
    ExperimentRunner::new(f.pg.meta.clone(), queue)
        .tick()
        .await
        .unwrap();

    let stopped = mine.progress(&router, &my_run.experiment).await;
    assert_eq!(stopped["stop_reason"], "dataset_deleted", "{stopped}");
    let after = theirs.progress(&router, &their_run.experiment).await;
    assert_eq!(after, before);
    assert_eq!(after["state"], "running", "{after}");
    assert_eq!(after["stop_reason"], Value::Null, "{after}");
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn row_9_deleting_an_evaluator_removes_only_its_own_workspaces_rule() {
    let f = Fixture::new().await;
    let router = f.router();
    let (mine, theirs) = (Tenant::first(&f), Tenant::second(&f).await);
    let queue = JobQueue::new(f.pg.meta.pool().clone(), QueueConfig::default());
    let mut rules = Vec::new();
    let mut jobs = Vec::new();
    for tenant in [&mine, &theirs] {
        let run = tenant.run(&router, "same-project").await;
        let project = run["project_id"].as_str().unwrap();
        let (evaluator, rule) = tenant.rule(&router, project).await;
        let mut job = NewJob::new(JobKind::new("evaluate_run").unwrap(), "same-job");
        job.rule_id = Some(rule);
        let enqueued = queue.enqueue(&tenant.scope, &[job]).await.unwrap();
        jobs.push(enqueued[0].id);
        rules.push((evaluator, rule));
    }
    let (my_evaluator, my_rule) = &rules[0];
    let (_, their_rule) = &rules[1];
    let uri = format!("/api/v1/evaluators/{my_evaluator}");
    mine.delete(&router, &uri).await;

    let uri = format!("/api/v1/evaluator-rules/{my_rule}");
    mine.call(&router, Method::GET, &uri, None, StatusCode::NOT_FOUND)
        .await;
    let job = queue.get(&mine.scope, jobs[0]).await.unwrap().unwrap();
    assert_eq!(job.status, JobStatus::Cancelled);
    let uri = format!("/api/v1/evaluator-rules/{their_rule}");
    let rule = theirs
        .call(&router, Method::GET, &uri, None, StatusCode::OK)
        .await;
    assert_eq!(rule["enabled"], true, "{rule}");
    let job = queue.get(&theirs.scope, jobs[1]).await.unwrap().unwrap();
    assert_eq!(job.status, JobStatus::Queued);
    assert_eq!(job.rule_id, Some(*their_rule));
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn row_11_a_running_experiment_retains_only_its_own_workspaces_credential() {
    let f = Fixture::new().await;
    let router = runner_router(&f);
    let (mine, theirs) = (Tenant::first(&f), Tenant::second(&f).await);
    let my_run = mine.experiment(&router).await;
    let their_run = theirs.experiment(&router).await;

    let my_uri = format!("/api/v1/provider-credentials/{}", my_run.credential);
    let refused = mine
        .call(&router, Method::DELETE, &my_uri, None, StatusCode::CONFLICT)
        .await;
    assert_eq!(
        refused["error"]["details"]["experiment_ids"],
        json!([my_run.experiment]),
        "{refused}"
    );
    // Theirs ends and releases its credential; mine is still held.
    let uri = format!("/api/v1/experiments/{}/cancel", their_run.experiment);
    theirs
        .call(&router, Method::POST, &uri, None, StatusCode::OK)
        .await;
    let uri = format!("/api/v1/provider-credentials/{}", their_run.credential);
    theirs.delete(&router, &uri).await;
    mine.call(&router, Method::DELETE, &my_uri, None, StatusCode::CONFLICT)
        .await;
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn row_17_feedback_on_a_deleted_project_stays_in_its_workspace() {
    let f = Fixture::new().await;
    let router = f.router();
    let (mine, theirs) = (Tenant::first(&f), Tenant::second(&f).await);
    let my_run = mine.run(&router, "same-project").await;
    let their_run = theirs.run(&router, "same-project").await;
    let tombstone = my_run["project_id"].as_str().unwrap();
    let live = their_run["project_id"].as_str().unwrap();
    assert_ne!(tombstone, live);
    mine.delete(&router, &format!("/api/v1/projects/{tombstone}"))
        .await;

    let uri = "/api/v1/feedback";
    let refused = json!({"project_id": tombstone, "key": "p", "score": 1});
    mine.call(
        &router,
        Method::POST,
        uri,
        Some(&refused),
        StatusCode::NOT_FOUND,
    )
    .await;
    // The name's project of the other workspace takes feedback as before.
    let accepted = json!({"project_id": live, "key": "p", "score": 1});
    theirs
        .call(
            &router,
            Method::POST,
            uri,
            Some(&accepted),
            StatusCode::CREATED,
        )
        .await;
    // The tombstone is no hint another workspace can name.
    let foreign =
        json!({"run_id": their_run["id"], "project_id": tombstone, "key": "h", "score": 1});
    theirs
        .call(
            &router,
            Method::POST,
            uri,
            Some(&foreign),
            StatusCode::NOT_FOUND,
        )
        .await;

    // The run of the tombstone keeps taking feedback, seen only by its owner.
    let on_run = json!({"run_id": my_run["id"], "key": "human", "score": 1});
    mine.call(
        &router,
        Method::POST,
        uri,
        Some(&on_run),
        StatusCode::CREATED,
    )
    .await;
    let read = format!("/api/v1/feedback?run_id={}", my_run["id"].as_str().unwrap());
    let items = |found: Value| found["items"].as_array().unwrap().len();
    let found = mine
        .call(&router, Method::GET, &read, None, StatusCode::OK)
        .await;
    assert_eq!(items(found), 1);
    let found = theirs
        .call(&router, Method::GET, &read, None, StatusCode::OK)
        .await;
    assert_eq!(items(found), 0);
    f.drop().await;
}
