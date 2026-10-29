//! API-015: native query endpoints require finite time bounds.
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::too_many_lines)]

mod support;

use axum::http::{Method, StatusCode};
use orrery_core::ids::RunId;
use serde_json::json;
use support::{Fixture, request, send};

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_unbounded_run_thread_and_stats_queries_are_refused() {
    let f = Fixture::new().await;
    let app = f.router();
    let key = Some(f.key.as_str());
    let id = RunId::new_v7();
    let mut run = support::root_run(id, support::ago(60), "bounded", "run", "chain");
    run["extra"] = json!({"metadata": {"thread_id": "conversation"}});
    f.ingest_batch(
        &app,
        &json!({"post": [support::ended(run, 10, &json!({"ok": true}), None)]}),
    )
    .await;
    let project =
        f.pg.meta
            .projects()
            .get_by_name(&f.scope, "bounded")
            .await
            .unwrap()
            .unwrap();
    let range =
        json!({"from": support::ago(120).to_rfc3339(), "to": support::ago(-1).to_rfc3339()});
    let thread_path = format!("/api/v1/projects/{}/threads/query", project.id);
    for (path, valid) in [
        (
            "/api/v1/runs/query".to_owned(),
            json!({"project_ids": [project.id], "time_range": range}),
        ),
        (thread_path, json!({"time_range": range})),
    ] {
        let accepted = send(&app, request(Method::POST, &path, key, Some(&valid))).await;
        assert_eq!(accepted.status, StatusCode::OK);
        assert_eq!(accepted.body["items"].as_array().unwrap().len(), 1);
        if path == "/api/v1/runs/query" {
            assert_eq!(accepted.body["items"][0]["id"], json!(id));
        } else {
            assert_eq!(accepted.body["items"][0]["thread_id"], "conversation");
        }
        for bad_range in [
            None,
            Some(json!(null)),
            Some(json!({"from": range["from"]})),
            Some(json!({"to": range["to"]})),
        ] {
            let mut invalid = valid.clone();
            invalid.as_object_mut().unwrap().remove("time_range");
            if let Some(value) = bad_range {
                invalid["time_range"] = value;
            }
            let refused = send(&app, request(Method::POST, &path, key, Some(&invalid))).await;
            assert_eq!(refused.status, StatusCode::BAD_REQUEST);
            assert_eq!(refused.body["error"]["code"], "invalid_request");
            assert!(refused.body["error"]["message"].is_string());
        }
        let after = send(&app, request(Method::POST, &path, key, Some(&valid))).await;
        assert_eq!(after.body, accepted.body);
    }
    let stats = format!("/api/v1/projects/{}/stats", project.id);
    let from = support::ago(120).to_rfc3339();
    let to = support::ago(-1).to_rfc3339();
    let accepted = send(
        &app,
        request(
            Method::GET,
            &format!("{stats}?from={from}&to={to}"),
            key,
            None,
        ),
    )
    .await;
    assert_eq!(accepted.status, StatusCode::OK);
    assert_eq!(accepted.body["totals"]["run_count"], 1);
    for query in [String::new(), format!("?from={from}"), format!("?to={to}")] {
        let refused = send(
            &app,
            request(Method::GET, &format!("{stats}{query}"), key, None),
        )
        .await;
        assert_eq!(refused.status, StatusCode::BAD_REQUEST);
        assert_eq!(refused.body["error"]["code"], "invalid_request");
        assert!(refused.body["error"]["message"].is_string());
    }
    let stored = send(
        &app,
        request(Method::GET, &format!("/api/v1/runs/{id}"), key, None),
    )
    .await;
    assert_eq!(stored.body["name"], "run");
    assert_eq!(stored.body["outputs"]["value"], json!({"ok":true}));
    f.drop().await;
}
