//! The orrery API (`/api/v1`, `api/openapi.yaml`) over HTTP, against real
//! ClickHouse and Postgres.

// Scenario tests read best as one block.
#![allow(clippy::too_many_lines)]

mod support;

use axum::http::{Method, StatusCode};
use serde_json::json;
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
async fn project_stats_count_roots_errors_and_model_usage() {
    let f = Fixture::new().await;
    let router = f.router();
    let key = Some(f.key.as_str());
    let mut posts = Vec::new();
    for (i, failed) in [false, true, false].into_iter().enumerate() {
        let root = orrery_core::ids::RunId::new_v7();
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
