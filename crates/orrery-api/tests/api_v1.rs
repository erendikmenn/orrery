//! The orrery API (`/api/v1`, `api/openapi.yaml`) over HTTP, against real
//! ClickHouse and Postgres.

mod support;

use axum::http::{Method, StatusCode};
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
