//! B-2 transaction boundaries for cache invalidation notifications.
#![allow(clippy::unwrap_used, clippy::disallowed_methods)]
use orrery_core::time::Timestamp;
use orrery_meta::testing::TestDatabase;
use std::time::Duration;

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_key_notices_follow_commits_not_rollbacks_or_usage() {
    let db = TestDatabase::create().await;
    let tenant = db.meta.ensure_local_tenant().await.unwrap();
    let scope = tenant.workspace.scope();
    let mut listener = sqlx::postgres::PgListener::connect_with(db.meta.pool())
        .await
        .unwrap();
    listener.listen("orrery_cache").await.unwrap();
    let key = db
        .meta
        .api_keys()
        .create(&scope, "notice", None)
        .await
        .unwrap();
    db.meta
        .api_keys()
        .touch(key.record.id, Timestamp::now())
        .await
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(100), listener.recv())
            .await
            .is_err()
    );
    let mut transaction = db.meta.pool().begin().await.unwrap();
    sqlx::query("UPDATE api_keys SET revoked_at=now() WHERE prefix=$1")
        .bind(&key.record.prefix)
        .execute(&mut *transaction)
        .await
        .unwrap();
    transaction.rollback().await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(100), listener.recv())
            .await
            .is_err()
    );
    assert_eq!(
        db.meta
            .api_keys()
            .get(&scope, key.record.id)
            .await
            .unwrap()
            .unwrap()
            .revoked_at,
        None
    );
    for sql in [
        "UPDATE api_keys SET expires_at=now()+interval '1 hour' WHERE prefix=$1",
        "UPDATE api_keys SET revoked_at=now() WHERE prefix=$1",
        "DELETE FROM api_keys WHERE prefix=$1",
    ] {
        assert_eq!(
            sqlx::query(sql)
                .bind(&key.record.prefix)
                .execute(db.meta.pool())
                .await
                .unwrap()
                .rows_affected(),
            1
        );
        let notice = tokio::time::timeout(Duration::from_secs(5), listener.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(notice.channel(), "orrery_cache");
        assert_eq!(notice.payload(), format!("api_key:{}", key.record.prefix));
    }
    assert!(
        db.meta
            .api_keys()
            .lookup(&key.record.prefix)
            .await
            .unwrap()
            .is_none()
    );
    drop(listener);
    db.drop().await;
}
