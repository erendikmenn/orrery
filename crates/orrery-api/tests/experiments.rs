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
use serde_json::{Value, json};
use support::{Fixture, request, send};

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
