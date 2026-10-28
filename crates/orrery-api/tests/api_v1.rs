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
