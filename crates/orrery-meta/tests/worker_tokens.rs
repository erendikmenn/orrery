//! Worker tokens against a real Postgres.

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

mod common;

use common::TestDb;
use orrery_core::ids::WorkerTokenId;
use orrery_core::time::Timestamp;
use orrery_core::worker_token::WorkerToken;

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn tokens_authenticate_until_revoked_and_store_no_secret() {
    let db = TestDb::new().await;
    let tokens = db.meta.worker_tokens();
    let created = tokens.create("eval-fleet").await.unwrap();
    let token = WorkerToken::parse_str(created.token.expose()).unwrap();
    assert_eq!(token.prefix(), created.record.prefix);
    assert_eq!(created.record.name, "eval-fleet");

    let stored = tokens.lookup(token.prefix()).await.unwrap().unwrap();
    assert_eq!(stored.id, created.record.id);
    assert!(stored.check(&token, Timestamp::now()));
    let wrong = WorkerToken::generate().unwrap();
    assert!(!stored.check(&wrong, Timestamp::now()));
    assert_eq!(tokens.lookup(wrong.prefix()).await.unwrap(), None);

    // Neither the token nor its secret is anywhere in the row.
    let secret = created.token.expose().get(18..).unwrap();
    let row: String =
        sqlx::query_scalar("SELECT row_to_json(worker_tokens)::text FROM worker_tokens")
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert!(!row.contains(secret), "{row}");

    tokens
        .touch(created.record.id, Timestamp::now())
        .await
        .unwrap();
    let second = tokens.create("other").await.unwrap();
    let listed = tokens.list().await.unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].id, second.record.id, "newest first");
    assert!(listed[1].last_used_at.is_some());

    let revoked = tokens.revoke(created.record.id).await.unwrap().unwrap();
    let first_revocation = revoked.revoked_at.unwrap();
    let again = tokens.revoke(created.record.id).await.unwrap().unwrap();
    assert_eq!(again.revoked_at, Some(first_revocation));
    let stored = tokens.lookup(token.prefix()).await.unwrap().unwrap();
    assert!(!stored.check(&token, Timestamp::now()));
    assert_eq!(tokens.revoke(WorkerTokenId::new_v7()).await.unwrap(), None);

    db.drop().await;
}
