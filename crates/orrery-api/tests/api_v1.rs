//! The orrery API (`/api/v1`, `api/openapi.yaml`) over HTTP, against real
//! ClickHouse and Postgres.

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

use axum::http::{Method, StatusCode};
use orrery_core::feedback::{NewFeedback, Score};
use orrery_core::ids::{FeedbackId, RunId};
use orrery_core::time::Timestamp;
use orrery_storage::Storage as _;
use serde_json::{Value, json};
use support::{Fixture, request, send};

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn unknown_paths_methods_and_later_endpoints_answer_with_error_bodies() {
    let f = Fixture::new().await;
    let router = f.router();
    let key = Some(f.key.as_str());

    let answer = send(&router, request(Method::GET, "/api/v1/nope", key, None)).await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
    assert_eq!(answer.body["error"]["code"], "not_found");

    let answer = send(
        &router,
        request(Method::PUT, "/api/v1/runs/query", key, None),
    )
    .await;
    assert_eq!(answer.status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(answer.body["error"]["code"], "method_not_allowed");

    for (method, path) in orrery_api::v1::operations()
        .into_iter()
        .filter(|op| !op.implemented)
        .map(|op| (op.method, op.path))
    {
        let uri = format!("{}{}", orrery_api::v1::PREFIX, path.replace(['{', '}'], ""));
        let answer = send(&router, request(method.clone(), &uri, key, None)).await;
        assert_eq!(
            answer.status,
            StatusCode::NOT_IMPLEMENTED,
            "{method} {path}"
        );
        assert_eq!(
            answer.body["error"]["code"], "not_implemented",
            "{method} {path}"
        );
        assert!(answer.body["error"]["message"].is_string());
    }
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn api_keys_see_their_workspace_and_local_mode_the_organization() {
    let f = Fixture::new().await;
    let router = f.router();
    let key = Some(f.key.as_str());
    let own = f.scope.workspace_id().to_string();
    let other =
        f.pg.meta
            .workspaces()
            .create(f.organization, "second")
            .await
            .unwrap();

    let answer = send(
        &router,
        request(Method::GET, "/api/v1/workspaces", key, None),
    )
    .await;
    assert_eq!(answer.status, StatusCode::OK);
    let items = answer.body["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["id"], own);
    assert_eq!(items[0]["organization_id"], f.organization.to_string());

    let uri = |id: &str| format!("/api/v1/workspaces/{id}");
    let answer = send(&router, request(Method::GET, &uri(&own), key, None)).await;
    assert_eq!(
        (answer.status, &answer.body["id"]),
        (StatusCode::OK, &json!(own))
    );
    for missing in [other.id.to_string(), "not-a-uuid".to_owned()] {
        let answer = send(&router, request(Method::GET, &uri(&missing), key, None)).await;
        assert_eq!(answer.status, StatusCode::NOT_FOUND, "{missing}");
    }
    let rename = json!({"name": "renamed"});
    let answer = send(
        &router,
        request(Method::PATCH, &uri(&own), key, Some(&rename)),
    )
    .await;
    assert_eq!(
        (answer.status, &answer.body["name"]),
        (StatusCode::OK, &json!("renamed"))
    );
    let taken = json!({"name": "second"});
    let answer = send(
        &router,
        request(Method::PATCH, &uri(&own), key, Some(&taken)),
    )
    .await;
    assert_eq!(answer.status, StatusCode::CONFLICT);
    let answer = send(
        &router,
        request(Method::PATCH, &uri(&own), key, Some(&json!({}))),
    )
    .await;
    assert_eq!(answer.body["name"], "renamed");
    let answer = send(
        &router,
        request(Method::PATCH, &uri(&own), key, Some(&json!({"name": ""}))),
    )
    .await;
    assert_eq!(answer.status, StatusCode::BAD_REQUEST);
    let create = json!({"name": "third"});
    let answer = send(
        &router,
        request(Method::POST, "/api/v1/workspaces", key, Some(&create)),
    )
    .await;
    assert_eq!(answer.status, StatusCode::FORBIDDEN);
    // Without a key, outside local mode: 401.
    let answer = send(
        &router,
        request(Method::GET, "/api/v1/workspaces", None, None),
    )
    .await;
    assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
    assert_eq!(answer.body["error"]["code"], "unauthorized");
    f.drop().await;

    let f = Fixture::local().await;
    let router = f.router();
    let answer = send(
        &router,
        request(Method::POST, "/api/v1/workspaces", None, Some(&create)),
    )
    .await;
    assert_eq!(answer.status, StatusCode::CREATED);
    let third = answer.body["id"].as_str().unwrap().to_owned();
    let answer = send(
        &router,
        request(Method::POST, "/api/v1/workspaces", None, Some(&create)),
    )
    .await;
    assert_eq!(answer.status, StatusCode::CONFLICT);
    let answer = send(
        &router,
        request(Method::GET, "/api/v1/workspaces", None, None),
    )
    .await;
    let names: Vec<&str> = answer.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["name"].as_str().unwrap())
        .collect();
    assert_eq!(names.len(), 2);
    assert!(names.contains(&"third"));
    let answer = send(
        &router,
        request(
            Method::PATCH,
            &uri(&third),
            None,
            Some(&json!({"name": "3rd"})),
        ),
    )
    .await;
    assert_eq!(
        (answer.status, &answer.body["name"]),
        (StatusCode::OK, &json!("3rd"))
    );
    // A workspace of another organization stays invisible.
    let stranger = f.pg.meta.organizations().create("other org").await.unwrap();
    let foreign =
        f.pg.meta
            .workspaces()
            .create(stranger.id, "foreign")
            .await
            .unwrap();
    let answer = send(
        &router,
        request(Method::GET, &uri(&foreign.id.to_string()), None, None),
    )
    .await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn projects_are_created_listed_patched_and_deleted() {
    let f = Fixture::new().await;
    let router = f.router();
    let key = Some(f.key.as_str());

    let body = json!({"name": "api project", "description": "d", "metadata": {"team": "x"}});
    let answer = send(
        &router,
        request(Method::POST, "/api/v1/projects", key, Some(&body)),
    )
    .await;
    assert_eq!(answer.status, StatusCode::CREATED, "{}", answer.body);
    let project = answer.body.clone();
    assert_eq!(project["name"], "api project");
    assert_eq!(project["kind"], "tracing");
    assert_eq!(project["metadata"], json!({"team": "x"}));
    assert_eq!(project["workspace_id"], f.scope.workspace_id().to_string());
    assert!(project["last_run_start_time"].is_null());
    let id = project["id"].as_str().unwrap().to_owned();
    let uri = format!("/api/v1/projects/{id}");

    let answer = send(
        &router,
        request(Method::POST, "/api/v1/projects", key, Some(&body)),
    )
    .await;
    assert_eq!(answer.status, StatusCode::CONFLICT);
    for bad in [
        json!({"name": ""}),
        json!({"name": "t", "heartbeat_ttl_seconds": 0}),
        json!({}),
    ] {
        let answer = send(
            &router,
            request(Method::POST, "/api/v1/projects", key, Some(&bad)),
        )
        .await;
        assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{bad}");
        assert!(
            answer.body["error"]["details"]["field"].is_string(),
            "{bad}"
        );
    }
    // Bodies must be JSON.
    let plain = axum::http::Request::post("/api/v1/projects")
        .header("x-api-key", &f.key)
        .header("content-type", "text/plain")
        .body(axum::body::Body::from(r#"{"name": "csrf"}"#))
        .unwrap();
    assert_eq!(
        send(&router, plain).await.status,
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );

    // A run in the project sets last_run_start_time.
    let run = orrery_core::ids::RunId::new_v7();
    let start = support::ago(30);
    f.ingest_batch(
        &router,
        &json!({"post": [support::root_run(run, start, "api project", "r", "chain")]}),
    )
    .await;
    let answer = send(&router, request(Method::GET, &uri, key, None)).await;
    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(answer.body["last_run_start_time"], json!(start));
    assert_eq!(answer.body["created_at"], project["created_at"]);

    // Merge patch: description cleared, metadata replaced, others kept.
    let patch = axum::http::Request::patch(&uri)
        .header("x-api-key", &f.key)
        .header("content-type", "application/merge-patch+json")
        .body(axum::body::Body::from(
            r#"{"description": null, "metadata": {"team": "y"}, "heartbeat_ttl_seconds": 60,
                "end_time": "2026-10-27T10:00:00Z"}"#,
        ))
        .unwrap();
    let answer = send(&router, patch).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert!(answer.body["description"].is_null());
    assert_eq!(answer.body["metadata"], json!({"team": "y"}));
    assert_eq!(answer.body["heartbeat_ttl_seconds"], 60);
    assert_eq!(answer.body["end_time"], "2026-10-27T10:00:00.000000Z");
    assert_eq!(answer.body["name"], "api project");
    let clear = json!({"heartbeat_ttl_seconds": null, "end_time": null, "name": "renamed"});
    let answer = send(&router, request(Method::PATCH, &uri, key, Some(&clear))).await;
    assert!(answer.body["heartbeat_ttl_seconds"].is_null());
    assert!(answer.body["end_time"].is_null());
    assert_eq!(answer.body["metadata"], json!({"team": "y"}));
    let taken = json!({"name": "default"});
    let answer = send(&router, request(Method::PATCH, &uri, key, Some(&taken))).await;
    assert_eq!(answer.status, StatusCode::CONFLICT);

    // Lists: newest first, filtered, paginated.
    for name in ["list a", "list b", "list c"] {
        let body = json!({"name": name});
        send(
            &router,
            request(Method::POST, "/api/v1/projects", key, Some(&body)),
        )
        .await;
    }
    let mut names = Vec::new();
    let mut next = Some("/api/v1/projects?limit=2&name_contains=LIST".to_owned());
    while let Some(uri) = next {
        let answer = send(&router, request(Method::GET, &uri, key, None)).await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
        for item in answer.body["items"].as_array().unwrap() {
            names.push(item["name"].as_str().unwrap().to_owned());
        }
        next = answer.body["next_cursor"]
            .as_str()
            .map(|cursor| format!("/api/v1/projects?limit=2&name_contains=LIST&cursor={cursor}"));
    }
    assert_eq!(names, ["list c", "list b", "list a"]);
    let answer = send(
        &router,
        request(Method::GET, "/api/v1/projects?kind=experiment", key, None),
    )
    .await;
    assert_eq!(answer.body["items"], json!([]));
    let answer = send(&router, request(Method::GET, "/api/v1/projects", key, None)).await;
    let renamed = answer.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "renamed")
        .unwrap();
    assert_eq!(renamed["last_run_start_time"], json!(start));
    for bad in ["kind=other", "limit=0", "limit=x", "cursor=bogus"] {
        let uri = format!("/api/v1/projects?{bad}");
        let answer = send(&router, request(Method::GET, &uri, key, None)).await;
        assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{bad}");
    }

    // Delete: 204, then 404 everywhere.
    let answer = send(&router, request(Method::DELETE, &uri, key, None)).await;
    assert_eq!(answer.status, StatusCode::NO_CONTENT);
    for method in [Method::GET, Method::DELETE] {
        let answer = send(&router, request(method, &uri, key, None)).await;
        assert_eq!(answer.status, StatusCode::NOT_FOUND);
    }
    let answer = send(
        &router,
        request(Method::GET, "/api/v1/projects/nope", key, None),
    )
    .await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn merge_patches_refuse_null_on_non_nullable_fields_and_apply_nothing() {
    let f = Fixture::new().await;
    let router = f.router();
    let key = Some(f.key.as_str());
    let create = async |path: &str, body: Value| {
        let answer = send(&router, request(Method::POST, path, key, Some(&body))).await;
        assert_eq!(answer.status, StatusCode::CREATED, "{}", answer.body);
        answer.body
    };
    let project = create("/api/v1/projects", json!({"name": "null-patch"})).await;
    let dataset = create("/api/v1/datasets", json!({"name": "null-patch"})).await;
    let dataset = format!("/api/v1/datasets/{}", dataset["id"].as_str().unwrap());
    let examples = format!("{dataset}/examples");
    let written = create(&examples, json!({"examples": [{"inputs": {"q": 1}}]})).await;
    let example = format!("{examples}/{}", written["example_ids"][0].as_str().unwrap());
    let project = format!("/api/v1/projects/{}", project["id"].as_str().unwrap());
    let workspaces = send(
        &router,
        request(Method::GET, "/api/v1/workspaces", key, None),
    )
    .await;
    let workspace = format!(
        "/api/v1/workspaces/{}",
        workspaces.body["items"][0]["id"].as_str().unwrap()
    );

    let cases = [
        (&project, "name", json!({"description": "must-not-apply"})),
        (
            &project,
            "metadata",
            json!({"description": "must-not-apply"}),
        ),
        (&dataset, "name", json!({"description": "must-not-apply"})),
        (
            &dataset,
            "metadata",
            json!({"description": "must-not-apply"}),
        ),
        (
            &example,
            "inputs",
            json!({"outputs": {"must": "not-apply"}}),
        ),
        (
            &example,
            "metadata",
            json!({"outputs": {"must": "not-apply"}}),
        ),
        (
            &example,
            "splits",
            json!({"outputs": {"must": "not-apply"}}),
        ),
        (&workspace, "name", json!({})),
    ];
    for (path, field, mut body) in cases {
        let before = send(&router, request(Method::GET, path, key, None)).await;
        assert_eq!(before.status, StatusCode::OK, "{path}");
        body[field] = Value::Null;
        let answer = send(&router, request(Method::PATCH, path, key, Some(&body))).await;
        assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{path} {field}");
        assert_eq!(answer.body["error"]["code"], "invalid_request");
        let after = send(&router, request(Method::GET, path, key, None)).await;
        assert_eq!(after.body, before.body, "{path} {field}");
    }
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn project_stats_count_roots_errors_and_model_usage() {
    let f = Fixture::new().await;
    let router = f.router();
    let key = Some(f.key.as_str());
    let mut posts = Vec::new();
    let mut roots = Vec::new();
    for (i, failed) in [false, true, false].into_iter().enumerate() {
        let root = orrery_core::ids::RunId::new_v7();
        roots.push(root);
        let start = support::ago(600 - i64::try_from(i).unwrap() * 60);
        let root_run = support::root_run(root, start, "stats", "root", "chain");
        let order = root_run["dotted_order"].as_str().unwrap().to_owned();
        let llm = support::child_run(
            &support::Child {
                id: orrery_core::ids::RunId::new_v7(),
                trace: root,
                parent: root,
                parent_order: &order,
                start,
            },
            "stats",
            "llm",
            "llm",
        );
        posts.push(support::ended(llm, 100, &support::usage(6, 4), None));
        let error = failed.then_some("boom");
        posts.push(support::ended(root_run, 200, &json!({"ok": true}), error));
    }
    f.ingest_batch(&router, &json!({ "post": posts })).await;
    let project =
        f.pg.meta
            .projects()
            .get_by_name(&f.scope, "stats")
            .await
            .unwrap()
            .unwrap();
    let range = |from: i64, to: i64| {
        format!(
            "from={}&to={}",
            support::ago(from).to_rfc3339().replace('+', "%2B"),
            support::ago(to).to_rfc3339().replace('+', "%2B"),
        )
    };
    let base = format!("/api/v1/projects/{}/stats", project.id);
    let uri = format!("{base}?{}&interval=15m", range(3_600, -60));
    let answer = send(&router, request(Method::GET, &uri, key, None)).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    let totals = &answer.body["totals"];
    assert_eq!(totals["run_count"], 3);
    assert_eq!(totals["error_count"], 1);
    assert_eq!(totals["total_tokens"], 30);
    assert_eq!(totals["prompt_tokens"], 18);
    assert_eq!(answer.body["interval"], "15m");
    assert_eq!(answer.body["project_id"], project.id.to_string());
    let buckets = answer.body["buckets"].as_array().unwrap();
    assert!(buckets.len() >= 4);
    let counted: u64 = buckets
        .iter()
        .map(|b| b["run_count"].as_u64().unwrap())
        .sum();
    assert_eq!(counted, 3);
    let uri = format!("{base}?{}&root_only=false", range(3_600, -60));
    let answer = send(&router, request(Method::GET, &uri, key, None)).await;
    assert_eq!(answer.body["totals"]["run_count"], 6);
    assert_eq!(answer.body["interval"], "1h");
    assert_eq!(answer.body["feedback_stats"], json!({}));
    assert_eq!(answer.body["project_feedback_stats"], json!({}));

    // Feedback on the runs in the range, and on the project itself.
    let mut entries = Vec::new();
    for (root, score) in roots.iter().zip([1.0, 0.0, 0.5]) {
        let mut entry = NewFeedback::new(FeedbackId::new_v7(), "correctness");
        entry.run_id = Some(*root);
        entry.score = Some(Score::Number(score));
        entries.push(entry);
    }
    let mut summary = NewFeedback::new(FeedbackId::new_v7(), "f1");
    summary.project_id = Some(project.id);
    summary.score = Some(Score::Number(0.8));
    entries.push(summary);
    f.ch.storage
        .create_feedback(&f.scope, entries)
        .await
        .unwrap();
    let answer = send(&router, request(Method::GET, &uri, key, None)).await;
    assert_eq!(answer.body["feedback_stats"]["correctness"]["n"], 3);
    assert_eq!(answer.body["feedback_stats"]["correctness"]["avg"], 0.5);
    assert_eq!(answer.body["project_feedback_stats"]["f1"]["avg"], 0.8);
    // A range that holds the third root only.
    let uri = format!("{base}?{}", range(500, -60));
    let answer = send(&router, request(Method::GET, &uri, key, None)).await;
    assert_eq!(answer.body["feedback_stats"]["correctness"]["n"], 1);
    assert_eq!(answer.body["project_feedback_stats"]["f1"]["n"], 1);

    for bad in [
        String::new(),
        range(60, 3_600),
        format!("{}&interval=2h", range(3_600, 0)),
        format!("{}&interval=1m", range(86_400 * 30, 0)),
        "from=yesterday&to=today".to_owned(),
    ] {
        let uri = format!("{base}?{bad}");
        let answer = send(&router, request(Method::GET, &uri, key, None)).await;
        assert_eq!(
            answer.status,
            StatusCode::BAD_REQUEST,
            "{bad}: {}",
            answer.body
        );
    }
    let uri = format!(
        "/api/v1/projects/{}/stats?{}",
        orrery_core::ids::ProjectId::new_v7(),
        range(3_600, 0)
    );
    let answer = send(&router, request(Method::GET, &uri, key, None)).await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
    f.drop().await;
}

/// Ingests three traces into `project` (a root with an llm child each;
/// the second root fails, the third mentions refunds) and returns the
/// root and child ids in start order.
async fn three_traces(
    f: &Fixture,
    router: &axum::Router,
    project: &str,
) -> Vec<(orrery_core::ids::RunId, orrery_core::ids::RunId)> {
    let mut posts = Vec::new();
    let mut ids = Vec::new();
    for i in 0..3_i64 {
        let root = orrery_core::ids::RunId::new_v7();
        let start = support::ago(900 - i * 60);
        let mut root_run = support::root_run(root, start, project, &format!("root {i}"), "chain");
        if i == 2 {
            root_run["inputs"] = json!({"question": "where is my refund"});
        }
        root_run["tags"] = json!([format!("tag{i}")]);
        root_run["extra"] = json!({"metadata": {"user": format!("u{i}")}});
        let order = root_run["dotted_order"].as_str().unwrap().to_owned();
        let child = orrery_core::ids::RunId::new_v7();
        let llm = support::child_run(
            &support::Child {
                id: child,
                trace: root,
                parent: root,
                parent_order: &order,
                start: start.saturating_add_micros(1_000),
            },
            project,
            "llm",
            "llm",
        );
        posts.push(support::ended(
            llm,
            100 * (i + 1),
            &support::usage(5, 5),
            None,
        ));
        let error = (i == 1).then_some("boom");
        posts.push(support::ended(
            root_run,
            1_000 * (i + 1),
            &json!({"answer": i}),
            error,
        ));
        ids.push((root, child));
    }
    f.ingest_batch(router, &json!({ "post": posts })).await;
    ids
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn runs_are_queried_with_filters_search_sort_and_cursors() {
    let f = Fixture::new().await;
    let router = f.router();
    let key = Some(f.key.as_str());
    let ids = three_traces(&f, &router, "queries").await;
    let project =
        f.pg.meta
            .projects()
            .get_by_name(&f.scope, "queries")
            .await
            .unwrap()
            .unwrap();
    let range = json!({
        "from": support::ago(3_600).to_rfc3339(),
        "to": support::ago(-60).to_rfc3339(),
    });
    let query = |extra: serde_json::Value| {
        let mut body = json!({"project_ids": [project.id.to_string()], "time_range": range});
        for (key, value) in extra.as_object().unwrap() {
            body[key] = value.clone();
        }
        body
    };
    let run_ids = |body: &serde_json::Value| -> Vec<String> {
        body["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|run| run["id"].as_str().unwrap().to_owned())
            .collect()
    };
    let post = |body: serde_json::Value| {
        let router = router.clone();
        async move {
            send(
                &router,
                request(Method::POST, "/api/v1/runs/query", key, Some(&body)),
            )
            .await
        }
    };

    // Every run, newest first, with previews and feedback stats.
    let answer = post(query(json!({}))).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert_eq!(answer.body["items"].as_array().unwrap().len(), 6);
    assert!(answer.body["next_cursor"].is_null());
    let newest = &answer.body["items"][0];
    assert_eq!(newest["id"], ids[2].1.to_string());
    assert_eq!(newest["run_type"], "llm");
    assert_eq!(newest["total_tokens"], 10);
    assert_eq!(newest["feedback_stats"], json!({}));
    let roots = post(query(json!({"root_only": true}))).await;
    assert_eq!(
        run_ids(&roots.body),
        ids.iter()
            .rev()
            .map(|(root, _)| root.to_string())
            .collect::<Vec<_>>()
    );
    let root = &roots.body["items"][1];
    assert_eq!(root["status"], "error");
    assert_eq!(root["error_preview"], "\"boom\"");
    assert_eq!(root["tags"], json!(["tag1"]));
    assert_eq!(root["metadata"], json!({"user": "u1"}));
    assert_eq!(
        root["inputs_preview"],
        "{\"question\":\"what about root 1?\"}"
    );
    assert_eq!(root["is_root"], true);
    assert_eq!(root["latency_ms"], 2_000.0);

    // Filters, search and sorts.
    let failed = post(query(
        json!({"filter": {"op": "eq", "field": "status", "value": "error"}}),
    ))
    .await;
    assert_eq!(run_ids(&failed.body), [ids[1].0.to_string()]);
    let slow = query(json!({
        "filter": {"op": "and", "filters": [
            {"op": "gt", "field": "latency_ms", "value": 150},
            {"op": "eq", "field": "run_type", "value": "llm"},
        ]},
        "sort": {"field": "latency_ms", "direction": "asc"},
    }));
    assert_eq!(
        run_ids(&post(slow).await.body),
        [ids[1].1.to_string(), ids[2].1.to_string()]
    );
    let tagged = post(query(json!({"filter": {"op": "has_tag", "tag": "tag0"}}))).await;
    assert_eq!(run_ids(&tagged.body), [ids[0].0.to_string()]);
    let by_user = post(query(
        json!({"filter": {"op": "metadata", "key": "user", "value": "u2"}}),
    ))
    .await;
    assert_eq!(run_ids(&by_user.body), [ids[2].0.to_string()]);
    let by_id = post(query(
        json!({"filter": {"op": "in", "field": "id", "values": [ids[0].1.to_string()]}}),
    ))
    .await;
    assert_eq!(run_ids(&by_id.body), [ids[0].1.to_string()]);
    let searched = post(query(json!({"search": "REFUND"}))).await;
    assert_eq!(run_ids(&searched.body), [ids[2].0.to_string()]);
    let by_name = post(query(
        json!({"sort": {"field": "name", "direction": "asc"}, "root_only": true}),
    ))
    .await;
    assert_eq!(
        run_ids(&by_name.body),
        ids.iter()
            .map(|(root, _)| root.to_string())
            .collect::<Vec<_>>()
    );

    // Cursor pages cover every run once, in order.
    let mut seen = Vec::new();
    let mut cursor = serde_json::Value::Null;
    loop {
        let answer = post(query(
            json!({"limit": 4, "cursor": cursor, "include_feedback_stats": false}),
        ))
        .await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
        assert!(answer.body["items"][0].get("feedback_stats").is_none());
        seen.extend(run_ids(&answer.body));
        cursor = answer.body["next_cursor"].clone();
        if cursor.is_null() {
            break;
        }
    }
    assert_eq!(seen, run_ids(&post(query(json!({}))).await.body));

    // Invalid queries are 400 naming the field; other workspaces see nothing.
    for (bad, field) in [
        (
            json!({"project_ids": [], "time_range": range}),
            "project_ids",
        ),
        (
            query(json!({"time_range": {"from": range["to"], "to": range["from"]}})),
            "time_range.to",
        ),
        (query(json!({"limit": 0})), "limit"),
        (query(json!({"cursor": "bogus"})), "cursor"),
        (
            query(json!({"filter": {"op": "gt", "field": "latency_ms", "value": "slow"}})),
            "filter",
        ),
        (query(json!({"sort": {"field": "inputs"}})), "sort.field"),
        (json!({"time_range": range}), "body"),
    ] {
        let answer = post(bad.clone()).await;
        assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{bad}");
        assert_eq!(
            answer.body["error"]["details"]["field"], field,
            "{bad}: {}",
            answer.body
        );
    }
    let stranger =
        f.pg.meta
            .workspaces()
            .create(f.organization, "stranger")
            .await
            .unwrap();
    #[allow(clippy::disallowed_methods)]
    let stranger_key =
        f.pg.meta
            .api_keys()
            .create(&stranger.scope(), "k", None)
            .await
            .unwrap()
            .key
            .expose()
            .clone();
    let answer = send(
        &router,
        request(
            Method::POST,
            "/api/v1/runs/query",
            Some(&stranger_key),
            Some(&query(json!({}))),
        ),
    )
    .await;
    assert_eq!(answer.body["items"], json!([]));
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn run_detail_inlines_small_payloads_and_fetches_offloaded_ones() {
    use orrery_ingest::testing::otlp;

    let f = Fixture::new().await;
    let router = f.router();
    let key = Some(f.key.as_str());
    let run = orrery_core::ids::RunId::new_v7();
    let mut create = support::root_run(run, support::ago(60), "detail", "big", "llm");
    create["extra"] = json!({"metadata": {"ls_model_name": "m"}});
    let big = "x".repeat(70_000);
    let finished = support::ended(
        create,
        250,
        &json!({"text": big, "usage_metadata": {"input_tokens": 2, "output_tokens": 3, "total_tokens": 5}}),
        Some("failed late"),
    );
    f.ingest_batch(&router, &json!({ "post": [finished] }))
        .await;

    let uri = format!("/api/v1/runs/{run}");
    let answer = send(&router, request(Method::GET, &uri, key, None)).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    let detail = &answer.body;
    assert_eq!(detail["id"], run.to_string());
    assert_eq!(detail["status"], "error");
    assert_eq!(
        detail["inputs"],
        json!({"value": {"question": "what about big?"}, "offloaded": false})
    );
    assert_eq!(
        detail["error"],
        json!({"value": "failed late", "offloaded": false})
    );
    assert_eq!(detail["extra"]["value"]["metadata"]["ls_model_name"], "m");
    let outputs = &detail["outputs"];
    assert_eq!(outputs["offloaded"], true);
    assert!(outputs.get("value").is_none());
    assert!(outputs["size_bytes"].as_u64().unwrap() > 70_000);
    assert!(outputs["preview"].as_str().unwrap().len() <= 8 * 1024);
    assert_eq!(detail["usage_details"]["input_tokens"], 2);
    assert_eq!(detail["total_tokens"], 5);
    assert!(detail["attributes"].is_null());
    assert_eq!(detail["links"], json!([]));
    assert_eq!(detail["attachments"], json!([]));
    assert_eq!(detail["feedback_stats"], json!({}));
    assert!(detail.get("serialized").is_none());
    assert_eq!(detail["otel_span_id"].as_str().unwrap().len(), 16);
    assert_eq!(detail["otel_trace_id"].as_str().unwrap().len(), 32);
    // With the trace id as a hint, the same run.
    let hinted = format!("{uri}?trace_id={run}");
    assert_eq!(
        send(&router, request(Method::GET, &hinted, key, None))
            .await
            .body,
        answer.body
    );

    // Full payload values.
    let payload = |field: &str| format!("/api/v1/runs/{run}/payloads/{field}");
    let answer = send(
        &router,
        request(Method::GET, &payload("outputs"), key, None),
    )
    .await;
    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(answer.headers["content-type"], "application/json");
    assert_eq!(answer.body["text"].as_str().unwrap().len(), 70_000);
    let answer = send(&router, request(Method::GET, &payload("inputs"), key, None)).await;
    assert_eq!(answer.body, json!({"question": "what about big?"}));
    let answer = send(&router, request(Method::GET, &payload("error"), key, None)).await;
    assert_eq!(answer.body, json!("failed late"));
    for missing in [
        payload("serialized"),
        payload("nope"),
        format!(
            "/api/v1/runs/{}/payloads/inputs",
            orrery_core::ids::RunId::new_v7()
        ),
    ] {
        let answer = send(&router, request(Method::GET, &missing, key, None)).await;
        assert_eq!(answer.status, StatusCode::NOT_FOUND, "{missing}");
        assert_eq!(answer.body["error"]["code"], "not_found");
    }
    for missing in [
        "/api/v1/runs/nope".to_owned(),
        format!("/api/v1/runs/{}", orrery_core::ids::RunId::new_v7()),
        format!("{uri}?trace_id={}", orrery_core::ids::RunId::new_v7()),
    ] {
        let answer = send(&router, request(Method::GET, &missing, key, None)).await;
        assert_eq!(answer.status, StatusCode::NOT_FOUND, "{missing}");
    }
    let answer = send(
        &router,
        request(Method::GET, &format!("{uri}?trace_id=x"), key, None),
    )
    .await;
    assert_eq!(answer.status, StatusCode::BAD_REQUEST);

    // An OTLP span: raw attributes, links and its OTel ids.
    let (trace, span, linked) = (otlp::trace_id(), otlp::span_id(), otlp::trace_id());
    let mut exported = otlp::span(
        trace,
        span,
        None,
        "agent",
        support::ago(30),
        Some(support::ago(29)),
        otlp::attributes(&[("gen_ai.operation.name", json!("invoke_agent"))]),
    );
    exported.links = vec![otlp::Link {
        trace_id: bytes::Bytes::copy_from_slice(&linked),
        span_id: bytes::Bytes::copy_from_slice(&otlp::span_id()),
        attributes: otlp::attributes(&[("why", json!("fan-in"))]),
        ..otlp::Link::default()
    }];
    support::export_otlp(
        &router,
        &f.key,
        "detail",
        &otlp::request(Vec::new(), vec![exported]),
    )
    .await;
    let uri = format!("/api/v1/runs/{}", otlp::run_id(trace, span));
    let answer = send(&router, request(Method::GET, &uri, key, None)).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    let hex = |bytes: &[u8]| -> String {
        use std::fmt::Write as _;
        bytes.iter().fold(String::new(), |mut text, b| {
            let _ = write!(text, "{b:02x}");
            text
        })
    };
    assert_eq!(answer.body["otel_trace_id"], hex(&trace));
    assert_eq!(answer.body["otel_span_id"], hex(&span));
    assert_eq!(
        answer.body["attributes"]["span"]["gen_ai.operation.name"],
        "invoke_agent"
    );
    assert_eq!(
        answer.body["links"][0]["trace_id"],
        otlp::trace(linked).to_string()
    );
    assert_eq!(
        answer.body["links"][0]["attributes"],
        json!({"why": "fan-in"})
    );
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn attachments_download_as_hardened_attachments() {
    use orrery_ingest::testing::Multipart;

    let f = Fixture::new().await;
    let router = f.router();
    let key = Some(f.key.as_str());
    let run = orrery_core::ids::RunId::new_v7();
    let create = support::root_run(run, support::ago(20), "files", "with file", "tool");
    let multipart = Multipart::new().json(&format!("post.{run}"), &create).part(
        &format!("attachment.{run}.page"),
        "text/html; length=24",
        b"<script>alert(1)</script>",
    );
    let ingest = axum::http::Request::post("/langsmith/runs/multipart")
        .header("x-api-key", &f.key)
        .header("content-type", multipart.content_type())
        .body(axum::body::Body::from(multipart.finish()))
        .unwrap();
    assert_eq!(send(&router, ingest).await.status, StatusCode::ACCEPTED);

    let detail = send(
        &router,
        request(Method::GET, &format!("/api/v1/runs/{run}"), key, None),
    )
    .await;
    assert_eq!(
        detail.body["attachments"],
        json!([{
            "name": "page", "content_type": "text/html", "size_bytes": 25,
            "blake3": detail.body["attachments"][0]["blake3"],
        }])
    );
    let uri = format!("/api/v1/runs/{run}/attachments/page?trace_id={run}");
    let answer = send(&router, request(Method::GET, &uri, key, None)).await;
    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(answer.bytes, b"<script>alert(1)</script>");
    assert_eq!(answer.headers["content-type"], "text/html");
    assert_eq!(answer.headers["content-disposition"], "attachment");
    assert_eq!(answer.headers["x-content-type-options"], "nosniff");
    assert_eq!(
        answer.headers["content-security-policy"],
        "sandbox; default-src 'none'"
    );
    assert_eq!(answer.headers["cache-control"], "private, no-store");
    for missing in [
        format!("/api/v1/runs/{run}/attachments/other"),
        format!(
            "/api/v1/runs/{}/attachments/page",
            orrery_core::ids::RunId::new_v7()
        ),
    ] {
        let answer = send(&router, request(Method::GET, &missing, key, None)).await;
        assert_eq!(answer.status, StatusCode::NOT_FOUND, "{missing}");
        assert_eq!(answer.body["error"]["code"], "not_found");
    }
    let answer = send(&router, request(Method::GET, &uri, None, None)).await;
    assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn traces_load_as_skeleton_trees_with_placeholders() {
    use orrery_ingest::testing::otlp;

    let f = Fixture::new().await;
    let router = f.router();
    let key = Some(f.key.as_str());
    let ids = three_traces(&f, &router, "trees").await;
    let (root, child) = ids[0];
    let answer = send(
        &router,
        request(Method::GET, &format!("/api/v1/traces/{root}"), key, None),
    )
    .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    let tree = &answer.body;
    assert_eq!(tree["trace_id"], root.to_string());
    assert_eq!(tree["run_count"], 2);
    assert_eq!(tree["total_tokens"], 10);
    let runs = tree["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 2);
    assert_eq!(
        (runs[0]["id"].clone(), runs[0]["depth"].clone()),
        (json!(root.to_string()), json!(0))
    );
    assert_eq!(
        (runs[1]["id"].clone(), runs[1]["depth"].clone()),
        (json!(child.to_string()), json!(1))
    );
    assert_eq!(runs[1]["parent_run_id"], root.to_string());
    assert!(
        runs[1]["dotted_order"]
            .as_str()
            .unwrap()
            .starts_with(runs[0]["dotted_order"].as_str().unwrap())
    );
    assert_eq!(runs[1]["model"], serde_json::Value::Null);
    assert!(
        runs.iter()
            .all(|r| r.get("inputs").is_none() && r["placeholder"] == false)
    );

    // An OTLP child whose parent has not arrived hangs under a placeholder.
    let (trace, parent, span) = (otlp::trace_id(), otlp::span_id(), otlp::span_id());
    let orphan = otlp::span(
        trace,
        span,
        Some(parent),
        "orphan",
        support::ago(10),
        Some(support::ago(9)),
        Vec::new(),
    );
    support::export_otlp(
        &router,
        &f.key,
        "trees",
        &otlp::request(Vec::new(), vec![orphan]),
    )
    .await;
    let uri = format!("/api/v1/traces/{}", otlp::trace(trace));
    let answer = send(&router, request(Method::GET, &uri, key, None)).await;
    let runs = answer.body["runs"].as_array().unwrap();
    assert_eq!(answer.body["run_count"], 1);
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0]["placeholder"], true);
    assert_eq!(runs[0]["id"], otlp::run_id(trace, parent).to_string());
    assert_eq!(runs[1]["id"], otlp::run_id(trace, span).to_string());
    assert_eq!(runs[1]["depth"], 1);

    for missing in [
        format!("/api/v1/traces/{}", orrery_core::ids::TraceId::new_v7()),
        "/api/v1/traces/x".to_owned(),
    ] {
        let answer = send(&router, request(Method::GET, &missing, key, None)).await;
        assert_eq!(answer.status, StatusCode::NOT_FOUND, "{missing}");
    }
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn threads_group_root_runs_by_thread_id() {
    let f = Fixture::new().await;
    let router = f.router();
    let key = Some(f.key.as_str());
    let mut posts = Vec::new();
    let mut turns = Vec::new();
    for (i, thread) in ["chat/1", "chat/1", "chat 2"].into_iter().enumerate() {
        let run = orrery_core::ids::RunId::new_v7();
        let start = support::ago(300 - i64::try_from(i).unwrap() * 60);
        let mut create = support::root_run(run, start, "threads", &format!("turn {i}"), "chain");
        create["extra"] = json!({"metadata": {"thread_id": thread}});
        posts.push(support::ended(create, 10, &json!({"reply": i}), None));
        turns.push(run);
    }
    f.ingest_batch(&router, &json!({ "post": posts })).await;
    let project =
        f.pg.meta
            .projects()
            .get_by_name(&f.scope, "threads")
            .await
            .unwrap()
            .unwrap();
    let range =
        json!({"from": support::ago(3_600).to_rfc3339(), "to": support::ago(-60).to_rfc3339()});
    let uri = format!("/api/v1/projects/{}/threads/query", project.id);
    let answer = send(
        &router,
        request(Method::POST, &uri, key, Some(&json!({"time_range": range}))),
    )
    .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    let items = answer.body["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["thread_id"], "chat 2");
    assert_eq!(items[1]["thread_id"], "chat/1");
    assert_eq!(items[1]["turn_count"], 2);
    assert_eq!(
        items[1]["first_inputs_preview"],
        "{\"question\":\"what about turn 0?\"}"
    );
    assert_eq!(items[1]["last_outputs_preview"], "{\"reply\":1}");
    assert_eq!(items[1]["project_id"], project.id.to_string());
    let first_page = send(
        &router,
        request(
            Method::POST,
            &uri,
            key,
            Some(&json!({"time_range": range, "limit": 1})),
        ),
    )
    .await;
    let cursor = first_page.body["next_cursor"].clone();
    assert!(cursor.is_string());
    let second = send(
        &router,
        request(
            Method::POST,
            &uri,
            key,
            Some(&json!({"time_range": range, "limit": 1, "cursor": cursor})),
        ),
    )
    .await;
    assert_eq!(second.body["items"][0]["thread_id"], "chat/1");
    let searched = send(
        &router,
        request(
            Method::POST,
            &uri,
            key,
            Some(&json!({"time_range": range, "search": "turn 2"})),
        ),
    )
    .await;
    assert_eq!(searched.body["items"].as_array().unwrap().len(), 1);

    // One thread with its turns in start order; the id is a path segment.
    let thread_uri = format!("/api/v1/projects/{}/threads/chat%2F1?limit=1", project.id);
    let answer = send(&router, request(Method::GET, &thread_uri, key, None)).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert_eq!(answer.body["thread"]["turn_count"], 2);
    assert_eq!(answer.body["turns"][0]["id"], turns[0].to_string());
    let next = answer.body["next_cursor"].as_str().unwrap().to_owned();
    let answer = send(
        &router,
        request(
            Method::GET,
            &format!("{thread_uri}&cursor={next}"),
            key,
            None,
        ),
    )
    .await;
    assert_eq!(answer.body["turns"][0]["id"], turns[1].to_string());
    assert!(answer.body["next_cursor"].is_null());

    let missing = format!("/api/v1/projects/{}/threads/nobody", project.id);
    assert_eq!(
        send(&router, request(Method::GET, &missing, key, None))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    let unknown_project = format!(
        "/api/v1/projects/{}/threads/query",
        orrery_core::ids::ProjectId::new_v7()
    );
    let answer = send(
        &router,
        request(
            Method::POST,
            &unknown_project,
            key,
            Some(&json!({"time_range": range})),
        ),
    )
    .await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
    let answer = send(&router, request(Method::POST, &uri, key, Some(&json!({})))).await;
    assert_eq!(answer.status, StatusCode::BAD_REQUEST);
    let answer = send(
        &router,
        request(Method::GET, &format!("{thread_uri}&limit=0"), key, None),
    )
    .await;
    assert_eq!(answer.status, StatusCode::BAD_REQUEST);
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn api_keys_are_shown_once_listed_and_revoked_at_once() {
    let f = Fixture::new().await;
    let router = f.router();
    let key = Some(f.key.as_str());
    let body = json!({"name": "ci", "expires_at": support::ago(-86_400).to_rfc3339()});
    let answer = send(
        &router,
        request(Method::POST, "/api/v1/api-keys", key, Some(&body)),
    )
    .await;
    assert_eq!(answer.status, StatusCode::CREATED, "{}", answer.body);
    let created = answer.body.clone();
    let new_key = created["key"].as_str().unwrap().to_owned();
    assert!(new_key.starts_with(created["prefix"].as_str().unwrap()));
    assert_eq!(created["name"], "ci");
    assert!(created["revoked_at"].is_null());

    // The new key works; the list never shows a secret.
    let answer = send(
        &router,
        request(Method::GET, "/api/v1/api-keys", Some(&new_key), None),
    )
    .await;
    assert_eq!(answer.status, StatusCode::OK);
    let items = answer.body["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert!(items.iter().all(|k| k.get("key").is_none()));
    // The whole secret (after `<prefix>_`); it is URL-safe base64, which
    // holds `_` too, so its last `_`-separated segment can be a few
    // characters that a listing holds by chance.
    let secret = new_key
        .strip_prefix(created["prefix"].as_str().unwrap())
        .and_then(|rest| rest.strip_prefix('_'))
        .unwrap();
    assert!(secret.len() >= 32, "{}", secret.len());
    assert!(!answer.body.to_string().contains(secret));

    // Revoked: refused at once by this process.
    let uri = format!("/api/v1/api-keys/{}", created["id"].as_str().unwrap());
    let answer = send(&router, request(Method::DELETE, &uri, key, None)).await;
    assert_eq!(answer.status, StatusCode::NO_CONTENT);
    let answer = send(
        &router,
        request(Method::GET, "/api/v1/api-keys", Some(&new_key), None),
    )
    .await;
    assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
    let answer = send(&router, request(Method::GET, "/api/v1/api-keys", key, None)).await;
    let revoked = answer.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|k| k["id"] == created["id"])
        .unwrap()
        .clone();
    assert!(revoked["revoked_at"].is_string());

    for (bad, field) in [
        (json!({"name": ""}), "name"),
        (
            json!({"name": "old", "expires_at": support::ago(60).to_rfc3339()}),
            "expires_at",
        ),
        (json!({"name": "x", "expires_at": "tomorrow"}), "expires_at"),
    ] {
        let answer = send(
            &router,
            request(Method::POST, "/api/v1/api-keys", key, Some(&bad)),
        )
        .await;
        assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{bad}");
        assert_eq!(answer.body["error"]["details"]["field"], field, "{bad}");
    }
    for missing in [
        format!("/api/v1/api-keys/{}", orrery_core::ids::ApiKeyId::new_v7()),
        "/api/v1/api-keys/x".to_owned(),
    ] {
        let answer = send(&router, request(Method::DELETE, &missing, key, None)).await;
        assert_eq!(answer.status, StatusCode::NOT_FOUND, "{missing}");
    }
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn feedback_of_another_workspace_is_not_found() {
    let f = Fixture::new().await;
    let router = f.router();
    let key = Some(f.key.as_str());
    let run = orrery_core::ids::RunId::new_v7();
    let created = send(
        &router,
        request(
            Method::POST,
            "/api/v1/feedback",
            key,
            Some(&json!({"run_id": run, "key": "correctness", "score": 1})),
        ),
    )
    .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let id = created.body["id"].as_str().unwrap().to_owned();
    assert_eq!(created.body["target"], "run");
    assert_eq!(created.body["source_type"], "api");

    let org = f.pg.meta.organizations().create("other").await.unwrap();
    let workspace =
        f.pg.meta
            .workspaces()
            .create(org.id, "other")
            .await
            .unwrap();
    #[allow(clippy::disallowed_methods)]
    let other =
        f.pg.meta
            .api_keys()
            .create(&workspace.scope(), "other", None)
            .await
            .unwrap()
            .key
            .expose()
            .clone();
    let other = Some(other.as_str());
    let uri = format!("/api/v1/feedback/{id}");
    for (method, body) in [
        (Method::GET, None),
        (Method::PATCH, Some(json!({"score": 0}))),
        (Method::DELETE, None),
    ] {
        let answer = send(&router, request(method.clone(), &uri, other, body.as_ref())).await;
        assert_eq!(answer.status, StatusCode::NOT_FOUND, "{method}");
    }
    let listed = send(
        &router,
        request(
            Method::GET,
            &format!("/api/v1/feedback?run_id={run}"),
            other,
            None,
        ),
    )
    .await;
    assert_eq!(listed.body["items"], json!([]));
    // Its project ids name nothing here either.
    let project =
        f.pg.meta
            .projects()
            .get_by_name(&f.scope, "default")
            .await
            .unwrap()
            .unwrap()
            .id;
    let answer = send(
        &router,
        request(
            Method::POST,
            "/api/v1/feedback",
            other,
            Some(&json!({"project_id": project, "key": "summary"})),
        ),
    )
    .await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
    let answer = send(&router, request(Method::GET, &uri, key, None)).await;
    assert_eq!(answer.body["score"], 1.0);
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn datasets_of_another_workspace_are_not_found() {
    let f = Fixture::new().await;
    let router = f.router();
    let key = Some(f.key.as_str());
    let created = send(
        &router,
        request(
            Method::POST,
            "/api/v1/datasets",
            key,
            Some(&json!({"name": "private"})),
        ),
    )
    .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let dataset = created.body["id"].as_str().unwrap().to_owned();
    let written = send(
        &router,
        request(
            Method::POST,
            &format!("/api/v1/datasets/{dataset}/examples"),
            key,
            Some(&json!({"examples": [{"inputs": {"q": 1}}]})),
        ),
    )
    .await;
    assert_eq!(written.status, StatusCode::CREATED, "{}", written.body);
    let example = written.body["example_ids"][0].as_str().unwrap().to_owned();

    let org = f.pg.meta.organizations().create("other").await.unwrap();
    let workspace =
        f.pg.meta
            .workspaces()
            .create(org.id, "other")
            .await
            .unwrap();
    #[allow(clippy::disallowed_methods)]
    let other =
        f.pg.meta
            .api_keys()
            .create(&workspace.scope(), "other", None)
            .await
            .unwrap()
            .key
            .expose()
            .clone();
    let other = Some(other.as_str());
    let base = format!("/api/v1/datasets/{dataset}");
    for (method, uri, body) in [
        (Method::GET, base.clone(), None),
        (Method::PATCH, base.clone(), Some(json!({"name": "mine"}))),
        (Method::GET, format!("{base}/versions"), None),
        (
            Method::PUT,
            format!("{base}/tags/prod"),
            Some(json!({"version": 1})),
        ),
        (Method::DELETE, format!("{base}/tags/prod"), None),
        (Method::GET, format!("{base}/examples"), None),
        (
            Method::POST,
            format!("{base}/examples"),
            Some(json!({"examples": [{"inputs": {}}]})),
        ),
        (
            Method::POST,
            format!("{base}/examples/from-runs"),
            Some(json!({"runs": [{"run_id": uuid::Uuid::now_v7()}]})),
        ),
        (Method::GET, format!("{base}/examples/{example}"), None),
        (
            Method::PATCH,
            format!("{base}/examples/{example}"),
            Some(json!({"inputs": {}})),
        ),
        (Method::DELETE, format!("{base}/examples/{example}"), None),
        (Method::DELETE, base.clone(), None),
    ] {
        let answer = send(&router, request(method.clone(), &uri, other, body.as_ref())).await;
        assert_eq!(answer.status, StatusCode::NOT_FOUND, "{method} {uri}");
        // Every dataset route names the dataset, never a version or an
        // example of it, so another workspace's ids say nothing more.
        assert_eq!(
            answer.body["error"]["message"], "dataset not found",
            "{method} {uri}"
        );
    }
    // An unknown dataset reads the same in the dataset's own workspace.
    let unknown = format!("/api/v1/datasets/{}", uuid::Uuid::now_v7());
    for (method, uri) in [
        (Method::GET, format!("{unknown}/examples/{example}")),
        (Method::DELETE, format!("{unknown}/examples/{example}")),
        (
            Method::GET,
            format!("{unknown}/examples/{example}/attachments/a"),
        ),
    ] {
        let answer = send(&router, request(method.clone(), &uri, key, None)).await;
        assert_eq!(answer.status, StatusCode::NOT_FOUND, "{method} {uri}");
        assert_eq!(
            answer.body["error"]["message"], "dataset not found",
            "{method} {uri}"
        );
    }
    let listed = send(
        &router,
        request(Method::GET, "/api/v1/datasets", other, None),
    )
    .await;
    assert_eq!(listed.body["items"], json!([]));
    // The same example id is free in the other workspace.
    let mine = send(
        &router,
        request(
            Method::POST,
            "/api/v1/datasets",
            other,
            Some(&json!({"name": "private"})),
        ),
    )
    .await;
    let mine = mine.body["id"].as_str().unwrap().to_owned();
    let reused = send(
        &router,
        request(
            Method::POST,
            &format!("/api/v1/datasets/{mine}/examples"),
            other,
            Some(&json!({"examples": [{"id": example, "inputs": {}}]})),
        ),
    )
    .await;
    assert_eq!(reused.status, StatusCode::CREATED, "{}", reused.body);
    // The owner's dataset is untouched.
    let answer = send(
        &router,
        request(
            Method::GET,
            &format!("{base}/examples/{example}"),
            key,
            None,
        ),
    )
    .await;
    assert_eq!(answer.body["inputs"], json!({"q": 1}));
    f.drop().await;
}

/// A child of `trace` whose parent was never delivered.
fn orphan(project: &str, id: RunId, trace: RunId, start: Timestamp, run_type: &str) -> Value {
    let missing = support::root_run(trace, start, project, "missing", "chain");
    support::child_run(
        &support::Child {
            id,
            trace,
            parent: trace,
            parent_order: missing["dotted_order"].as_str().unwrap(),
            start,
        },
        project,
        run_type,
        run_type,
    )
}

async fn project_id(f: &Fixture, name: &str) -> String {
    f.pg.meta
        .projects()
        .get_by_name(&f.scope, name)
        .await
        .unwrap()
        .unwrap()
        .id
        .to_string()
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn the_traces_query_reads_rootless_traces_and_run_reads_do_not_change() {
    let f = Fixture::new().await;
    let router = f.router();
    let key = Some(f.key.as_str());
    let (root, llm, failing) = (RunId::new_v7(), RunId::new_v7(), RunId::new_v7());
    let rooted = RunId::new_v7();
    let start = support::ago(600);
    let mut model = orphan("traces", llm, root, start, "llm");
    model["extra"] = json!({"metadata": {"thread_id": "t-1"}});
    let tool = orphan(
        "traces",
        failing,
        root,
        start.saturating_add_micros(10),
        "tool",
    );
    let whole = support::root_run(rooted, support::ago(300), "traces", "agent", "chain");
    f.ingest_batch(
        &router,
        &json!({"post": [
            support::ended(model, 100, &support::usage(6, 4), None),
            support::ended(tool, 100, &json!({}), Some("boom")),
            support::ended(whole, 100, &json!({"ok": true}), None),
        ]}),
    )
    .await;
    let project = project_id(&f, "traces").await;
    let range = json!({
        "from": support::ago(3_600).to_rfc3339(),
        "to": support::ago(-60).to_rfc3339(),
    });
    let query = |body: Value| {
        let router = router.clone();
        async move {
            send(
                &router,
                request(Method::POST, "/api/v1/traces/query", key, Some(&body)),
            )
            .await
        }
    };

    let body = json!({"project_ids": [project], "time_range": range});
    let answer = query(body.clone()).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    let items = answer.body["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    // Newest head first: the rooted trace, with its root's outcome.
    assert_eq!(items[0]["trace_id"], rooted.to_string());
    assert_eq!(items[0]["root_state"], "present");
    assert_eq!(items[0]["status"], "success");
    assert!(items[0]["outputs_preview"].is_string());
    let rootless = &items[1];
    assert_eq!(rootless["trace_id"], root.to_string());
    assert_eq!(rootless["head_run_id"], llm.to_string());
    assert_eq!(rootless["root_state"], "awaiting");
    assert_eq!(rootless["remote_parent"], false);
    assert_eq!(rootless["thread_id"], "t-1");
    // A child's success is not the trace's: the outcome is unknown.
    assert_eq!(rootless["status"], Value::Null);
    assert_eq!(rootless["end_time"], Value::Null);
    assert_eq!(rootless["latency_ms"], Value::Null);
    assert_eq!(rootless["inputs_preview"], Value::Null);
    assert_eq!(rootless["outputs_preview"], Value::Null);
    assert_eq!(rootless["run_count"], 2);
    assert_eq!(rootless["error_run_count"], 1);
    assert_eq!(rootless["total_tokens"], 10);

    // Filters and the order.
    let mut only = body.clone();
    only["root_state"] = json!(["awaiting", "absent"]);
    only["sort"] = json!({"direction": "asc"});
    only["filter"] = json!({"op": "eq", "field": "status", "value": "error"});
    let answer = query(only).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert_eq!(answer.body["items"].as_array().unwrap().len(), 1);
    assert_eq!(answer.body["items"][0]["trace_id"], root.to_string());
    let mut bad = body.clone();
    bad["sort"] = json!({"field": "total_tokens"});
    assert_eq!(query(bad).await.status, StatusCode::BAD_REQUEST);
    let mut bad = body.clone();
    bad["root_state"] = json!(["stopped"]);
    assert_eq!(query(bad).await.status, StatusCode::BAD_REQUEST);
    let mut bad = body.clone();
    bad["cursor"] = json!("runs1.e30");
    assert_eq!(query(bad).await.status, StatusCode::BAD_REQUEST);

    // The tree carries the same facts, and its placeholder no usage.
    let uri = format!("/api/v1/traces/{root}");
    let tree = send(&router, request(Method::GET, &uri, key, None)).await;
    assert_eq!(tree.status, StatusCode::OK, "{}", tree.body);
    assert_eq!(tree.body["head_run_id"], llm.to_string());
    assert_eq!(tree.body["root_state"], "awaiting");
    assert_eq!(tree.body["remote_parent"], false);

    // Stats keep their meaning; the rootless trace is counted beside them.
    let window = format!(
        "from={}&to={}",
        support::ago(3_600).to_rfc3339().replace('+', "%2B"),
        support::ago(-60).to_rfc3339().replace('+', "%2B"),
    );
    let uri = format!("/api/v1/projects/{project}/stats?{window}");
    let stats = send(&router, request(Method::GET, &uri, key, None)).await;
    assert_eq!(stats.status, StatusCode::OK, "{}", stats.body);
    assert_eq!(stats.body["totals"]["run_count"], 1);
    assert_eq!(stats.body["totals"]["error_count"], 0);
    assert_eq!(stats.body["totals"]["rootless_trace_count"], 1);
    assert_eq!(stats.body["totals"]["rootless_error_trace_count"], 1);
    let bucketed: u64 = stats.body["buckets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["rootless_trace_count"].as_u64().unwrap())
        .sum();
    assert_eq!(bucketed, 1);

    // A thread names the trace beside the run its turn is.
    let uri = format!("/api/v1/projects/{project}/threads/t-1");
    let thread = send(&router, request(Method::GET, &uri, key, None)).await;
    assert_eq!(thread.status, StatusCode::OK, "{}", thread.body);
    assert_eq!(thread.body["thread"]["turn_count"], 1);
    assert_eq!(thread.body["thread"]["rootless_turn_count"], 1);
    assert_eq!(thread.body["thread"]["rootless_error_turn_count"], 1);
    assert_eq!(thread.body["turns"][0]["id"], llm.to_string());
    assert_eq!(thread.body["turns"][0]["is_root"], false);
    assert_eq!(
        thread.body["rootless_traces"][0]["trace_id"],
        root.to_string()
    );

    // A run reads the same in both APIs, before and after its root lands.
    let tokens = |run: RunId| {
        let router = router.clone();
        async move {
            let uri = format!("/api/v1/runs/{run}?trace_id={root}");
            let native = send(&router, request(Method::GET, &uri, key, None)).await;
            let uri = format!("/langsmith/runs/{run}");
            let compat = send(&router, request(Method::GET, &uri, key, None)).await;
            assert_eq!(native.status, StatusCode::OK, "{}", native.body);
            assert_eq!(compat.status, StatusCode::OK, "{}", compat.body);
            (
                native.body["total_tokens"].clone(),
                compat.body["total_tokens"].clone(),
            )
        }
    };
    assert_eq!(tokens(llm).await, (json!(10), json!(10)));
    let late = support::root_run(root, start, "traces", "agent", "chain");
    f.ingest_batch(
        &router,
        &json!({"post": [support::ended(late, 200, &json!({"ok": true}), None)]}),
    )
    .await;
    assert_eq!(tokens(llm).await, (json!(10), json!(10)));
    let answer = query(body).await;
    let items = answer.body["items"].as_array().unwrap();
    let landed = items.iter().find(|t| t["trace_id"] == root.to_string());
    let landed = landed.unwrap();
    assert_eq!(landed["head_run_id"], root.to_string());
    assert_eq!(landed["root_state"], "present");
    assert_eq!(landed["status"], "success");
    assert_eq!(landed["total_tokens"], 10);
    f.drop().await;
}

/// A trace rooted in a project now deleted, with an llm child in a live
/// one. Returns the query of each project's traces, deleted one first.
async fn trace_headed_in_a_deleted_project(f: &Fixture, router: &axum::Router) -> [Value; 2] {
    let key = Some(f.key.as_str());
    let (root, llm) = (RunId::new_v7(), RunId::new_v7());
    let start = support::ago(600);
    let head = support::root_run(root, start, "gone", "agent", "chain");
    let child = support::child_run(
        &support::Child {
            id: llm,
            trace: root,
            parent: root,
            parent_order: head["dotted_order"].as_str().unwrap(),
            start: start.saturating_add_micros(10),
        },
        "kept",
        "llm",
        "llm",
    );
    f.ingest_batch(
        router,
        &json!({"post": [
            support::ended(head, 100, &json!({"ok": true}), None),
            support::ended(child, 100, &support::usage(6, 4), None),
        ]}),
    )
    .await;
    let (gone, kept) = (project_id(f, "gone").await, project_id(f, "kept").await);
    let uri = format!("/api/v1/projects/{gone}");
    let answer = send(router, request(Method::DELETE, &uri, key, None)).await;
    assert_eq!(answer.status, StatusCode::NO_CONTENT, "{}", answer.body);
    [gone, kept].map(|project| {
        json!({
            "project_ids": [project],
            "time_range": {
                "from": support::ago(3_600).to_rfc3339(),
                "to": support::ago(-60).to_rfc3339(),
            },
        })
    })
}

/// A strict expected failure of an open issue (data model section 14): the
/// delete handler calls these runs unreachable through their project, and
/// 12.1 keeps them out of project queries. When the read refuses or hides
/// them, this test fails: drop `should_panic` then.
#[tokio::test]
#[ignore = "needs containers: just test-integration"]
#[should_panic(expected = "a deleted project still lists its traces")]
async fn a_deleted_project_lists_no_traces() {
    let f = Fixture::new().await;
    let router = f.router();
    let [gone, _] = trace_headed_in_a_deleted_project(&f, &router).await;
    let uri = "/api/v1/traces/query";
    let key = Some(f.key.as_str());
    let answer = send(&router, request(Method::POST, uri, key, Some(&gone))).await;
    f.drop().await;
    assert!(
        answer.status == StatusCode::NOT_FOUND || answer.body["items"] == json!([]),
        "a deleted project still lists its traces: {}",
        answer.body
    );
}

/// A strict expected failure of an open issue (data model section 14): a
/// live run under a head in a deleted project has no per-trace entry, while
/// its project's stats count its usage. Whether it should have one is not
/// decided; this states one answer. When a decision changes it, this test
/// fails: drop `should_panic` or replace the test then.
#[tokio::test]
#[ignore = "needs containers: just test-integration"]
#[should_panic(expected = "a live run has no trace entry")]
async fn a_live_run_keeps_a_trace_entry_when_its_heads_project_is_deleted() {
    let f = Fixture::new().await;
    let router = f.router();
    let [_, kept] = trace_headed_in_a_deleted_project(&f, &router).await;
    let uri = "/api/v1/traces/query";
    let key = Some(f.key.as_str());
    let answer = send(&router, request(Method::POST, uri, key, Some(&kept))).await;
    f.drop().await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert_eq!(
        answer.body["items"].as_array().map(Vec::len),
        Some(1),
        "a live run has no trace entry: {}",
        answer.body
    );
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_failed_rootless_trace_counts_in_its_stats_bucket() {
    let f = Fixture::new().await;
    let router = f.router();
    let key = Some(f.key.as_str());
    let (root, llm) = (RunId::new_v7(), RunId::new_v7());
    let model = orphan("bucketed", llm, root, support::ago(600), "llm");
    f.ingest_batch(
        &router,
        &json!({"post": [support::ended(model, 100, &json!({}), Some("boom"))]}),
    )
    .await;
    let project = project_id(&f, "bucketed").await;
    let window = format!(
        "from={}&to={}",
        support::ago(3_600).to_rfc3339().replace('+', "%2B"),
        support::ago(-60).to_rfc3339().replace('+', "%2B"),
    );
    let uri = format!("/api/v1/projects/{project}/stats?{window}");
    let stats = send(&router, request(Method::GET, &uri, key, None)).await;
    assert_eq!(stats.status, StatusCode::OK, "{}", stats.body);
    let buckets = stats.body["buckets"].as_array().unwrap();
    let held: Vec<&Value> = buckets
        .iter()
        .filter(|b| b["rootless_trace_count"] != 0)
        .collect();
    assert_eq!(held.len(), 1, "{}", stats.body);
    assert_eq!(held[0]["rootless_trace_count"], 1);
    assert_eq!(held[0]["rootless_error_trace_count"], 1);
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_killed_trace_counts_as_no_run_and_as_one_rootless_trace() {
    let f = Fixture::new().await;
    let router = f.router();
    let key = Some(f.key.as_str());
    let (root, llm) = (RunId::new_v7(), RunId::new_v7());
    let model = orphan("killed", llm, root, support::ago(600), "llm");
    f.ingest_batch(
        &router,
        &json!({"post": [support::ended(model, 100, &support::usage(6, 4), None)]}),
    )
    .await;
    let project = project_id(&f, "killed").await;
    let window = format!(
        "from={}&to={}",
        support::ago(3_600).to_rfc3339().replace('+', "%2B"),
        support::ago(-60).to_rfc3339().replace('+', "%2B"),
    );
    let uri = format!("/api/v1/projects/{project}/stats?{window}");
    let stats = send(&router, request(Method::GET, &uri, key, None)).await;
    assert_eq!(stats.status, StatusCode::OK, "{}", stats.body);
    let totals = &stats.body["totals"];
    assert_eq!(totals["run_count"], 0);
    assert_eq!(totals["error_rate"], Value::Null);
    assert_eq!(totals["rootless_trace_count"], 1);
    assert_eq!(totals["rootless_error_trace_count"], 0);
    // Usage is usage, with or without a root.
    assert_eq!(totals["total_tokens"], 10);
    // LangSmith's session has no such count, and its numbers stay put.
    let uri = format!("/langsmith/sessions/{project}?include_stats=true");
    let session = send(&router, request(Method::GET, &uri, key, None)).await;
    assert_eq!(session.status, StatusCode::OK, "{}", session.body);
    assert_eq!(session.body["run_count"], 0);
    assert_eq!(session.body["total_tokens"], 10);
    assert!(session.body.get("rootless_trace_count").is_none());
    f.drop().await;
}
