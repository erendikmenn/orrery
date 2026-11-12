//! Experiments over HTTP (`docs/contracts/data-model.md` section 11,
//! `docs/contracts/langsmith-compat.md` sections 5 and 8): the sessions the
//! LangSmith SDK's `evaluate()` creates and ends, against real ClickHouse
//! and Postgres.

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]
// Scenario tests read best as one block.
#![allow(clippy::too_many_lines)]

mod support;

use axum::Router;
use axum::http::{Method, StatusCode};
use orrery_core::ids::RunId;
use serde_json::{Value, json};
use support::{Fixture, ago, request, send};

/// Sends a request with the fixture's key and expects `status`.
async fn call(
    f: &Fixture,
    router: &Router,
    method: Method,
    uri: &str,
    body: Option<&Value>,
    status: StatusCode,
) -> Value {
    let answer = send(router, request(method, uri, Some(f.key.as_str()), body)).await;
    assert_eq!(answer.status, status, "{uri}: {}", answer.body);
    answer.body
}

/// A LangSmith dataset with one version per batch of examples (legacy
/// bulk creates); returns its id and the example ids per version.
async fn dataset(f: &Fixture, router: &Router, batches: &[usize]) -> (String, Vec<Vec<String>>) {
    let name = format!("ds-{}", uuid::Uuid::new_v4().simple());
    let created = call(
        f,
        router,
        Method::POST,
        "/langsmith/datasets",
        Some(&json!({"name": name})),
        StatusCode::OK,
    )
    .await;
    let id = created["id"].as_str().unwrap().to_owned();
    let mut versions = Vec::new();
    for (batch, size) in batches.iter().enumerate() {
        let examples: Vec<Value> = (0..*size)
            .map(|i| {
                json!({"dataset_id": id, "inputs": {"q": format!("{batch}-{i}")},
                       "outputs": {"a": i}})
            })
            .collect();
        let written = call(
            f,
            router,
            Method::POST,
            "/langsmith/examples/bulk",
            Some(&Value::Array(examples)),
            StatusCode::OK,
        )
        .await;
        versions.push(
            written
                .as_array()
                .unwrap()
                .iter()
                .map(|e| e["id"].as_str().unwrap().to_owned())
                .collect(),
        );
    }
    (id, versions)
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn sdk_experiments_record_their_dataset_version_and_end() {
    let f = Fixture::new().await;
    let router = f.router();
    let (dataset_id, versions) = dataset(&f, &router, &[2, 1]).await;

    // evaluate()'s create: an experiment at the dataset's latest version,
    // with the progress hints kept.
    let experiment_id = uuid::Uuid::new_v4().to_string();
    let create = json!({
        "name": "exp-1", "id": experiment_id, "description": null,
        "reference_dataset_id": dataset_id,
        "extra": {"metadata": {"__ls_runner": "py_sdk_evaluate", "revision_id": null}},
        "num_examples": 3, "num_repetitions": 2, "evaluator_keys": ["correct"],
    });
    let session = call(
        &f,
        &router,
        Method::POST,
        "/langsmith/sessions",
        Some(&create),
        StatusCode::OK,
    )
    .await;
    assert_eq!(session["reference_dataset_id"], dataset_id);
    let project_uri = format!("/api/v1/projects/{experiment_id}");
    let project = call(&f, &router, Method::GET, &project_uri, None, StatusCode::OK).await;
    assert_eq!(project["kind"], "experiment");
    assert_eq!(project["reference_dataset_version"], 2);

    // The final PATCH names the newest modified_at of the examples it ran
    // on (here those of version 1, as an evaluate() as of version 1 would):
    // the version is re-resolved and the end recorded.
    let first = &versions[0][0];
    let example = call(
        &f,
        &router,
        Method::GET,
        &format!("/langsmith/examples/{first}"),
        None,
        StatusCode::OK,
    )
    .await;
    let modified_at = example["modified_at"].as_str().unwrap().to_owned();
    let patch = json!({"name": null, "description": null, "end_time": null,
        "extra": {"metadata": {"__ls_runner": "py_sdk_evaluate", "revision_id": null,
                               "dataset_version": modified_at,
                               "dataset_splits": ["base"]}}});
    let session_uri = format!("/langsmith/sessions/{experiment_id}");
    let ended = call(
        &f,
        &router,
        Method::PATCH,
        &session_uri,
        Some(&patch),
        StatusCode::OK,
    )
    .await;
    let progress = &ended["extra"]["__progress"];
    assert_eq!(progress["num_examples"], 3);
    assert_eq!(progress["num_repetitions"], 2);
    assert_eq!(progress["evaluator_keys"], json!(["correct"]));
    assert!(progress["ended_at"].is_string(), "{progress}");
    assert!(ended["end_time"].is_null());
    assert_eq!(ended["extra"]["metadata"]["dataset_version"], modified_at);
    let project = call(&f, &router, Method::GET, &project_uri, None, StatusCode::OK).await;
    assert_eq!(project["reference_dataset_version"], 1);
    // Listed by its dataset, as list_projects(reference_dataset_id=...)
    // asks.
    let listed = call(
        &f,
        &router,
        Method::GET,
        &format!("/langsmith/sessions?reference_dataset={dataset_id}&limit=100"),
        None,
        StatusCode::OK,
    )
    .await;
    let ids: Vec<&str> = listed
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, [experiment_id.as_str()]);

    // A deleted dataset takes no new experiment (404), and neither does an
    // unknown one.
    call(
        &f,
        &router,
        Method::DELETE,
        &format!("/langsmith/datasets/{dataset_id}"),
        None,
        StatusCode::NO_CONTENT,
    )
    .await;
    for dataset in [dataset_id.clone(), uuid::Uuid::new_v4().to_string()] {
        let late = json!({"name": format!("late-{dataset}"), "reference_dataset_id": dataset});
        let answer = call(
            &f,
            &router,
            Method::POST,
            "/langsmith/sessions",
            Some(&late),
            StatusCode::NOT_FOUND,
        )
        .await;
        assert!(answer["detail"].is_string());
    }
    f.drop().await;
}

/// Creates an experiment of `dataset` through LangSmith's `POST /sessions`.
async fn experiment(
    f: &Fixture,
    router: &Router,
    name: &str,
    dataset: &str,
    extra: Value,
) -> String {
    let id = uuid::Uuid::new_v4().to_string();
    let mut create = json!({"name": name, "id": id, "reference_dataset_id": dataset});
    if let (Value::Object(create), Value::Object(extra)) = (&mut create, extra) {
        create.extend(extra);
    }
    call(
        f,
        router,
        Method::POST,
        "/langsmith/sessions",
        Some(&create),
        StatusCode::OK,
    )
    .await;
    id
}

/// A root run of `project` for `example` (ended with `answer`, or failed),
/// with an LLM child of `tokens` tokens; returns the root's id.
fn target_run(
    project: &str,
    example: &str,
    seconds_ago: i64,
    answer: Option<&str>,
    tokens: u64,
    posts: &mut Vec<Value>,
) -> RunId {
    let root = RunId::new_v7();
    let start = ago(seconds_ago);
    let mut create = support::root_run(root, start, project, "target", "chain");
    create["reference_example_id"] = json!(example);
    let order = create["dotted_order"].as_str().unwrap().to_owned();
    let child = support::child_run(
        &support::Child {
            id: RunId::new_v7(),
            trace: root,
            parent: root,
            parent_order: &order,
            start: start.saturating_add_micros(10),
        },
        project,
        "llm",
        "llm",
    );
    posts.push(support::ended(child, 5, &support::usage(tokens, 0), None));
    posts.push(match answer {
        Some(answer) => support::ended(create, 200, &json!({"answer": answer}), None),
        None => support::ended(create, 100, &json!({}), Some("boom")),
    });
    root
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn experiments_are_listed_read_and_compared() {
    let f = Fixture::new().await;
    let router = f.router();
    let (dataset_id, versions) = dataset(&f, &router, &[3]).await;
    let mut examples = versions[0].clone();
    examples.sort_by_key(|e| e.parse::<uuid::Uuid>().unwrap());
    let a = experiment(
        &f,
        &router,
        "exp-a",
        &dataset_id,
        json!({"num_repetitions": 2, "num_examples": 3, "evaluator_keys": ["correct"],
               "extra": {"metadata": {"model": "m1"}}}),
    )
    .await;
    let b = experiment(&f, &router, "exp-b", &dataset_id, json!({})).await;

    // exp-a: two repetitions of the first two examples; exp-b: the first
    // example once, failed. Each target has an LLM child.
    let mut posts = Vec::new();
    let a_runs = [
        target_run("exp-a", &examples[0], 50, Some("yes"), 10, &mut posts),
        target_run("exp-a", &examples[0], 40, Some("no"), 10, &mut posts),
        target_run("exp-a", &examples[1], 30, Some("yes"), 10, &mut posts),
        target_run("exp-a", &examples[1], 20, Some("yes"), 10, &mut posts),
    ];
    let b_run = target_run("exp-b", &examples[0], 10, None, 7, &mut posts);
    f.ingest_batch(&router, &json!({"post": posts})).await;
    // Evaluator feedback pointing at the evaluator's run, and a summary
    // score on exp-a.
    let judge = RunId::new_v7();
    for (run, score) in [(a_runs[0], 1), (a_runs[1], 0), (b_run, 0)] {
        call(
            &f,
            &router,
            Method::POST,
            "/langsmith/feedback",
            Some(&json!({"id": uuid::Uuid::new_v4().to_string(),
                "run_id": run.to_string(), "trace_id": run.to_string(),
                "key": "correct", "score": score, "comment": "judged",
                "feedback_source": {"type": "model",
                                    "metadata": {"__run": {"run_id": judge.to_string()}}}})),
            StatusCode::OK,
        )
        .await;
    }
    call(
        &f,
        &router,
        Method::POST,
        "/langsmith/feedback",
        Some(
            &json!({"id": uuid::Uuid::new_v4().to_string(), "run_id": null,
            "session_id": a, "key": "accuracy", "score": 0.5}),
        ),
        StatusCode::OK,
    )
    .await;
    // The SDK's final PATCH ends exp-a.
    let patch = json!({"extra": {"metadata": {"model": "m1",
        "dataset_version": ago(0).to_rfc3339()}}});
    call(
        &f,
        &router,
        Method::PATCH,
        &format!("/langsmith/sessions/{a}"),
        Some(&patch),
        StatusCode::OK,
    )
    .await;

    // The list, newest first, with aggregates and derived statuses.
    let listed = call(
        &f,
        &router,
        Method::GET,
        &format!("/api/v1/experiments?dataset_id={dataset_id}"),
        None,
        StatusCode::OK,
    )
    .await;
    let items = listed["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(
        (items[0]["id"].as_str(), items[1]["id"].as_str()),
        (Some(b.as_str()), Some(a.as_str()))
    );
    let exp_a = &items[1];
    assert_eq!(exp_a["dataset_id"], dataset_id);
    assert_eq!(exp_a["dataset_version"], 1);
    assert_eq!(exp_a["runner"], "sdk");
    assert_eq!(exp_a["status"], "finished", "{exp_a}");
    assert!(exp_a["end_time"].is_string());
    assert_eq!(exp_a["metadata"]["model"], "m1");
    assert_eq!(exp_a["repetitions"], 2);
    assert_eq!(exp_a["evaluator_keys"], json!(["correct"]));
    assert_eq!(exp_a["planned_example_count"], 3);
    assert_eq!(exp_a["example_count"], 2);
    let aggregates = &exp_a["aggregates"];
    assert_eq!(aggregates["run_count"], 4);
    assert_eq!(aggregates["error_count"], 0);
    assert_eq!(aggregates["error_rate"], 0.0);
    assert_eq!(aggregates["latency_p50_ms"], 200.0);
    assert_eq!(aggregates["total_tokens"], 40);
    assert_eq!(aggregates["feedback_stats"]["correct"]["n"], 2);
    assert_eq!(aggregates["feedback_stats"]["correct"]["avg"], 0.5);
    assert_eq!(aggregates["summary_feedback_stats"]["accuracy"]["avg"], 0.5);
    // exp-b ran a moment ago and was not ended: running.
    let exp_b = &items[0];
    assert_eq!(exp_b["status"], "running");
    assert!(exp_b["end_time"].is_null());
    assert_eq!(exp_b["repetitions"], 1);
    assert_eq!(exp_b["evaluator_keys"], json!([]));
    assert!(exp_b["planned_example_count"].is_null());
    assert_eq!(exp_b["aggregates"]["error_rate"], 1.0);
    assert_eq!(exp_b["aggregates"]["summary_feedback_stats"], json!({}));
    // Pages of one.
    let first = call(
        &f,
        &router,
        Method::GET,
        "/api/v1/experiments?limit=1",
        None,
        StatusCode::OK,
    )
    .await;
    let cursor = first["next_cursor"].as_str().unwrap().to_owned();
    let second = call(
        &f,
        &router,
        Method::GET,
        &format!("/api/v1/experiments?limit=1&cursor={cursor}"),
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(second["items"][0]["id"], a);
    assert!(second["next_cursor"].is_null());

    // One experiment; a tracing project is no experiment.
    let one = call(
        &f,
        &router,
        Method::GET,
        &format!("/api/v1/experiments/{a}"),
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(one, *exp_a);
    let projects = call(
        &f,
        &router,
        Method::GET,
        "/api/v1/projects?kind=tracing",
        None,
        StatusCode::OK,
    )
    .await;
    let tracing = projects["items"][0]["id"].as_str().unwrap().to_owned();
    for missing in [
        tracing.clone(),
        uuid::Uuid::new_v4().to_string(),
        "nope".to_owned(),
    ] {
        call(
            &f,
            &router,
            Method::GET,
            &format!("/api/v1/experiments/{missing}"),
            None,
            StatusCode::NOT_FOUND,
        )
        .await;
    }

    // The comparison: rows by example id, every experiment keyed.
    let compare = |body: Value| {
        let f = &f;
        let router = &router;
        async move {
            send(
                router,
                request(
                    Method::POST,
                    "/api/v1/experiments/compare",
                    Some(f.key.as_str()),
                    Some(&body),
                ),
            )
            .await
        }
    };
    let page = compare(json!({"experiment_ids": [a, b, a], "limit": 1})).await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    let body = page.body;
    assert_eq!(body["dataset_id"], dataset_id);
    assert_eq!(body["dataset_version"], 1);
    let ids: Vec<&str> = body["experiments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, [a.as_str(), b.as_str()]);
    let row = &body["rows"][0];
    assert_eq!(row["example_id"], examples[0]);
    let inputs = row["inputs_preview"].as_str().unwrap();
    assert!(inputs.starts_with(r#"{"q":"0-"#), "{inputs}");
    assert!(
        row["reference_outputs_preview"]
            .as_str()
            .unwrap()
            .starts_with(r#"{"a":"#)
    );
    let a_results = row["results"][&a].as_array().unwrap();
    assert_eq!(a_results.len(), 2);
    assert_eq!(a_results[0]["run_id"], a_runs[0].to_string());
    assert_eq!(a_results[0]["status"], "success");
    assert_eq!(a_results[0]["outputs_preview"], r#"{"answer":"yes"}"#);
    assert_eq!(a_results[0]["latency_ms"], 200.0);
    assert_eq!(a_results[0]["total_tokens"], 10);
    let feedback = &a_results[0]["feedback"]["correct"][0];
    assert_eq!(feedback["score"].as_f64(), Some(1.0));
    assert_eq!(feedback["comment"], "judged");
    assert_eq!(feedback["truncated"], false);
    assert_eq!(feedback["source_run_id"], judge.to_string());
    let b_results = row["results"][&b].as_array().unwrap();
    assert_eq!(b_results[0]["status"], "error");
    assert_eq!(b_results[0]["error_preview"], "\"boom\"");
    let cursor = body["next_cursor"].as_str().unwrap().to_owned();
    let page = compare(
        json!({"experiment_ids": [a, b], "limit": 5, "cursor": cursor,
                              "feedback_keys": ["other"]}),
    )
    .await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    let rows = page.body["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["example_id"], examples[1]);
    assert_eq!(rows[0]["results"][&b], json!([]));
    assert!(page.body["next_cursor"].is_null());
    assert_eq!(
        page.body["experiments"][0]["aggregates"]["feedback_stats"],
        json!({})
    );

    // Unknown ids and tracing projects are 404; another dataset, bad
    // bodies and cursors are 400.
    let (other_dataset, _) = dataset(&f, &router, &[1]).await;
    let c = experiment(&f, &router, "exp-c", &other_dataset, json!({})).await;
    for (body, status) in [
        (
            json!({"experiment_ids": [a, uuid::Uuid::new_v4().to_string()]}),
            StatusCode::NOT_FOUND,
        ),
        (json!({"experiment_ids": [tracing]}), StatusCode::NOT_FOUND),
        (json!({"experiment_ids": [a, c]}), StatusCode::BAD_REQUEST),
        (json!({"experiment_ids": []}), StatusCode::BAD_REQUEST),
        (
            json!({"experiment_ids": vec![a.clone(); 11]}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"experiment_ids": [a], "limit": 0}),
            StatusCode::BAD_REQUEST,
        ),
        // A bad body is refused before its ids are looked up.
        (
            json!({"experiment_ids": [uuid::Uuid::new_v4().to_string()], "limit": 201}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"experiment_ids": [a], "cursor": "nope"}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"experiment_ids": [a], "feedback_keys": [""]}),
            StatusCode::BAD_REQUEST,
        ),
        (json!({"experiment_ids": "a"}), StatusCode::BAD_REQUEST),
    ] {
        let answer = compare(body.clone()).await;
        assert_eq!(answer.status, status, "{body}: {}", answer.body);
        assert!(answer.body["error"]["code"].is_string());
    }

    // Another workspace's key sees none of it.
    let workspace =
        f.pg.meta
            .workspaces()
            .create(f.organization, "other")
            .await
            .unwrap();
    #[allow(clippy::disallowed_methods)]
    let other_scope = workspace.scope();
    let other_key =
        f.pg.meta
            .api_keys()
            .create(&other_scope, "other", None)
            .await
            .unwrap()
            .key
            .expose()
            .clone();
    let other = Some(other_key.as_str());
    let answer = send(
        &router,
        request(Method::GET, "/api/v1/experiments", other, None),
    )
    .await;
    assert_eq!(answer.body["items"], json!([]));
    let answer = send(
        &router,
        request(
            Method::GET,
            &format!("/api/v1/experiments/{a}"),
            other,
            None,
        ),
    )
    .await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
    let answer = send(
        &router,
        request(
            Method::POST,
            "/api/v1/experiments/compare",
            other,
            Some(&json!({"experiment_ids": [a]})),
        ),
    )
    .await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);

    // The native runner requires its dataset and target configuration.
    let answer = compare(json!({})).await;
    assert_eq!(answer.status, StatusCode::BAD_REQUEST);
    let runner = send(
        &router,
        request(
            Method::POST,
            "/api/v1/experiments",
            Some(f.key.as_str()),
            Some(&json!({})),
        ),
    )
    .await;
    assert_eq!(runner.status, StatusCode::BAD_REQUEST);
    f.drop().await;
}

/// A JSON value nested `depth` levels (objects and arrays in turn).
fn nested(depth: usize) -> Value {
    let mut value = json!("leaf");
    for level in 0..depth {
        value = if level % 2 == 0 {
            json!([value])
        } else {
            json!({"k": value})
        };
    }
    value
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn deeply_nested_feedback_reads_back_everywhere() {
    // Every read, update and delete handles what a write accepted: values
    // nest up to 1,000 levels in a body (langsmith-compat 2.5), deeper
    // than serde_json's own limit of 128.
    let f = Fixture::new().await;
    let router = f.router();
    let (dataset_id, versions) = dataset(&f, &router, &[1]).await;
    let experiment_id = experiment(&f, &router, "deep", &dataset_id, json!({})).await;
    let mut posts = Vec::new();
    let run = target_run("deep", &versions[0][0], 30, Some("yes"), 3, &mut posts);
    f.ingest_batch(&router, &json!({"post": posts})).await;

    // The body nests one level more than its value, and the source
    // metadata two: 998 levels are the deepest a value can have.
    let mut ids = Vec::new();
    for depth in [127, 128, 254, 500] {
        let id = uuid::Uuid::new_v4().to_string();
        call(
            &f,
            &router,
            Method::POST,
            "/langsmith/feedback",
            Some(
                &json!({"id": id, "run_id": run.to_string(), "trace_id": run.to_string(),
                "session_id": experiment_id, "key": format!("deep-{depth}"), "score": 1,
                "value": nested(depth), "correction": nested(depth), "extra": nested(depth),
                "comment": "c",
                "feedback_source": {"type": "model", "metadata": nested(depth)}}),
            ),
            StatusCode::OK,
        )
        .await;
        let read = call(
            &f,
            &router,
            Method::GET,
            &format!("/langsmith/feedback/{id}"),
            None,
            StatusCode::OK,
        )
        .await;
        assert_eq!(read["value"], nested(depth), "depth {depth}");
        assert_eq!(read["correction"], nested(depth));
        assert_eq!(read["extra"], nested(depth));
        assert_eq!(read["feedback_source"]["metadata"], nested(depth));
        ids.push(id);
    }
    // A body nested deeper than 1,000 levels is refused at the write.
    call(
        &f,
        &router,
        Method::POST,
        "/langsmith/feedback",
        Some(
            &json!({"id": uuid::Uuid::new_v4().to_string(), "run_id": run.to_string(),
            "key": "too-deep", "value": nested(1_000)}),
        ),
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await;

    // A long comment and a short value: the comparison cuts the one and
    // keeps the other.
    call(
        &f,
        &router,
        Method::POST,
        "/langsmith/feedback",
        Some(
            &json!({"id": uuid::Uuid::new_v4().to_string(), "run_id": run.to_string(),
            "session_id": experiment_id, "key": "long", "value": "short",
            "comment": "é".repeat(600)}),
        ),
        StatusCode::OK,
    )
    .await;

    // The lists: by run, by project and of the whole workspace.
    for uri in [
        format!("/langsmith/feedback?run={run}"),
        format!("/langsmith/feedback?session={experiment_id}"),
        "/langsmith/feedback?limit=10".to_owned(),
        format!("/api/v1/feedback?run_id={run}"),
    ] {
        let listed = call(&f, &router, Method::GET, &uri, None, StatusCode::OK).await;
        let items = listed
            .as_array()
            .or_else(|| listed["items"].as_array())
            .unwrap();
        assert_eq!(items.len(), 5, "{uri}");
    }
    // The stats that count the values: the run's, the project's, the
    // experiment's and the comparison's.
    let run_read = call(
        &f,
        &router,
        Method::GET,
        &format!("/langsmith/runs/{run}"),
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(run_read["feedback_stats"]["deep-500"]["n"], 1);
    let session = call(
        &f,
        &router,
        Method::GET,
        &format!("/langsmith/sessions/{experiment_id}?include_stats=true"),
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(session["feedback_stats"]["deep-127"]["n"], 1);
    let read = call(
        &f,
        &router,
        Method::GET,
        &format!("/api/v1/experiments/{experiment_id}"),
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(read["aggregates"]["feedback_stats"]["deep-254"]["n"], 1);
    let page = call(
        &f,
        &router,
        Method::POST,
        "/api/v1/experiments/compare",
        Some(&json!({"experiment_ids": [experiment_id]})),
        StatusCode::OK,
    )
    .await;
    // The comparison returns previews: values over 500 bytes are left
    // out, comments cut to 500 characters.
    let entries = &page["rows"][0]["results"][&experiment_id][0]["feedback"];
    assert_eq!(entries["deep-128"][0]["feedback_id"], ids[1].as_str());
    assert!(entries["deep-128"][0]["value"].is_null());
    assert_eq!(entries["deep-128"][0]["truncated"], true);
    assert_eq!(page["feedback_truncated"], false);
    let long = &entries["long"][0];
    assert_eq!(long["value"], "short");
    assert_eq!(long["comment"].as_str().unwrap().chars().count(), 500);
    assert_eq!(long["truncated"], true);

    // Updates, deletes and re-creates read the stored row first.
    let (first, second, third) = (&ids[0], &ids[1], &ids[2]);
    let patched = call(
        &f,
        &router,
        Method::PATCH,
        &format!("/langsmith/feedback/{first}"),
        Some(&json!({"comment": "patched"})),
        StatusCode::OK,
    )
    .await;
    assert_eq!(patched["comment"], "patched");
    call(
        &f,
        &router,
        Method::DELETE,
        &format!("/langsmith/feedback/{second}"),
        None,
        StatusCode::OK,
    )
    .await;
    call(
        &f,
        &router,
        Method::DELETE,
        &format!("/api/v1/feedback/{}", ids[3]),
        None,
        StatusCode::NO_CONTENT,
    )
    .await;
    call(
        &f,
        &router,
        Method::POST,
        "/langsmith/feedback",
        Some(&json!({"id": third, "run_id": run.to_string(), "key": "deep-254", "value": 1})),
        StatusCode::OK,
    )
    .await;
    let listed = call(
        &f,
        &router,
        Method::GET,
        &format!("/langsmith/feedback?run={run}"),
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(listed.as_array().unwrap().len(), 3);
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn progress_reports_the_items_a_deleted_dataset_left_without_a_job() {
    let f = Fixture::new().await;
    let state = f
        .state(orrery_api::ApiConfig::default())
        .with_byok(support::local_byok());
    let queue = state.queue().clone();
    let router = orrery_api::router(state);
    let (dataset_id, _) = dataset(&f, &router, &[3]).await;
    let credential = call(
        &f,
        &router,
        Method::POST,
        "/api/v1/provider-credentials",
        Some(&json!({
            "name":"stopped-provider", "base_url":"http://127.0.0.1:9/v1", "api_key":"sk-fake-stop"
        })),
        StatusCode::CREATED,
    )
    .await;
    let target = json!({"kind":"chat_completion", "provider_credential_id":credential["id"], "model":"fake",
        "messages":[{"role":"user", "content":"{{inputs.q}}"}]});
    let created = call(
        &f,
        &router,
        Method::POST,
        "/api/v1/experiments",
        Some(&json!({"dataset_id":dataset_id, "name":"stopped", "target":target, "max_concurrency":1})),
        StatusCode::ACCEPTED,
    )
    .await;
    assert_eq!(created["progress"]["stop_reason"], Value::Null);
    let id = created["id"].as_str().unwrap().to_owned();
    let planned = created["progress"]["planned_runs"].as_u64().unwrap();
    assert!(planned > 1);
    call(
        &f,
        &router,
        Method::DELETE,
        &format!("/api/v1/datasets/{dataset_id}"),
        None,
        StatusCode::NO_CONTENT,
    )
    .await;
    orrery_eval::runner::ExperimentRunner::new(f.pg.meta.clone(), queue)
        .tick()
        .await
        .unwrap();
    let read = call(
        &f,
        &router,
        Method::GET,
        &format!("/api/v1/experiments/{id}"),
        None,
        StatusCode::OK,
    )
    .await;
    let progress = &read["progress"];
    assert_eq!(progress["state"], "finished", "{progress}");
    assert_eq!(progress["stop_reason"], "dataset_deleted");
    assert_eq!(progress["pending_runs"], 0);
    assert_eq!(progress["targets"]["failed"], planned);
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn progress_names_the_deleted_dataset_when_every_item_had_a_job() {
    let f = Fixture::new().await;
    let state = f
        .state(orrery_api::ApiConfig::default())
        .with_byok(support::local_byok());
    let queue = state.queue().clone();
    let router = orrery_api::router(state);
    let (dataset_id, _) = dataset(&f, &router, &[2]).await;
    let body = runner_body(&f, &router, &dataset_id, "all-queued").await;
    let created = call(
        &f,
        &router,
        Method::POST,
        "/api/v1/experiments",
        Some(&body),
        StatusCode::ACCEPTED,
    )
    .await;
    let id = created["id"].as_str().unwrap().to_owned();
    let planned = created["progress"]["planned_runs"].clone();
    call(
        &f,
        &router,
        Method::DELETE,
        &format!("/api/v1/datasets/{dataset_id}"),
        None,
        StatusCode::NO_CONTENT,
    )
    .await;
    orrery_eval::runner::ExperimentRunner::new(f.pg.meta.clone(), queue)
        .tick()
        .await
        .unwrap();
    let read = call(
        &f,
        &router,
        Method::GET,
        &format!("/api/v1/experiments/{id}"),
        None,
        StatusCode::OK,
    )
    .await;
    let progress = &read["progress"];
    assert_eq!(progress["state"], "finished", "{progress}");
    assert_eq!(progress["stop_reason"], "dataset_deleted");
    assert_eq!(progress["targets"]["failed"], planned);
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn retrying_an_experiment_of_a_deleted_dataset_is_a_conflict() {
    let f = Fixture::new().await;
    let state = f
        .state(orrery_api::ApiConfig::default())
        .with_byok(support::local_byok());
    let queue = state.queue().clone();
    let router = orrery_api::router(state);
    let (dataset_id, _) = dataset(&f, &router, &[2]).await;
    let mut experiments = Vec::new();
    for name in ["stops-first", "stays-running"] {
        let body = runner_body(&f, &router, &dataset_id, name).await;
        let created = call(
            &f,
            &router,
            Method::POST,
            "/api/v1/experiments",
            Some(&body),
            StatusCode::ACCEPTED,
        )
        .await;
        experiments.push(created["id"].as_str().unwrap().to_owned());
    }
    call(
        &f,
        &router,
        Method::DELETE,
        &format!("/api/v1/datasets/{dataset_id}"),
        None,
        StatusCode::NO_CONTENT,
    )
    .await;
    // One still running, before any tick saw the deletion.
    let uri = format!("/api/v1/experiments/{}", experiments[1]);
    let read = call(&f, &router, Method::GET, &uri, None, StatusCode::OK).await;
    assert_eq!(read["progress"]["state"], "running");
    let retry = format!("{uri}/retry");
    let running = call(
        &f,
        &router,
        Method::POST,
        &retry,
        None,
        StatusCode::CONFLICT,
    )
    .await;
    assert!(
        running["error"]["message"]
            .as_str()
            .unwrap()
            .contains("dataset")
    );

    // One finished by the tick: the retry neither reopens nor changes it.
    orrery_eval::runner::ExperimentRunner::new(f.pg.meta.clone(), queue)
        .tick()
        .await
        .unwrap();
    let uri = format!("/api/v1/experiments/{}", experiments[0]);
    let read = call(&f, &router, Method::GET, &uri, None, StatusCode::OK).await;
    assert_eq!(read["progress"]["state"], "finished");
    call(
        &f,
        &router,
        Method::POST,
        &format!("{uri}/retry"),
        None,
        StatusCode::CONFLICT,
    )
    .await;
    let again = call(&f, &router, Method::GET, &uri, None, StatusCode::OK).await;
    assert_eq!(again["progress"], read["progress"]);
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn deleting_a_running_experiments_credential_names_its_blockers() {
    let f = Fixture::new().await;
    let router = orrery_api::router(
        f.state(orrery_api::ApiConfig::default())
            .with_byok(support::local_byok()),
    );
    let (dataset_id, _) = dataset(&f, &router, &[2]).await;
    let body = runner_body(&f, &router, &dataset_id, "blocker").await;
    let credential = body["target"]["provider_credential_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut blockers = Vec::new();
    for i in 0..11 {
        let mut body = body.clone();
        body["name"] = json!(format!("blocker-{i}"));
        let created = call(
            &f,
            &router,
            Method::POST,
            "/api/v1/experiments",
            Some(&body),
            StatusCode::ACCEPTED,
        )
        .await;
        blockers.push(created["id"].as_str().unwrap().to_owned());
    }
    let uri = format!("/api/v1/provider-credentials/{credential}");
    let refused = call(
        &f,
        &router,
        Method::DELETE,
        &uri,
        None,
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(refused["error"]["code"], "conflict", "{refused}");
    let named = refused["error"]["details"]["experiment_ids"]
        .as_array()
        .unwrap();
    assert_eq!(named.len(), 10, "{refused}");
    assert!(
        named
            .iter()
            .all(|id| blockers.contains(&id.as_str().unwrap().to_owned()))
    );

    for id in &blockers {
        call(
            &f,
            &router,
            Method::POST,
            &format!("/api/v1/experiments/{id}/cancel"),
            None,
            StatusCode::OK,
        )
        .await;
    }
    call(
        &f,
        &router,
        Method::DELETE,
        &uri,
        None,
        StatusCode::NO_CONTENT,
    )
    .await;
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn native_runner_validates_references_and_isolates_its_lifecycle_by_workspace() {
    let f = Fixture::new().await;
    let router = orrery_api::router(
        f.state(orrery_api::ApiConfig::default())
            .with_byok(support::local_byok()),
    );
    let (dataset_id, _) = dataset(&f, &router, &[3]).await;
    let credential = call(
        &f,
        &router,
        Method::POST,
        "/api/v1/provider-credentials",
        Some(&json!({
            "name":"runner-provider", "base_url":"http://127.0.0.1:9/v1", "api_key":"sk-fake-runner"
        })),
        StatusCode::CREATED,
    )
    .await;
    let target = json!({"kind":"chat_completion", "provider_credential_id":credential["id"], "model":"fake",
        "messages":[{"role":"user", "content":"{{inputs.q}}"}]});
    let body =
        json!({"dataset_id":dataset_id, "name":"native", "target":target, "max_concurrency":1});
    let created = call(
        &f,
        &router,
        Method::POST,
        "/api/v1/experiments",
        Some(&body),
        StatusCode::ACCEPTED,
    )
    .await;
    assert_eq!(created["runner"], "orrery");
    assert_eq!(created["dataset_version"], 1);
    assert_eq!(created["progress"]["pending_runs"], 2);
    let id = created["id"].as_str().unwrap();
    let workspace =
        f.pg.meta
            .workspaces()
            .create(f.organization, "runner-other")
            .await
            .unwrap();
    #[allow(clippy::disallowed_methods)]
    let other_scope = workspace.scope();
    let key =
        f.pg.meta
            .api_keys()
            .create(&other_scope, "other", None)
            .await
            .unwrap();
    let other_key = key.key.expose();
    for (method, uri, body) in [
        (Method::GET, format!("/api/v1/experiments/{id}"), None),
        (
            Method::POST,
            format!("/api/v1/experiments/{id}/cancel"),
            None,
        ),
        (
            Method::POST,
            format!("/api/v1/experiments/{id}/retry"),
            None,
        ),
        (
            Method::POST,
            "/api/v1/experiments".to_owned(),
            Some(body.clone()),
        ),
        (
            Method::POST,
            "/api/v1/experiments/compare".to_owned(),
            Some(json!({"experiment_ids":[id]})),
        ),
    ] {
        let response = send(
            &router,
            request(method, &uri, Some(other_key.as_str()), body.as_ref()),
        )
        .await;
        assert_eq!(response.status, StatusCode::NOT_FOUND);
    }
    let foreign = send(&router, request(Method::POST, "/api/v1/provider-credentials", Some(other_key.as_str()), Some(&json!({
        "name":"foreign-provider", "base_url":"http://127.0.0.1:9/v1", "api_key":"sk-fake-other"
    })))).await;
    assert_eq!(foreign.status, StatusCode::CREATED);
    let mut cross = body.clone();
    cross["target"]["provider_credential_id"] = foreign.body["id"].clone();
    call(
        &f,
        &router,
        Method::POST,
        "/api/v1/experiments",
        Some(&cross),
        StatusCode::NOT_FOUND,
    )
    .await;
    for (field, value) in [
        ("max_concurrency", json!(0)),
        ("max_concurrency", json!(101)),
        ("repetitions", json!(11)),
        ("dataset_version", json!(0)),
    ] {
        let mut invalid = body.clone();
        invalid[field] = value;
        call(
            &f,
            &router,
            Method::POST,
            "/api/v1/experiments",
            Some(&invalid),
            StatusCode::BAD_REQUEST,
        )
        .await;
    }
    let mut empty = body.clone();
    empty["name"] = json!("empty");
    empty["splits"] = json!(["absent"]);
    let empty = call(
        &f,
        &router,
        Method::POST,
        "/api/v1/experiments",
        Some(&empty),
        StatusCode::ACCEPTED,
    )
    .await;
    assert_eq!(empty["status"], "finished");
    assert_eq!(empty["progress"]["planned_runs"], 0);
    call(
        &f,
        &router,
        Method::POST,
        &format!("/api/v1/experiments/{id}/cancel"),
        None,
        StatusCode::OK,
    )
    .await;
    let jobs = call(
        &f,
        &router,
        Method::GET,
        &format!("/api/v1/jobs?experiment_id={id}"),
        None,
        StatusCode::OK,
    )
    .await;
    let job = jobs["items"][0]["id"].as_str().unwrap();
    call(
        &f,
        &router,
        Method::POST,
        &format!("/api/v1/jobs/{job}/retry"),
        None,
        StatusCode::CONFLICT,
    )
    .await;
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs isolated containers: just security limits"]
async fn lim051_status_thresholds_are_derived_through_the_api() {
    use orrery_core::ids::{EventId, ProjectId, RequestId, TraceId};
    use orrery_core::run::{EventKind, EventSource, RunEvent, RunFields, RunIdentity};
    use orrery_core::time::Timestamp;
    use orrery_storage::{Storage, WriteBatch};
    let f = Fixture::new().await;
    let router = f.router();
    let (dataset_id, _) = dataset(&f, &router, &[1]).await;
    for (open, boundary) in [(false, 300), (true, 3600)] {
        for delta in [-1, 0, 1] {
            let name = format!("status-{open}-{delta}");
            let id = experiment(&f, &router, &name, &dataset_id, json!({})).await;
            let project: ProjectId = id.parse().unwrap();
            // Explicit historical fixture timestamps; no process/DB clock is changed.
            sqlx::query(
                "UPDATE projects SET created_at = now() - interval '2 hours' WHERE id = $1",
            )
            .bind(project.as_uuid())
            .execute(f.pg.meta.pool())
            .await
            .unwrap();
            let received = Timestamp::now().saturating_add_micros(-(boundary + delta) * 1_000_000);
            let run = RunId::new_v7();
            let event = RunEvent {
                identity: RunIdentity {
                    workspace_id: f.scope.workspace_id(),
                    project_id: project,
                    run_id: run,
                    trace_id: TraceId::from_uuid(run.as_uuid()),
                    start_time: received,
                },
                event_id: EventId::derive(RequestId::new_v7(), 0),
                request_id: RequestId::new_v7(),
                seq: 1,
                kind: EventKind::Start,
                event_time: received,
                received_at: received,
                source: EventSource::Langsmith,
                fields: RunFields {
                    name: Some(name),
                    end_time: (!open).then_some(received),
                    ..RunFields::default()
                },
            };
            f.ch.storage
                .write(WriteBatch::of_events(f.scope, vec![event]))
                .await
                .unwrap();
            let before: String =
                sqlx::query_scalar("SELECT row_to_json(p)::text FROM projects p WHERE id = $1")
                    .bind(project.as_uuid())
                    .fetch_one(f.pg.meta.pool())
                    .await
                    .unwrap();
            let read = call(
                &f,
                &router,
                Method::GET,
                &format!("/api/v1/experiments/{id}"),
                None,
                StatusCode::OK,
            )
            .await;
            assert_eq!(
                read["status"],
                if delta < 0 { "running" } else { "finished" }
            );
            let after: String =
                sqlx::query_scalar("SELECT row_to_json(p)::text FROM projects p WHERE id = $1")
                    .bind(project.as_uuid())
                    .fetch_one(f.pg.meta.pool())
                    .await
                    .unwrap();
            assert_eq!(before, after);
            assert_eq!(
                f.ch.storage
                    .get_run(&f.scope, run, None)
                    .await
                    .unwrap()
                    .unwrap()
                    .summary
                    .event_count,
                1
            );
        }
    }
    f.drop().await;
}

/// A native experiment of `name` on `dataset`, with a credential of its own.
async fn runner_body(f: &Fixture, router: &Router, dataset: &str, name: &str) -> Value {
    let credential = call(
        f,
        router,
        Method::POST,
        "/api/v1/provider-credentials",
        Some(&json!({
            "name": format!("runner-{name}"), "base_url": "http://127.0.0.1:9/v1",
            "api_key": "sk-fake-runner"
        })),
        StatusCode::CREATED,
    )
    .await;
    let target = json!({"kind": "chat_completion", "model": "fixture",
        "provider_credential_id": credential["id"],
        "messages": [{"role": "user", "content": "{{inputs.q}}"}]});
    json!({"dataset_id": dataset, "name": name, "target": target})
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_taken_experiment_name_is_a_conflict_and_keeps_the_first_experiment() {
    let f = Fixture::new().await;
    let router = orrery_api::router(
        f.state(orrery_api::ApiConfig::default())
            .with_byok(support::local_byok()),
    );
    let (dataset_id, _) = dataset(&f, &router, &[2]).await;
    let mut body = runner_body(&f, &router, &dataset_id, "taken").await;
    let post = async |body: &Value, status| {
        call(
            &f,
            &router,
            Method::POST,
            "/api/v1/experiments",
            Some(body),
            status,
        )
        .await
    };
    let first = post(&body, StatusCode::ACCEPTED).await;
    let refused = post(&body, StatusCode::CONFLICT).await;
    assert_eq!(refused["error"]["code"], "conflict");
    let uri = format!("/api/v1/experiments?dataset_id={dataset_id}");
    let listed = call(&f, &router, Method::GET, &uri, None, StatusCode::OK).await;
    let items = listed["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["id"], first["id"]);
    // The dataset's name plus a random suffix never clashes.
    body.as_object_mut().unwrap().remove("name");
    let named = post(&body, StatusCode::ACCEPTED).await;
    assert_ne!(named["name"], first["name"]);
    let default = post(&body, StatusCode::ACCEPTED).await;
    assert_ne!(default["name"], named["name"]);
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn runner_and_sdk_experiments_list_and_compare_on_one_dataset() {
    let f = Fixture::new().await;
    let router = orrery_api::router(
        f.state(orrery_api::ApiConfig::default())
            .with_byok(support::local_byok()),
    );
    let (dataset_id, versions) = dataset(&f, &router, &[2]).await;
    let mut examples = versions[0].clone();
    examples.sort_by_key(|e| e.parse::<uuid::Uuid>().unwrap());
    let body = runner_body(&f, &router, &dataset_id, "exp-runner").await;
    let created = call(
        &f,
        &router,
        Method::POST,
        "/api/v1/experiments",
        Some(&body),
        StatusCode::ACCEPTED,
    )
    .await;
    let native = created["id"].as_str().unwrap().to_owned();
    let sdk = experiment(&f, &router, "exp-sdk", &dataset_id, json!({})).await;
    let mut posts = Vec::new();
    target_run(
        "exp-runner",
        &examples[0],
        30,
        Some("native"),
        10,
        &mut posts,
    );
    target_run("exp-sdk", &examples[0], 20, Some("sdk"), 10, &mut posts);
    target_run(
        "exp-sdk",
        &examples[1],
        10,
        Some("only-sdk"),
        10,
        &mut posts,
    );
    f.ingest_batch(&router, &json!({"post": posts})).await;

    let uri = format!("/api/v1/experiments?dataset_id={dataset_id}");
    let listed = call(&f, &router, Method::GET, &uri, None, StatusCode::OK).await;
    let runner_of = |id: &str| {
        let items = listed["items"].as_array().unwrap();
        let item = items.iter().find(|item| item["id"] == id).unwrap();
        item["runner"].as_str().map(str::to_owned)
    };
    assert_eq!(runner_of(&native).as_deref(), Some("orrery"));
    assert_eq!(runner_of(&sdk).as_deref(), Some("sdk"));

    let page = call(
        &f,
        &router,
        Method::POST,
        "/api/v1/experiments/compare",
        Some(&json!({"experiment_ids": [native, sdk]})),
        StatusCode::OK,
    )
    .await;
    assert_eq!(page["dataset_id"], dataset_id);
    let row = |example: &str| {
        let rows = page["rows"].as_array().unwrap();
        rows.iter()
            .find(|row| row["example_id"] == example)
            .unwrap()
            .clone()
    };
    let both = row(&examples[0]);
    let answer = |row: &Value, id: &str| row["results"][id][0]["outputs_preview"].clone();
    assert!(answer(&both, &native).as_str().unwrap().contains("native"));
    assert!(answer(&both, &sdk).as_str().unwrap().contains("sdk"));
    let alone = row(&examples[1]);
    assert!(answer(&alone, &sdk).as_str().unwrap().contains("only-sdk"));
    assert!(
        alone["results"][&native]
            .as_array()
            .is_none_or(Vec::is_empty)
    );
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn three_experiments_on_two_versions_compare_at_the_newest_with_chosen_keys() {
    let f = Fixture::new().await;
    let router = f.router();
    let (dataset_id, versions) = dataset(&f, &router, &[1]).await;
    let example = versions[0][0].clone();
    let first = experiment(&f, &router, "exp-old", &dataset_id, json!({})).await;
    // Version 2 changes the example the first experiment ran on.
    call(
        &f,
        &router,
        Method::PATCH,
        &format!("/langsmith/examples/{example}"),
        Some(&json!({"inputs": {"q": "rewritten"}})),
        StatusCode::OK,
    )
    .await;
    let second = experiment(&f, &router, "exp-new", &dataset_id, json!({})).await;
    let third = experiment(&f, &router, "exp-newer", &dataset_id, json!({})).await;
    let mut posts = Vec::new();
    let runs = [
        target_run("exp-old", &example, 30, Some("old"), 1, &mut posts),
        target_run("exp-new", &example, 20, Some("new"), 1, &mut posts),
        target_run("exp-newer", &example, 10, Some("newer"), 1, &mut posts),
    ];
    f.ingest_batch(&router, &json!({"post": posts})).await;
    for run in runs {
        for key in ["kept", "left-out"] {
            call(
                &f,
                &router,
                Method::POST,
                "/langsmith/feedback",
                Some(&json!({"id": uuid::Uuid::new_v4().to_string(),
                    "run_id": run.to_string(), "trace_id": run.to_string(),
                    "key": key, "score": 1})),
                StatusCode::OK,
            )
            .await;
        }
    }
    let ids = [first.clone(), second.clone(), third.clone()];
    let page = call(
        &f,
        &router,
        Method::POST,
        "/api/v1/experiments/compare",
        Some(&json!({"experiment_ids": ids, "feedback_keys": ["kept"]})),
        StatusCode::OK,
    )
    .await;
    assert_eq!(page["dataset_version"], 2);
    let row = &page["rows"][0];
    assert!(
        row["inputs_preview"]
            .as_str()
            .unwrap()
            .contains("rewritten"),
        "{row}"
    );
    for (id, answer) in [(&first, "old"), (&second, "new"), (&third, "newer")] {
        let result = &row["results"][id][0];
        assert!(
            result["outputs_preview"].as_str().unwrap().contains(answer),
            "{result}"
        );
        let feedback = result["feedback"].as_object().unwrap();
        assert_eq!(
            feedback.keys().map(String::as_str).collect::<Vec<_>>(),
            ["kept"]
        );
    }
    f.drop().await;
}

/// The worker's lease of the runner's jobs in the read-order test.
fn runner_lease() -> orrery_queue::LeaseRequest {
    use orrery_core::job::JobKind;
    orrery_queue::LeaseRequest {
        holder: orrery_queue::Holder::new("token", "worker").unwrap(),
        kinds: vec![
            JobKind::new(JobKind::RUN_EXPERIMENT_TARGET).unwrap(),
            JobKind::new(JobKind::EVALUATE_RUN).unwrap(),
        ],
        max_jobs: 1,
        lease_for: std::time::Duration::from_secs(60),
        wait: std::time::Duration::ZERO,
    }
}

/// The fence of a job leased with [`runner_lease`].
fn runner_fence(job: &orrery_queue::Job) -> orrery_queue::Fence {
    orrery_queue::Fence {
        job_id: job.id,
        holder: runner_lease().holder,
        attempt: job.attempts,
    }
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn an_experiment_read_as_finished_holds_its_last_evaluations_feedback() {
    // The experiment read, the list and the comparison each read the
    // runner state (Postgres) and the aggregates (ClickHouse). The last
    // evaluation job of an experiment writes its feedback, then completes,
    // which finishes the runner. Here that happens while each request
    // waits for the runner table, which the test holds locked: an answer
    // may say `running` or `finished`, but `finished` with the feedback
    // missing from its statistics is the volume lane's read skew (fixed in
    // 34c1c65e by reading the runner state before the aggregates).
    use orrery_core::ids::ProjectId;
    use orrery_core::runner::RunnerState;
    use orrery_meta::ExperimentRunners;

    let f = Fixture::new().await;
    let state = f
        .state(orrery_api::ApiConfig::default())
        .with_byok(support::local_byok());
    let queue = state.queue().clone();
    let runner = orrery_eval::runner::ExperimentRunner::new(f.pg.meta.clone(), queue.clone());
    let router = orrery_api::router(state);
    let (dataset_id, versions) = dataset(&f, &router, &[1]).await;
    let example = versions[0][0].clone();
    let evaluator = call(
        &f,
        &router,
        Method::POST,
        "/api/v1/evaluators",
        Some(
            &json!({"name": "last-word", "kind": "code", "feedback_keys": ["score"],
            "config": {"timeout_seconds": 5, "memory_mb": 128,
                "source": "def evaluate(run, example): return {'key': 'score', 'score': 1}"}}),
        ),
        StatusCode::CREATED,
    )
    .await;

    for read in ["get", "list", "compare"] {
        let name = format!("read-order-{read}");
        let mut body = runner_body(&f, &router, &dataset_id, &name).await;
        body["evaluator_ids"] = json!([evaluator["id"]]);
        body["max_concurrency"] = json!(1);
        let created = call(
            &f,
            &router,
            Method::POST,
            "/api/v1/experiments",
            Some(&body),
            StatusCode::ACCEPTED,
        )
        .await;
        let id = created["id"].as_str().unwrap().to_owned();
        assert_eq!(created["progress"]["planned_runs"], 1, "{created}");
        runner.tick().await.unwrap();

        // The target: its run is stored, then its job completes, which
        // enqueues the evaluation.
        let leased = queue.lease(&runner_lease()).await.unwrap();
        assert_eq!(leased.len(), 1);
        let target = &leased[0].job;
        let run_id = target.payload["run_id"].as_str().unwrap().to_owned();
        let mut root = support::root_run(
            run_id.parse().unwrap(),
            support::ago(1),
            &name,
            "target",
            "chain",
        );
        root["reference_example_id"] = json!(example);
        let root = support::ended(root, 10, &json!({"output": "ok"}), None);
        f.ingest_batch(&router, &json!({"post": [root]})).await;
        runner
            .complete(&runner_fence(target), &json!({"run_id": run_id}))
            .await
            .unwrap();
        let leased = queue.lease(&runner_lease()).await.unwrap();
        assert_eq!(leased.len(), 1);
        let evaluation = leased[0].job.clone();

        let read_experiment = async |router: Router| match read {
            "get" => {
                let uri = format!("/api/v1/experiments/{id}");
                call(&f, &router, Method::GET, &uri, None, StatusCode::OK).await
            }
            "list" => {
                let uri = format!("/api/v1/experiments?dataset_id={dataset_id}");
                let page = call(&f, &router, Method::GET, &uri, None, StatusCode::OK).await;
                let items = page["items"].as_array().unwrap();
                let item = items.iter().find(|item| item["id"] == id.as_str());
                item.unwrap().clone()
            }
            _ => {
                let body = json!({"experiment_ids": [id]});
                let uri = "/api/v1/experiments/compare";
                let page = call(&f, &router, Method::POST, uri, Some(&body), StatusCode::OK).await;
                page["experiments"][0].clone()
            }
        };

        // The request waits for the runner table; meanwhile the last
        // evaluation writes its feedback and completes, finishing the
        // runner, in the transaction that holds the lock.
        let mut locked = f.pg.meta.pool().begin().await.unwrap();
        sqlx::query("LOCK TABLE experiment_runners IN ACCESS EXCLUSIVE MODE")
            .execute(&mut *locked)
            .await
            .unwrap();
        let first = read_experiment(router.clone());
        let step = async {
            let waiting = "SELECT count(*) FROM pg_stat_activity \
                 WHERE datname = current_database() AND wait_event_type = 'Lock'";
            let mut observer = f.pg.meta.pool().acquire().await.unwrap();
            let mut blocked = false;
            for _ in 0..1_000 {
                let count: i64 = sqlx::query_scalar(waiting)
                    .fetch_one(&mut *observer)
                    .await
                    .unwrap();
                if count > 0 {
                    blocked = true;
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            assert!(
                blocked,
                "{read}: the request never waited for the runner table"
            );
            drop(observer);
            let feedback = json!({"run_id": run_id, "key": "score", "score": 1});
            let written = call(
                &f,
                &router,
                Method::POST,
                "/langsmith/feedback",
                Some(&feedback),
                StatusCode::OK,
            )
            .await;
            let fence = runner_fence(&evaluation);
            queue
                .prepare_completion_with(&mut locked, &f.scope, &fence, &[])
                .await
                .unwrap();
            queue
                .complete_with(
                    &mut locked,
                    &fence,
                    &json!({"feedback_ids": [written["id"]]}),
                )
                .await
                .unwrap();
            let project: ProjectId = id.parse().unwrap();
            ExperimentRunners::set_state_with(
                &mut locked,
                &f.scope,
                project,
                RunnerState::Finished,
            )
            .await
            .unwrap();
            locked.commit().await.unwrap();
        };
        let (first, ()) = tokio::join!(first, step);
        if first["status"] == "finished" {
            assert_eq!(
                first["aggregates"]["feedback_stats"]["score"]["n"], 1,
                "{read}: finished without its feedback: {first}"
            );
        }
        // Read again, it is finished and complete.
        let again = read_experiment(router.clone()).await;
        assert_eq!(again["status"], "finished", "{read}: {again}");
        assert_eq!(
            again["aggregates"]["feedback_stats"]["score"]["n"], 1,
            "{read}: {again}"
        );
    }
    f.drop().await;
}
