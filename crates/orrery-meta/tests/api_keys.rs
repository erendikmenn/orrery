//! API keys against a real Postgres.

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

mod common;

use common::TestDb;
use orrery_core::api_key::ApiKey;
use orrery_core::ids::ApiKeyId;
use orrery_core::time::Timestamp;
use orrery_meta::{API_KEY_PREFIX_CONSTRAINT, KeyRejection};

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn created_keys_authenticate_and_store_no_secret() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    let keys = db.meta.api_keys();

    let created = keys.create(&scope, "ci", None).await.unwrap();
    let key = ApiKey::parse(&created.key).unwrap();
    assert_eq!(key.prefix(), created.record.prefix);
    assert_eq!(created.record.workspace_id, scope.workspace_id());
    assert_eq!(created.record.name, "ci");
    assert_eq!(created.record.revoked_at, None);
    assert_eq!(created.record.last_used_at, None);

    let stored = keys.lookup(key.prefix()).await.unwrap().unwrap();
    assert_eq!(stored.id, created.record.id);
    assert_eq!(stored.workspace_id, scope.workspace_id());
    assert_eq!(stored.check(&key, Timestamp::now()), Ok(()));
    let wrong = ApiKey::generate().unwrap();
    assert_eq!(
        stored.check(&wrong, Timestamp::now()),
        Err(KeyRejection::Invalid)
    );
    assert_eq!(keys.lookup(wrong.prefix()).await.unwrap(), None);

    // Neither the key nor its secret is anywhere in the row.
    let secret = created.key.expose().get(17..).unwrap();
    let row: String = sqlx::query_scalar("SELECT row_to_json(api_keys)::text FROM api_keys")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert!(!row.contains(secret), "{row}");

    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn revoked_and_expired_keys_are_rejected() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    let keys = db.meta.api_keys();

    let created = keys.create(&scope, "to revoke", None).await.unwrap();
    let key = ApiKey::parse(&created.key).unwrap();
    let revoked = keys
        .revoke(&scope, created.record.id)
        .await
        .unwrap()
        .unwrap();
    let revoked_at = revoked.revoked_at.unwrap();
    // Revoking again keeps the first time.
    let again = keys
        .revoke(&scope, created.record.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(again.revoked_at, Some(revoked_at));
    let stored = keys.lookup(key.prefix()).await.unwrap().unwrap();
    assert_eq!(
        stored.check(&key, Timestamp::now()),
        Err(KeyRejection::Revoked)
    );

    let expires_at = Timestamp::now().saturating_add_micros(60_000_000);
    let expiring = keys
        .create(&scope, "expiring", Some(expires_at))
        .await
        .unwrap();
    assert_eq!(expiring.record.expires_at, Some(expires_at));
    let key = ApiKey::parse(&expiring.key).unwrap();
    let stored = keys.lookup(key.prefix()).await.unwrap().unwrap();
    assert_eq!(stored.check(&key, Timestamp::now()), Ok(()));
    assert_eq!(stored.check(&key, expires_at), Err(KeyRejection::Expired));

    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn keys_belong_to_one_workspace() {
    let db = TestDb::new().await;
    let a = db.scope().await;
    let b = db.scope().await;
    let keys = db.meta.api_keys();

    let first = keys.create(&a, "first", None).await.unwrap();
    let second = keys.create(&a, "second", None).await.unwrap();
    keys.create(&b, "b", None).await.unwrap();

    let listed = keys.list(&a).await.unwrap();
    assert_eq!(listed, [second.record.clone(), first.record.clone()]);
    assert_eq!(
        keys.get(&a, first.record.id).await.unwrap(),
        Some(first.record.clone())
    );

    // b can neither see nor revoke a's keys.
    assert_eq!(keys.get(&b, first.record.id).await.unwrap(), None);
    assert_eq!(keys.revoke(&b, first.record.id).await.unwrap(), None);
    assert_eq!(keys.revoke(&a, ApiKeyId::new_v7()).await.unwrap(), None);
    assert_eq!(keys.list(&b).await.unwrap().len(), 1);
    let key = ApiKey::parse(&first.key).unwrap();
    let stored = keys.lookup(key.prefix()).await.unwrap().unwrap();
    assert_eq!(stored.workspace_id, a.workspace_id());
    assert_eq!(stored.revoked_at, None);

    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn registered_keys_keep_their_prefix_and_secret() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    let other = db.scope().await;
    let keys = db.meta.api_keys();

    let key = ApiKey::generate().unwrap();
    let record = keys
        .register(&scope, "bootstrap", &key, None)
        .await
        .unwrap();
    assert_eq!(record.prefix, key.prefix());
    let stored = keys.lookup(key.prefix()).await.unwrap().unwrap();
    assert_eq!(stored.check(&key, Timestamp::now()), Ok(()));

    // A prefix is unique across workspaces.
    let err = keys.register(&other, "copy", &key, None).await.unwrap_err();
    assert!(err.violates(API_KEY_PREFIX_CONSTRAINT), "{err}");

    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn last_use_only_moves_forward() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    let keys = db.meta.api_keys();
    let created = keys.create(&scope, "used", None).await.unwrap();
    let id = created.record.id;

    let later = Timestamp::parse("2026-10-27T12:00:00Z").unwrap();
    let earlier = Timestamp::parse("2026-10-27T11:00:00Z").unwrap();
    keys.touch(id, later).await.unwrap();
    keys.touch(id, earlier).await.unwrap();
    let record = keys.get(&scope, id).await.unwrap().unwrap();
    assert_eq!(record.last_used_at, Some(later));

    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_taken_prefix_is_retried_with_a_fresh_key() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    db.refuse_inserts("api_keys", API_KEY_PREFIX_CONSTRAINT, 2)
        .await;

    let created = db.meta.api_keys().create(&scope, "ci", None).await.unwrap();
    assert_eq!(db.insert_attempts().await, 3);
    let key = ApiKey::parse(&created.key).unwrap();
    let stored = db.meta.api_keys().lookup(key.prefix()).await.unwrap();
    assert_eq!(stored.unwrap().check(&key, Timestamp::now()), Ok(()));

    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn creating_a_key_gives_up_after_three_taken_prefixes() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    // A fourth try would pass, so a limit that is not three shows.
    db.refuse_inserts("api_keys", API_KEY_PREFIX_CONSTRAINT, 3)
        .await;

    let err = db
        .meta
        .api_keys()
        .create(&scope, "ci", None)
        .await
        .unwrap_err();
    assert!(err.violates(API_KEY_PREFIX_CONSTRAINT), "{err}");
    assert_eq!(db.insert_attempts().await, 3);

    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn another_conflict_is_not_retried_as_a_taken_prefix() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    db.refuse_inserts("api_keys", "api_keys_other_key", 1).await;

    let err = db
        .meta
        .api_keys()
        .create(&scope, "ci", None)
        .await
        .unwrap_err();
    assert!(err.violates("api_keys_other_key"), "{err}");
    assert_eq!(db.insert_attempts().await, 1);

    db.drop().await;
}
