//! API key roles against real Postgres and ClickHouse (ADR 0034): a member
//! key cannot create or revoke an admin key, an admin key and the local
//! user can, a job key manages no keys, and a key of one workspace never
//! reaches another workspace's keys.

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::too_many_lines
)]

mod support;

use axum::Router;
use axum::http::{Method, StatusCode};
use orrery_core::ids::WorkspaceScope;
use orrery_core::job::JobKind;
use orrery_meta::ApiKeyRole;
use orrery_queue::{JobQueue, NewJob, QueueConfig};
use serde_json::{Value, json};
use support::{Answer, Fixture, request, send};

/// `POST /api/v1/api-keys` with `key`.
async fn create(router: &Router, key: Option<&str>, body: &Value) -> Answer {
    send(
        router,
        request(Method::POST, "/api/v1/api-keys", key, Some(body)),
    )
    .await
}

/// `DELETE /api/v1/api-keys/{id}` with `key`.
async fn revoke(router: &Router, key: Option<&str>, id: &str) -> Answer {
    send(
        router,
        request(Method::DELETE, &format!("/api/v1/api-keys/{id}"), key, None),
    )
    .await
}

/// An admin key of `scope`, created in the store: its id and full key.
async fn admin_key(f: &Fixture, scope: &WorkspaceScope) -> (String, String) {
    let created =
        f.pg.meta
            .api_keys()
            .create_with_role(scope, "ops", None, ApiKeyRole::Admin)
            .await
            .unwrap();
    (created.record.id.to_string(), created.key.expose().clone())
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn member_keys_cannot_raise_themselves_to_admin() {
    let f = Fixture::new().await;
    let router = f.router();
    let member = f.key.as_str();

    // A member key creates member keys, by default and by name, and no
    // admin key.
    let created = create(&router, Some(member), &json!({"name": "ci"})).await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    assert_eq!(created.body["role"], "member");
    let named = create(
        &router,
        Some(member),
        &json!({"name": "ci2", "role": "member"}),
    )
    .await;
    assert_eq!(named.status, StatusCode::CREATED, "{}", named.body);
    assert_eq!(named.body["role"], "member");
    let refused = create(
        &router,
        Some(member),
        &json!({"name": "root", "role": "admin"}),
    )
    .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    assert_eq!(
        refused.body["error"]["code"], "forbidden",
        "{}",
        refused.body
    );
    for bad in [json!("owner"), json!("Admin"), json!(""), json!(1)] {
        let answer = create(&router, Some(member), &json!({"name": "x", "role": bad})).await;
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
    let listed = send(
        &router,
        request(Method::GET, "/api/v1/api-keys", Some(member), None),
    )
    .await;
    let roles: Vec<&str> = listed.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["role"].as_str().unwrap())
        .collect();
    assert_eq!(roles, ["member"; 3], "{}", listed.body);

    // A member key revokes a member key, and no admin key.
    let (admin_id, admin) = admin_key(&f, &f.scope).await;
    let refused = revoke(&router, Some(member), &admin_id).await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    let stored =
        f.pg.meta
            .api_keys()
            .get(&f.scope, admin_id.parse().unwrap())
            .await
            .unwrap()
            .unwrap();
    assert_eq!(stored.revoked_at, None);
    assert_eq!(stored.role, ApiKeyRole::Admin);
    let member_id = created.body["id"].as_str().unwrap();
    assert_eq!(
        revoke(&router, Some(member), member_id).await.status,
        StatusCode::NO_CONTENT
    );

    // An admin key creates and revokes admin keys.
    let second = create(
        &router,
        Some(&admin),
        &json!({"name": "ops2", "role": "admin"}),
    )
    .await;
    assert_eq!(second.status, StatusCode::CREATED, "{}", second.body);
    assert_eq!(second.body["role"], "admin");
    let second_key = second.body["key"].as_str().unwrap();
    assert_eq!(
        revoke(&router, Some(second_key), &admin_id).await.status,
        StatusCode::NO_CONTENT
    );
    // The revoked admin key is refused at once in this process.
    assert_eq!(
        create(&router, Some(&admin), &json!({"name": "late"}))
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn keys_of_one_workspace_never_manage_another_workspaces_keys() {
    let f = Fixture::new().await;
    let router = f.router();
    let other =
        f.pg.meta
            .workspaces()
            .create(f.organization, "other")
            .await
            .unwrap();
    #[allow(clippy::disallowed_methods)]
    let other_scope = other.scope();
    let (_, other_admin) = admin_key(&f, &other_scope).await;
    let (local_admin_id, _) = admin_key(&f, &f.scope).await;
    let member_id =
        f.pg.meta
            .api_keys()
            .list(&f.scope)
            .await
            .unwrap()
            .into_iter()
            .find(|key| key.role == ApiKeyRole::Member)
            .unwrap()
            .id
            .to_string();

    // Another workspace's admin key finds neither key.
    for id in [&local_admin_id, &member_id] {
        let answer = revoke(&router, Some(&other_admin), id).await;
        assert_eq!(answer.status, StatusCode::NOT_FOUND, "{}", answer.body);
    }
    // Naming this workspace in the header is refused.
    let mut named = request(
        Method::POST,
        "/api/v1/api-keys",
        Some(&other_admin),
        Some(&json!({"name": "x", "role": "admin"})),
    );
    named.headers_mut().insert(
        "x-workspace-id",
        f.scope.workspace_id().to_string().parse().unwrap(),
    );
    assert_eq!(send(&router, named).await.status, StatusCode::FORBIDDEN);
    for key in f.pg.meta.api_keys().list(&f.scope).await.unwrap() {
        assert_eq!(key.revoked_at, None, "{key:?}");
    }
    // The admin key's own workspace holds its new admin key.
    let created = create(
        &router,
        Some(&other_admin),
        &json!({"name": "x", "role": "admin"}),
    )
    .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    assert_eq!(
        f.pg.meta.api_keys().list(&other_scope).await.unwrap().len(),
        2
    );
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn the_local_user_is_an_admin_and_job_keys_manage_no_keys() {
    let f = Fixture::local().await;
    let router = f.router();

    // Local mode, without a key, creates and revokes admin keys.
    let created = create(&router, None, &json!({"name": "ops", "role": "admin"})).await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    assert_eq!(created.body["role"], "admin");
    let id = created.body["id"].as_str().unwrap();
    assert_eq!(
        revoke(&router, None, id).await.status,
        StatusCode::NO_CONTENT
    );
    // A member key presented in local mode is still a member.
    let refused = create(
        &router,
        Some(&f.key),
        &json!({"name": "root", "role": "admin"}),
    )
    .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);

    // A leased job's key is refused by key management before anything is
    // read, whatever role it asks for.
    let queue = JobQueue::new(f.pg.meta.pool().clone(), QueueConfig::default());
    queue
        .enqueue(
            &f.scope,
            &[NewJob::new(JobKind::new("credential_check").unwrap(), "k")],
        )
        .await
        .unwrap();
    let token = f.pg.meta.worker_tokens().create("fleet").await.unwrap();
    let leased = send(
        &router,
        request(
            Method::POST,
            "/api/v1/worker/jobs/lease",
            Some(token.token.expose()),
            Some(&json!({"worker_id": "w", "kinds": ["credential_check"], "wait_seconds": 0})),
        ),
    )
    .await;
    let job_key = leased.body["jobs"][0]["job_key"]
        .as_str()
        .unwrap()
        .to_owned();
    let (admin_id, _) = admin_key(&f, &f.scope).await;
    for body in [json!({"name": "j"}), json!({"name": "j", "role": "admin"})] {
        let answer = create(&router, Some(&job_key), &body).await;
        assert_eq!(answer.status, StatusCode::FORBIDDEN, "{}", answer.body);
    }
    assert_eq!(
        revoke(&router, Some(&job_key), &admin_id).await.status,
        StatusCode::FORBIDDEN
    );
    let keys = f.pg.meta.api_keys().list(&f.scope).await.unwrap();
    assert!(keys.iter().all(|key| key.name != "j"), "{keys:?}");
    assert!(
        keys.iter()
            .any(|key| key.id.to_string() == admin_id && key.revoked_at.is_none())
    );
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn keys_written_without_a_role_are_members() {
    let f = Fixture::new().await;
    // A binary of the previous schema inserts no role.
    let key = orrery_core::api_key::ApiKey::generate().unwrap();
    sqlx::query(
        "INSERT INTO api_keys (workspace_id, name, prefix, secret_sha256) VALUES ($1, 'old', $2, $3)",
    )
    .bind(f.scope.workspace_id().as_uuid())
    .bind(key.prefix())
    .bind(key.secret_sha256().as_slice())
    .execute(f.pg.meta.pool())
    .await
    .unwrap();
    let stored =
        f.pg.meta
            .api_keys()
            .lookup(key.prefix())
            .await
            .unwrap()
            .unwrap();
    assert_eq!(stored.role, ApiKeyRole::Member);
    // The column admits the two roles only.
    let err = sqlx::query("UPDATE api_keys SET role = 'owner' WHERE prefix = $1")
        .bind(key.prefix())
        .execute(f.pg.meta.pool())
        .await
        .unwrap_err();
    assert!(err.to_string().contains("check"), "{err}");
    let router = f.router();
    let refused = create(
        &router,
        Some(&key.to_key_string().expose().clone()),
        &json!({"name": "x", "role": "admin"}),
    )
    .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    f.drop().await;
}
