//! Campaign B-2: invalid key creation and cached-key authentication.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

mod support;

use axum::http::{Method, StatusCode};
use orrery_core::api_key::ApiKey;
use serde_json::json;
use support::{Fixture, request, send};

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_invalid_key_creation_has_no_persistent_side_effect() {
    let f = Fixture::new().await;
    let app = f.router();
    let before = f.pg.meta.api_keys().list(&f.scope).await.unwrap();
    // TEN-016/KEY-002: rejected creation cannot mint a usable key or row.
    for body in [
        json!({"name": ""}),
        json!({"name": "past", "expires_at": "2000-01-01T00:00:00Z"}),
        json!({"name": "invalid", "expires_at": "not-a-time"}),
        json!({"name": ["wrong type"]}),
    ] {
        let answer = send(
            &app,
            request(Method::POST, "/api/v1/api-keys", Some(&f.key), Some(&body)),
        )
        .await;
        assert_eq!(answer.status, StatusCode::BAD_REQUEST);
        assert!(answer.body["error"]["message"].is_string());
        assert!(answer.body.get("key").is_none());
        let after = f.pg.meta.api_keys().list(&f.scope).await.unwrap();
        assert_eq!(after.len(), before.len());
        assert_eq!(after[0].id, before[0].id);
    }
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_cached_key_still_checks_the_secret_and_revocation() {
    let f = Fixture::new().await;
    let app = f.router();
    let created = send(
        &app,
        request(
            Method::POST,
            "/api/v1/api-keys",
            Some(&f.key),
            Some(&json!({"name": "disposable"})),
        ),
    )
    .await;
    assert_eq!(created.status, StatusCode::CREATED);
    let key = created.body["key"].as_str().unwrap();
    let parsed = ApiKey::parse_str(key).unwrap();
    assert_eq!(created.body["prefix"], parsed.prefix());
    let uri = "/api/v1/projects";
    let valid = send(&app, request(Method::GET, uri, Some(key), None)).await;
    assert_eq!(valid.status, StatusCode::OK);
    assert_eq!(valid.body["items"][0]["name"], "default");
    // TEN-017: warm the cache, then present the same prefix with a different
    // well-formed secret. Cache hits must not authenticate that secret.
    let mut wrong = key.to_owned().into_bytes();
    let index = parsed.prefix().len() + 1;
    wrong[index] = if wrong[index] == b'A' { b'B' } else { b'A' };
    let wrong = String::from_utf8(wrong).unwrap();
    assert!(ApiKey::parse_str(&wrong).is_ok());
    let refused = send(&app, request(Method::GET, uri, Some(&wrong), None)).await;
    assert_eq!(refused.status, StatusCode::UNAUTHORIZED);
    assert_eq!(refused.body["error"]["code"], "unauthorized");
    let revoked = send(
        &app,
        request(
            Method::DELETE,
            &format!("/api/v1/api-keys/{}", created.body["id"].as_str().unwrap()),
            Some(&f.key),
            None,
        ),
    )
    .await;
    assert_eq!(revoked.status, StatusCode::NO_CONTENT);
    let stored = f.pg.meta.api_keys().list(&f.scope).await.unwrap();
    assert!(
        stored
            .iter()
            .find(|r| r.id.to_string() == created.body["id"].as_str().unwrap())
            .unwrap()
            .revoked_at
            .is_some()
    );
    for path in ["/api/v1/projects", "/langsmith/sessions"] {
        let answer = send(&app, request(Method::GET, path, Some(key), None)).await;
        assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
        if path.starts_with("/api") {
            assert_eq!(answer.body["error"]["code"], "unauthorized");
        } else {
            assert!(answer.body["detail"].is_string());
        }
    }
    f.drop().await;
}
