//! Authentication over HTTP against a real Postgres.
//!
//! A small router with one handler per surface returns the tenant that the
//! extractor produced; every case of `docs/architecture.md` section 7 and
//! `docs/contracts/langsmith-compat.md` section 2.2 is sent through it.

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::FromRef;
use axum::http::{Request, StatusCode};
use axum::routing::get;
use orrery_api::auth::{LangSmithApi, OrreryApi};
use orrery_api::{AuthConfig, AuthError, AuthMode, Authenticator, Principal, Tenant};
use orrery_core::api_key::ApiKey;
use orrery_core::time::Timestamp;
use orrery_core::worker_token::WorkerToken;
use orrery_meta::testing::TestDatabase;
use orrery_meta::{LocalTenant, Workspace};
use serde_json::{Value, json};
use tower::ServiceExt as _;

#[derive(Clone)]
struct State {
    auth: Arc<Authenticator>,
}

impl FromRef<State> for Arc<Authenticator> {
    fn from_ref(state: &State) -> Self {
        Arc::clone(&state.auth)
    }
}

fn describe(workspace: &str, principal: Principal) -> axum::Json<Value> {
    let principal = match principal {
        Principal::ApiKey { key_id, .. } => json!({"api_key": key_id.to_string()}),
        Principal::Local { organization_id } => json!({"local": organization_id.to_string()}),
        Principal::Job { job_id } => json!({"job": job_id.to_string()}),
    };
    axum::Json(json!({"workspace": workspace, "principal": principal}))
}

async fn orrery_whoami(tenant: Tenant) -> axum::Json<Value> {
    describe(&tenant.workspace_id().to_string(), tenant.principal())
}

async fn langsmith_whoami(tenant: Tenant<LangSmithApi>) -> axum::Json<Value> {
    describe(&tenant.workspace_id().to_string(), tenant.principal())
}

fn router(auth: Authenticator) -> Router {
    Router::new()
        .route("/api/v1/whoami", get(orrery_whoami))
        .route("/langsmith/whoami", get(langsmith_whoami))
        .with_state(State {
            auth: Arc::new(auth),
        })
}

/// No key caching, so revocations show at once.
fn uncached() -> AuthConfig {
    AuthConfig {
        key_cache_ttl: Duration::ZERO,
        ..AuthConfig::default()
    }
}

async fn send(router: &Router, path: &str, headers: &[(&str, &str)]) -> (StatusCode, Value) {
    let mut request = Request::get(path);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = router
        .clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 65_536)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

struct Fixture {
    db: TestDatabase,
    a: Workspace,
    b: Workspace,
    key_a: String,
}

/// Two workspaces in two organizations, and a key of the first.
async fn fixture() -> Fixture {
    let db = TestDatabase::create().await;
    let org_a = db.meta.organizations().create("a").await.unwrap();
    let org_b = db.meta.organizations().create("b").await.unwrap();
    let a = db.meta.workspaces().create(org_a.id, "a").await.unwrap();
    let b = db.meta.workspaces().create(org_b.id, "b").await.unwrap();
    #[allow(clippy::disallowed_methods)]
    let scope = a.scope();
    let key_a = db
        .meta
        .api_keys()
        .create(&scope, "test", None)
        .await
        .unwrap()
        .key
        .expose()
        .clone();
    Fixture { db, a, b, key_a }
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn valid_keys_act_in_their_workspace_on_both_surfaces() {
    let f = fixture().await;
    let router = router(Authenticator::new(
        f.db.meta.clone(),
        AuthMode::ApiKey,
        AuthConfig::default(),
    ));
    let a = f.a.id.to_string();

    for path in ["/api/v1/whoami", "/langsmith/whoami"] {
        let (status, body) = send(&router, path, &[("x-api-key", &f.key_a)]).await;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
        assert_eq!(body["workspace"], a);
        assert!(body["principal"]["api_key"].is_string());
    }
    for (path, header, malformed) in [
        ("/api/v1/whoami", "x-workspace-id", StatusCode::BAD_REQUEST),
        ("/langsmith/whoami", "x-tenant-id", StatusCode::FORBIDDEN),
    ] {
        for (value, expected) in [
            (a.clone(), StatusCode::OK),
            (f.b.id.to_string(), StatusCode::FORBIDDEN),
            ("not-a-uuid".to_owned(), malformed),
        ] {
            assert_eq!(
                send(&router, path, &[("x-api-key", &f.key_a), (header, &value)])
                    .await
                    .0,
                expected
            );
        }
    }
    // orrery's API also takes the key as a bearer token, and a workspace
    // header that matches.
    let bearer = format!("Bearer {}", f.key_a);
    let (status, body) = send(&router, "/api/v1/whoami", &[("authorization", &bearer)]).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, _) = send(
        &router,
        "/api/v1/whoami",
        &[("x-api-key", &f.key_a), ("x-workspace-id", &a)],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = send(
        &router,
        "/langsmith/whoami",
        &[("x-api-key", &f.key_a), ("x-tenant-id", &a)],
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    f.db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn wrong_unknown_and_malformed_keys_are_401() {
    let f = fixture().await;
    let router = router(Authenticator::new(
        f.db.meta.clone(),
        AuthMode::ApiKey,
        AuthConfig::default(),
    ));
    let real = ApiKey::parse_str(&f.key_a).unwrap();
    let other_secret = ApiKey::generate().unwrap().to_key_string();
    // The real prefix with another secret.
    let wrong = format!(
        "{}{}",
        real.prefix(),
        other_secret.expose().get(16..).unwrap()
    );
    let unknown = ApiKey::generate().unwrap().to_key_string().expose().clone();

    for key in [wrong.as_str(), unknown.as_str(), "orr_nope", "not a key"] {
        let (status, body) = send(&router, "/api/v1/whoami", &[("x-api-key", key)]).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{key}");
        assert_eq!(body["error"]["code"], "unauthorized");
        assert_eq!(body["error"]["message"], "invalid API key");
        let (status, body) = send(&router, "/langsmith/whoami", &[("x-api-key", key)]).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{key}");
        assert_eq!(body, json!({"detail": "invalid API key"}));
        assert!(!body.to_string().contains(key.get(4..).unwrap()));
    }
    // No key at all.
    let (status, body) = send(&router, "/api/v1/whoami", &[]).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"]["code"], "unauthorized");
    // LangSmith's OAuth and service auth are not supported, even with a
    // valid key in the bearer token.
    let bearer = format!("Bearer {}", f.key_a);
    for (name, value) in [
        ("authorization", bearer.as_str()),
        ("x-service-key", "x"),
        ("cookie", "session=x"),
    ] {
        let (status, body) = send(&router, "/langsmith/whoami", &[(name, value)]).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{name}");
        assert!(body["detail"].is_string());
    }
    // A scheme other than Bearer on orrery's API.
    let (status, _) = send(
        &router,
        "/api/v1/whoami",
        &[("authorization", "Basic dXNlcjpwYXNz")],
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    f.db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn revoked_and_expired_keys_are_401() {
    let f = fixture().await;
    let auth = Arc::new(Authenticator::new(
        f.db.meta.clone(),
        AuthMode::ApiKey,
        AuthConfig::default(),
    ));
    let router = Router::new()
        .route("/api/v1/whoami", get(orrery_whoami))
        .route("/langsmith/whoami", get(langsmith_whoami))
        .with_state(State {
            auth: Arc::clone(&auth),
        });
    #[allow(clippy::disallowed_methods)]
    let scope = f.a.scope();

    // Cached as valid first.
    let (status, _) = send(&router, "/api/v1/whoami", &[("x-api-key", &f.key_a)]).await;
    assert_eq!(status, StatusCode::OK);
    let key = ApiKey::parse_str(&f.key_a).unwrap();
    let record =
        f.db.meta
            .api_keys()
            .list(&scope)
            .await
            .unwrap()
            .into_iter()
            .find(|r| r.prefix == key.prefix())
            .unwrap();
    f.db.meta
        .api_keys()
        .revoke(&scope, record.id)
        .await
        .unwrap();
    // The process that revokes a key forgets it at once.
    auth.forget_key(key.prefix());
    for path in ["/api/v1/whoami", "/langsmith/whoami"] {
        let (status, body) = send(&router, path, &[("x-api-key", &f.key_a)]).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}");
        assert!(body.to_string().contains("revoked"), "{body}");
    }

    let expiring =
        f.db.meta
            .api_keys()
            .create(
                &scope,
                "short",
                Some(Timestamp::now().saturating_add_micros(1_500_000)),
            )
            .await
            .unwrap();
    let uncached = router_with(&f, uncached());
    let (status, _) = send(
        &uncached,
        "/api/v1/whoami",
        &[("x-api-key", expiring.key.expose())],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(1_600)).await;
    let (status, body) = send(
        &uncached,
        "/api/v1/whoami",
        &[("x-api-key", expiring.key.expose())],
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"]["message"], "the API key expired");

    f.db.drop().await;
}

fn router_with(f: &Fixture, config: AuthConfig) -> Router {
    router(Authenticator::new(
        f.db.meta.clone(),
        AuthMode::ApiKey,
        config,
    ))
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_key_cannot_act_in_another_workspace() {
    let f = fixture().await;
    let router = router(Authenticator::new(
        f.db.meta.clone(),
        AuthMode::ApiKey,
        AuthConfig::default(),
    ));
    let b = f.b.id.to_string();

    let (status, body) = send(
        &router,
        "/api/v1/whoami",
        &[("x-api-key", &f.key_a), ("x-workspace-id", &b)],
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["code"], "forbidden");
    let (status, body) = send(
        &router,
        "/langsmith/whoami",
        &[("x-api-key", &f.key_a), ("x-tenant-id", &b)],
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(body["detail"].is_string());
    // A tenant header that is not an id: 400 on orrery's API, 403 on
    // LangSmith's (never 400/404 there).
    let (status, _) = send(
        &router,
        "/api/v1/whoami",
        &[("x-api-key", &f.key_a), ("x-workspace-id", "nope")],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = send(
        &router,
        "/langsmith/whoami",
        &[("x-api-key", &f.key_a), ("x-tenant-id", "nope")],
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // The header of the other surface is not looked at.
    let (status, _) = send(
        &router,
        "/langsmith/whoami",
        &[("x-api-key", &f.key_a), ("x-workspace-id", &b)],
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    f.db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn local_mode_acts_in_the_default_workspace_and_still_checks_keys() {
    let db = TestDatabase::create().await;
    let LocalTenant {
        organization,
        workspace,
    } = db.meta.ensure_local_tenant().await.unwrap();
    let second = db
        .meta
        .workspaces()
        .create(organization.id, "second")
        .await
        .unwrap();
    let other_org = db.meta.organizations().create("other").await.unwrap();
    let foreign = db
        .meta
        .workspaces()
        .create(other_org.id, "foreign")
        .await
        .unwrap();
    #[allow(clippy::disallowed_methods)]
    let foreign_scope = foreign.scope();
    let foreign_key = db
        .meta
        .api_keys()
        .create(&foreign_scope, "k", None)
        .await
        .unwrap()
        .key;
    let router = router(Authenticator::new(
        db.meta.clone(),
        AuthMode::Local {
            organization_id: organization.id,
            workspace_id: workspace.id,
        },
        AuthConfig::default(),
    ));

    for path in ["/api/v1/whoami", "/langsmith/whoami"] {
        let (status, body) = send(&router, path, &[]).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        assert_eq!(body["workspace"], workspace.id.to_string());
        assert_eq!(body["principal"]["local"], organization.id.to_string());
    }
    for (path, header, malformed) in [
        ("/api/v1/whoami", "x-workspace-id", StatusCode::BAD_REQUEST),
        ("/langsmith/whoami", "x-tenant-id", StatusCode::FORBIDDEN),
    ] {
        for (value, expected) in [
            (workspace.id.to_string(), StatusCode::OK),
            (foreign.id.to_string(), StatusCode::FORBIDDEN),
            ("not-a-uuid".to_owned(), malformed),
        ] {
            assert_eq!(send(&router, path, &[(header, &value)]).await.0, expected);
        }
    }
    // The workspace header selects a workspace of the default
    // organization, and only those.
    let (status, body) = send(
        &router,
        "/api/v1/whoami",
        &[("x-workspace-id", &second.id.to_string())],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["workspace"], second.id.to_string());
    let (status, body) = send(
        &router,
        "/langsmith/whoami",
        &[("x-tenant-id", &second.id.to_string())],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["workspace"], second.id.to_string());
    for (path, header) in [
        ("/api/v1/whoami", "x-workspace-id"),
        ("/langsmith/whoami", "x-tenant-id"),
    ] {
        let (status, _) = send(&router, path, &[(header, &foreign.id.to_string())]).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
    }
    // Keys are still checked: a valid key acts in its own workspace (even
    // one outside the default organization), an invalid one is refused.
    let (status, body) = send(
        &router,
        "/api/v1/whoami",
        &[("x-api-key", foreign_key.expose())],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["workspace"], foreign.id.to_string());
    let (status, _) = send(&router, "/api/v1/whoami", &[("x-api-key", "orr_bad")]).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_used_key_records_its_last_use() {
    let f = fixture().await;
    let router = router(Authenticator::new(
        f.db.meta.clone(),
        AuthMode::ApiKey,
        AuthConfig::default(),
    ));
    #[allow(clippy::disallowed_methods)]
    let scope = f.a.scope();
    let (status, _) = send(&router, "/api/v1/whoami", &[("x-api-key", &f.key_a)]).await;
    assert_eq!(status, StatusCode::OK);
    // The write happens in the background.
    let mut last_used = None;
    for _ in 0..50 {
        let records = f.db.meta.api_keys().list(&scope).await.unwrap();
        last_used = records[0].last_used_at;
        if last_used.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(last_used.is_some());

    f.db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_used_worker_token_records_its_last_use() {
    let f = fixture().await;
    let tokens = f.db.meta.worker_tokens();
    let created = tokens.create("fleet").await.unwrap();
    let auth = Authenticator::new(f.db.meta.clone(), AuthMode::ApiKey, AuthConfig::default());
    auth.authenticate_worker(Some(created.token.expose()))
        .await
        .unwrap();
    // The write happens in the background.
    let mut last_used = None;
    for _ in 0..50 {
        last_used = tokens.list().await.unwrap()[0].last_used_at;
        if last_used.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(last_used.is_some());

    f.db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn forgetting_all_records_refuses_what_was_revoked_elsewhere() {
    let f = fixture().await;
    #[allow(clippy::disallowed_methods)]
    let scope = f.a.scope();
    let token = f.db.meta.worker_tokens().create("fleet").await.unwrap();
    // Long enough that only forgetting can end a cached record here.
    let config = AuthConfig {
        key_cache_ttl: Duration::from_secs(3_600),
        ..AuthConfig::default()
    };
    let auth = Authenticator::new(f.db.meta.clone(), AuthMode::ApiKey, config);
    let use_key = || auth.authenticate::<OrreryApi>(Some(&f.key_a), None);
    let use_token = || auth.authenticate_worker(Some(token.token.expose()));
    use_key().await.unwrap();
    use_token().await.unwrap();

    let key_id = f.db.meta.api_keys().list(&scope).await.unwrap()[0].id;
    let keys = f.db.meta.api_keys();
    keys.revoke(&scope, key_id).await.unwrap().unwrap();
    let tokens = f.db.meta.worker_tokens();
    tokens.revoke(token.record.id).await.unwrap().unwrap();
    assert!(use_key().await.is_ok(), "the cached record was in use");
    assert!(use_token().await.is_ok(), "the cached record was in use");

    auth.forget_all();
    assert_eq!(use_key().await.unwrap_err(), AuthError::RevokedKey);
    assert_eq!(
        use_token().await.unwrap_err(),
        AuthError::InvalidWorkerToken
    );

    f.db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn worker_tokens_and_job_keys_are_refused_by_name_outside_their_routes() {
    let f = fixture().await;
    let router = router(Authenticator::new(
        f.db.meta.clone(),
        AuthMode::ApiKey,
        uncached(),
    ));
    let (status, body) = send(&router, "/api/v1/whoami", &[("x-api-key", "orrw_x")]).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        body["error"]["message"],
        "worker tokens are accepted only by the worker API"
    );
    let (status, body) = send(&router, "/api/v1/whoami", &[("x-api-key", "orrj_x")]).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        body["error"]["message"],
        "a job key cannot use this endpoint"
    );

    f.db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn local_mode_reads_nothing_for_its_own_default_workspace() {
    let f = fixture().await;
    let meta = f.db.meta.clone();
    let auth = Authenticator::new(
        meta.clone(),
        AuthMode::Local {
            organization_id: f.a.organization_id,
            workspace_id: f.a.id,
        },
        uncached(),
    );
    meta.close().await;
    let header = f.a.id.to_string();
    let tenant = auth.authenticate::<OrreryApi>(None, Some(&header)).await;
    assert_eq!(tenant.unwrap().workspace_id(), f.a.id);

    f.db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn the_authenticator_prints_its_mode_and_no_credentials() {
    let f = fixture().await;
    let token = WorkerToken::generate().unwrap();
    let auth = Authenticator::new(f.db.meta.clone(), AuthMode::ApiKey, AuthConfig::default())
        .with_local_worker_token(&token);
    assert_eq!(format!("{auth:?}"), "Authenticator { mode: ApiKey, .. }");

    f.db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn an_unreachable_database_is_503_not_401() {
    let f = fixture().await;
    let meta = f.db.meta.clone();
    let router = router(Authenticator::new(
        meta.clone(),
        AuthMode::ApiKey,
        uncached(),
    ));
    meta.close().await;
    let (status, body) = send(&router, "/langsmith/whoami", &[("x-api-key", &f.key_a)]).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    f.db.drop().await;
}
