//! Campaign B-2: credential admission, atomic rotation, and egress refusals.
//! Assertions exercise the public router against real metadata and trace stores.
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::too_many_lines)]

mod support;

use axum::Router;
use axum::http::{Method, StatusCode};
use orrery_api::{ApiConfig, Byok};
use orrery_llm::{EgressPolicy, LlmClient, LlmConfig, Roots, SystemResolver};
use serde_json::{Value, json};
use std::sync::Arc;
use support::{Answer, Fixture, request, send};

async fn call(f: &Fixture, app: &Router, method: Method, path: &str, body: Value) -> Answer {
    send(app, request(method, path, Some(&f.key), Some(&body))).await
}

fn credential(name: &str) -> Value {
    json!({"name": name, "base_url": "https://example.com/v1",
        "default_model": "test-model", "api_key": "fake-acceptance-secret"})
}

async fn read(f: &Fixture, app: &Router, path: &str) -> Value {
    let answer = send(app, request(Method::GET, path, Some(&f.key), None)).await;
    assert_eq!(answer.status, StatusCode::OK);
    answer.body
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_credential_boundaries_reject_without_creating_rows() {
    let f = Fixture::new().await;
    let app = orrery_api::router(
        f.state(ApiConfig::default())
            .with_byok(support::local_byok()),
    );
    let path = "/api/v1/provider-credentials";
    // BYK-009: both inclusive numeric/string bounds, then the adjacent refusal.
    for (field, low, high, invalid) in [
        (
            "default_model",
            json!("x"),
            json!("m".repeat(256)),
            vec![json!(""), json!("m".repeat(257))],
        ),
        (
            "requests_per_minute",
            json!(1),
            json!(1_000_000),
            vec![json!(0), json!(1_000_001)],
        ),
        (
            "tokens_per_minute",
            json!(1),
            json!(1_000_000_000),
            vec![json!(0), json!(1_000_000_001)],
        ),
        (
            "base_url",
            json!("https://example.com/"),
            json!(format!("https://example.com/{}", "x".repeat(2028))),
            vec![
                json!(format!("https://example.com/{}", "x".repeat(2029))),
                json!("https://example.com/#fragment"),
            ],
        ),
    ] {
        for (index, value) in [low, high].into_iter().enumerate() {
            let mut body = credential(&format!("{field}-{index}"));
            body[field] = value.clone();
            let answer = call(&f, &app, Method::POST, path, body).await;
            assert_eq!(answer.status, StatusCode::CREATED, "{field}");
            assert_eq!(answer.body[field], value, "{field}");
        }
        let before =
            f.pg.meta
                .provider_credentials()
                .list(&f.scope)
                .await
                .unwrap();
        for value in invalid.into_iter().chain([json!(["wrong type"])]) {
            let mut body = credential("must-not-exist");
            body[field] = value;
            let answer = call(&f, &app, Method::POST, path, body).await;
            assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{field}");
            assert!(answer.body["error"]["message"].is_string());
            assert_eq!(
                f.pg.meta
                    .provider_credentials()
                    .list(&f.scope)
                    .await
                    .unwrap(),
                before
            );
        }
    }
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_failed_rotation_preserves_metadata_and_the_old_secret() {
    let f = Fixture::new().await;
    let byok = support::local_byok();
    let keys = Arc::clone(byok.keys.as_ref().unwrap());
    let app = orrery_api::router(f.state(ApiConfig::default()).with_byok(byok));
    let path = "/api/v1/provider-credentials";
    let original = call(&f, &app, Method::POST, path, credential("original")).await;
    let occupied = call(&f, &app, Method::POST, path, credential("occupied")).await;
    assert_eq!(original.status, StatusCode::CREATED);
    assert_eq!(occupied.status, StatusCode::CREATED);
    let id = original.body["id"].as_str().unwrap();
    let uri = format!("{path}/{id}");
    // BYK-011: a duplicate name and secret in one merge patch must be atomic.
    let answer = call(
        &f,
        &app,
        Method::PATCH,
        &uri,
        json!({"name": "occupied", "api_key": "fake-replacement", "default_model": "changed"}),
    )
    .await;
    assert_eq!(answer.status, StatusCode::CONFLICT);
    assert_eq!(answer.body["error"]["code"], "conflict");
    assert_eq!(read(&f, &app, &uri).await, original.body);
    let stored =
        f.pg.meta
            .provider_credentials()
            .decrypt(&f.scope, id.parse().unwrap(), keys.as_ref())
            .await
            .unwrap()
            .unwrap();
    assert!(stored.api_key.expose() == "fake-acceptance-secret");
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_credential_reads_work_without_a_decryption_key() {
    let f = Fixture::new().await;
    let app = orrery_api::router(
        f.state(ApiConfig::default())
            .with_byok(support::local_byok()),
    );
    let path = "/api/v1/provider-credentials";
    let created = call(&f, &app, Method::POST, path, credential("read-only")).await;
    assert_eq!(created.status, StatusCode::CREATED);
    let uri = format!("{path}/{}", created.body["id"].as_str().unwrap());
    // BYK-007: the router with no master key must still serve metadata reads.
    let keyless = f.router();
    assert_eq!(read(&f, &keyless, &uri).await, created.body);
    assert_eq!(
        read(&f, &keyless, path).await["items"],
        json!([created.body])
    );
    // Control: the same process cannot decrypt for a connection test.
    let tested = call(
        &f,
        &keyless,
        Method::POST,
        &format!("{uri}/test"),
        json!({}),
    )
    .await;
    assert_eq!(tested.status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(
        tested.body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("ORRERY_MASTER_KEY")
    );
    assert_eq!(read(&f, &keyless, &uri).await, created.body);
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_connection_tests_refuse_private_destinations() {
    let f = Fixture::new().await;
    let policy = EgressPolicy::new(&[], false).unwrap();
    let client = LlmClient::with_resolver(
        policy.clone(),
        LlmConfig::default(),
        Arc::new(SystemResolver),
        Roots::Empty,
    )
    .unwrap();
    let app = orrery_api::router(f.state(ApiConfig::default()).with_byok(Byok {
        keys: support::local_byok().keys,
        policy,
        client: Some(client),
    }));
    // LLM-013: literal addresses require no DNS or live provider. Refusal
    // precedes connecting, so no external service is contacted by these tests.
    for (index, host) in ["127.0.0.1", "[::1]", "169.254.169.254", "10.0.0.1"]
        .iter()
        .enumerate()
    {
        let mut body = credential(&format!("denied-{index}"));
        body["base_url"] = json!(format!("https://{host}:42499/v1"));
        let created = call(&f, &app, Method::POST, "/api/v1/provider-credentials", body).await;
        assert_eq!(created.status, StatusCode::CREATED);
        let uri = format!(
            "/api/v1/provider-credentials/{}/test",
            created.body["id"].as_str().unwrap()
        );
        let tested = call(&f, &app, Method::POST, &uri, json!({"max_tokens": 1})).await;
        assert_eq!(tested.status, StatusCode::OK);
        assert_eq!(tested.body["ok"], false);
        assert_eq!(tested.body["provider_status"], Value::Null);
        assert!(
            tested.body["error"]
                .as_str()
                .unwrap()
                .contains("not public"),
            "{}",
            tested.body
        );
        assert!(!tested.body.to_string().contains("fake-acceptance-secret"));
    }
    f.drop().await;
}
