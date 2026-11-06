//! B-2 key lifecycle controls against real Postgres and the public router.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

mod support;

use axum::http::{Method, StatusCode};
use orrery_core::api_key::ApiKey;
use orrery_core::time::Timestamp;
use orrery_meta::KeyRejection;
use serde_json::json;
use support::{Fixture, request, send};

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_key_reads_cannot_recover_a_secret_or_hash() {
    let f = Fixture::new().await;
    let app = f.router();
    let created = send(
        &app,
        request(
            Method::POST,
            "/api/v1/api-keys",
            Some(&f.key),
            Some(&json!({"name": "one-time"})),
        ),
    )
    .await;
    assert_eq!(created.status, StatusCode::CREATED);
    let parsed = ApiKey::parse_str(created.body["key"].as_str().unwrap()).unwrap();
    let stored =
        f.pg.meta
            .api_keys()
            .lookup(parsed.prefix())
            .await
            .unwrap()
            .unwrap();
    assert!(stored.secret_sha256 == parsed.secret_sha256());
    assert_eq!(stored.check(&parsed, Timestamp::now()), Ok(()));
    let list = send(
        &app,
        request(Method::GET, "/api/v1/api-keys", Some(&f.key), None),
    )
    .await;
    assert_eq!(list.status, StatusCode::OK);
    let item = list.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == created.body["id"])
        .unwrap();
    assert_eq!(item["prefix"], parsed.prefix());
    assert_eq!(item["name"], "one-time");
    assert!(item.get("key").is_none());
    assert!(item.get("secret").is_none());
    assert!(item.get("secret_sha256").is_none());
    assert!(item.get("hash").is_none());
    // A displayed prefix cannot authenticate, nor can it recover the one-time key.
    let rejected = send(
        &app,
        request(Method::GET, "/api/v1/api-keys", Some(parsed.prefix()), None),
    )
    .await;
    assert_eq!(rejected.status, StatusCode::UNAUTHORIZED);
    assert_eq!(rejected.body["error"]["code"], "unauthorized");
    assert!(rejected.body.get("key").is_none());
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_expiry_is_inclusive_and_valid_keys_work_on_all_http_surfaces() {
    let f = Fixture::new().await;
    let app = f.router();
    let expires = Timestamp::now().saturating_add_micros(60_000_000);
    let created =
        f.pg.meta
            .api_keys()
            .create(&f.scope, "expiring", Some(expires))
            .await
            .unwrap();
    let parsed = ApiKey::parse(&created.key).unwrap();
    let stored =
        f.pg.meta
            .api_keys()
            .lookup(parsed.prefix())
            .await
            .unwrap()
            .unwrap();
    assert_eq!(
        stored.check(&parsed, expires.saturating_add_micros(-1)),
        Ok(())
    );
    assert_eq!(stored.check(&parsed, expires), Err(KeyRejection::Expired));
    assert_eq!(
        stored.check(&parsed, expires.saturating_add_micros(1)),
        Err(KeyRejection::Expired)
    );
    for path in ["/api/v1/projects", "/langsmith/sessions"] {
        let answer = send(
            &app,
            request(Method::GET, path, Some(created.key.expose()), None),
        )
        .await;
        assert_eq!(answer.status, StatusCode::OK);
        let rows = if path.starts_with("/api") {
            &answer.body["items"]
        } else {
            &answer.body
        };
        assert_eq!(rows[0]["name"], "default");
    }
    let exported = send(
        &app,
        request(
            Method::POST,
            "/v1/traces",
            Some(created.key.expose()),
            Some(&json!({})),
        ),
    )
    .await;
    assert_eq!(exported.status, StatusCode::OK);
    assert_eq!(exported.body, json!({}));
    let past_key =
        f.pg.meta
            .api_keys()
            .create(
                &f.scope,
                "already expired",
                Some(Timestamp::now().saturating_add_micros(-1_000_000)),
            )
            .await
            .unwrap();
    for path in ["/api/v1/projects", "/langsmith/sessions", "/v1/traces"] {
        let answer = if path == "/v1/traces" {
            send(
                &app,
                request(
                    Method::POST,
                    path,
                    Some(past_key.key.expose()),
                    Some(&json!({})),
                ),
            )
            .await
        } else {
            send(
                &app,
                request(Method::GET, path, Some(past_key.key.expose()), None),
            )
            .await
        };
        assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
        match path {
            "/api/v1/projects" => assert_eq!(answer.body["error"]["code"], "unauthorized"),
            "/langsmith/sessions" => assert!(answer.body["detail"].is_string()),
            _ => assert_eq!(answer.body["code"], 16),
        }
    }
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_revocation_changes_only_the_target_key() {
    let f = Fixture::new().await;
    let app = f.router();
    let disposable =
        f.pg.meta
            .api_keys()
            .create(&f.scope, "disposable", None)
            .await
            .unwrap();
    let before =
        f.pg.meta
            .api_keys()
            .get(&f.scope, disposable.record.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(before.revoked_at, None);
    let revoked = send(
        &app,
        request(
            Method::DELETE,
            &format!("/api/v1/api-keys/{}", disposable.record.id),
            Some(&f.key),
            None,
        ),
    )
    .await;
    assert_eq!(revoked.status, StatusCode::NO_CONTENT);
    assert!(revoked.bytes.is_empty());
    let after =
        f.pg.meta
            .api_keys()
            .get(&f.scope, disposable.record.id)
            .await
            .unwrap()
            .unwrap();
    assert!(after.revoked_at.is_some());
    assert_eq!(after.name, before.name);
    assert_eq!(after.prefix, before.prefix);
    assert_eq!(after.workspace_id, before.workspace_id);
    let live = send(
        &app,
        request(Method::GET, "/api/v1/projects", Some(&f.key), None),
    )
    .await;
    assert_eq!(live.status, StatusCode::OK);
    assert_eq!(live.body["items"][0]["name"], "default");
    let denied = send(
        &app,
        request(
            Method::GET,
            "/api/v1/projects",
            Some(disposable.key.expose()),
            None,
        ),
    )
    .await;
    assert_eq!(denied.status, StatusCode::UNAUTHORIZED);
    assert_eq!(denied.body["error"]["code"], "unauthorized");
    f.drop().await;
}
