//! API-016: local workspace selection is bounded by its organization.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod support;
use axum::http::{Method, StatusCode};
use serde_json::json;
use support::{Fixture, request, send};

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_local_workspace_headers_cannot_escape_default_organization() {
    let f = Fixture::local().await;
    let app = f.router();
    let second =
        f.pg.meta
            .workspaces()
            .create(f.organization, "second")
            .await
            .unwrap();
    let other = f.pg.meta.organizations().create("foreign").await.unwrap();
    let foreign =
        f.pg.meta
            .workspaces()
            .create(other.id, "foreign")
            .await
            .unwrap();
    for (header, workspace) in [
        (None, f.scope.workspace_id()),
        (Some(second.id.to_string()), second.id),
    ] {
        let mut call = request(
            Method::POST,
            "/api/v1/projects",
            None,
            Some(&json!({"name":"local-control"})),
        );
        if let Some(header) = header {
            call.headers_mut()
                .insert("x-workspace-id", header.parse().unwrap());
        }
        let created = send(&app, call).await;
        assert_eq!(created.status, StatusCode::CREATED);
        assert_eq!(created.body["workspace_id"], workspace.to_string());
        assert_eq!(created.body["name"], "local-control");
    }
    let before = send(&app, request(Method::GET, "/api/v1/projects", None, None)).await;
    for header in [
        foreign.id.to_string(),
        uuid::Uuid::now_v7().to_string(),
        "not-a-uuid".into(),
    ] {
        let mut call = request(
            Method::POST,
            "/api/v1/projects",
            None,
            Some(&json!({"name":"must-not-exist"})),
        );
        call.headers_mut()
            .insert("x-workspace-id", header.parse().unwrap());
        let refused = send(&app, call).await;
        assert!(matches!(
            refused.status,
            StatusCode::FORBIDDEN | StatusCode::BAD_REQUEST
        ));
        assert!(refused.body["error"]["message"].is_string());
        assert!(refused.body["error"]["code"].is_string());
    }
    let after = send(&app, request(Method::GET, "/api/v1/projects", None, None)).await;
    assert_eq!(before.body, after.body);
    assert!(!after.body.to_string().contains("must-not-exist"));
    f.drop().await;
}
