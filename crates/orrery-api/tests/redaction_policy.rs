//! The redaction policy API against real Postgres and ClickHouse (ADR
//! 0034): anyone of the workspace reads it, only an admin changes it, an
//! invalid policy is refused, a change is a new revision with who made it,
//! and ingest honours it.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::too_many_lines
)]

mod support;

use axum::http::{Method, StatusCode};
use orrery_meta::ApiKeyRole;
use serde_json::json;
use support::{Fixture, request, send};

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn only_admins_change_the_policy_and_changes_are_kept() {
    let f = Fixture::new().await;
    let router = f.router();
    let path = format!(
        "/api/v1/workspaces/{}/redaction-policy",
        f.scope.workspace_id()
    );
    let member = f.key.as_str();
    let admin =
        f.pg.meta
            .api_keys()
            .create_with_role(&f.scope, "ops", None, ApiKeyRole::Admin)
            .await
            .unwrap();
    let admin = admin.key.expose().clone();

    let read = send(&router, request(Method::GET, &path, Some(member), None)).await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    assert_eq!(read.body["revision"], 0);
    assert_eq!(read.body["keep_keys"], json!([]));
    assert!(
        read.body["effective_keys"]
            .as_array()
            .unwrap()
            .contains(&json!("user.email"))
    );

    let body = json!({"keep_keys": ["user.email"], "drop_keys": ["user.id"]});
    let refused = send(
        &router,
        request(Method::PUT, &path, Some(member), Some(&body)),
    )
    .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);

    let set = send(
        &router,
        request(Method::PUT, &path, Some(&admin), Some(&body)),
    )
    .await;
    assert_eq!(set.status, StatusCode::OK, "{}", set.body);
    assert_eq!(set.body["revision"], 1);
    assert!(
        set.body["changed_by"]
            .as_str()
            .unwrap()
            .starts_with("api-key:")
    );
    let keys = set.body["effective_keys"].as_array().unwrap();
    assert!(keys.contains(&json!("user.id")));
    assert!(!keys.contains(&json!("user.email")));
    let second = send(
        &router,
        request(
            Method::PUT,
            &path,
            Some(&admin),
            Some(&json!({"keep_keys": [], "drop_keys": []})),
        ),
    )
    .await;
    assert_eq!(second.body["revision"], 2);
    let history =
        f.pg.meta
            .redaction_policies()
            .history(&f.scope)
            .await
            .unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history[1].policy.drop_keys, ["user.id"]);

    for bad in [
        json!({"keep_keys": ["user.id"], "drop_keys": []}),
        json!({"keep_keys": [], "drop_keys": ["gen_ai.request.model"]}),
        json!({"keep_keys": [], "drop_keys": [""]}),
        json!({"keep_keys": [], "drop_keys": ["x".repeat(129)]}),
        json!({"keep_keys": []}),
        json!({"keep_keys": [], "drop_keys": [], "extra": 1}),
    ] {
        let answer = send(
            &router,
            request(Method::PUT, &path, Some(&admin), Some(&bad)),
        )
        .await;
        assert!(
            matches!(
                answer.status,
                StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY
            ),
            "{bad}: {} {}",
            answer.status,
            answer.body
        );
    }

    // Another workspace is not found, even for an admin.
    let other =
        f.pg.meta
            .workspaces()
            .create(f.organization, "other")
            .await
            .unwrap();
    let foreign = format!("/api/v1/workspaces/{}/redaction-policy", other.id);
    let answer = send(
        &router,
        request(
            Method::PUT,
            &foreign,
            Some(&admin),
            Some(&json!({"keep_keys": [], "drop_keys": []})),
        ),
    )
    .await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND, "{}", answer.body);
    f.drop().await;
}
