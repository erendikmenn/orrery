//! The deployment's schema migration lock (`orrery_meta::lock_schema`):
//! startup fails fast when Postgres does not answer (AC CFG-009), and a
//! process waits, past that deadline, while another one holds the lock.
//!
//! The lock first opened its session with no deadline, so `orrery migrate`
//! and every start with migration on hung without a word against a Postgres
//! that accepts connections and never answers; the pool it replaced gave up
//! after `acquire_timeout`.

// Test code: failures panic.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::time::{Duration, Instant};

use orrery_core::error::{ErrorCode, HasErrorCode as _};
use orrery_meta::PostgresConfig;
use orrery_meta::testing::TestDatabase;
use tokio::net::TcpListener;

#[tokio::test]
async fn the_schema_lock_fails_fast_when_postgres_does_not_answer() {
    // The kernel accepts the connection; nothing ever reads or answers it.
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = silent.local_addr().unwrap().port();
    let config = PostgresConfig {
        url: format!("postgres://orrery:orrery-dev@127.0.0.1:{port}/orrery").into(),
        max_connections: 1,
        acquire_timeout: Duration::from_millis(500),
    };

    let started = Instant::now();
    let result = tokio::time::timeout(Duration::from_secs(20), orrery_meta::lock_schema(&config))
        .await
        .expect("lock_schema must give up on a Postgres that does not answer");
    let elapsed = started.elapsed();

    let error = result.expect_err("no lock from a silent server");
    assert_eq!(error.error_code(), ErrorCode::Unavailable, "{error}");
    assert!(error.to_string().contains("did not answer"), "{error}");
    assert!(
        elapsed < Duration::from_secs(5),
        "gave up after {elapsed:?}, not after the 500 ms deadline"
    );
    drop(silent);
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_second_process_waits_for_the_schema_lock_past_the_deadline() {
    let db = TestDatabase::create().await;
    let config = PostgresConfig {
        acquire_timeout: Duration::from_millis(300),
        ..db.config.clone()
    };

    let held = orrery_meta::lock_schema(&config).await.unwrap();
    let waiter = tokio::spawn({
        let config = config.clone();
        async move { orrery_meta::lock_schema(&config).await }
    });
    // Ten deadlines: the wait for a live holder is not a request deadline.
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(
        !waiter.is_finished(),
        "the second process took the lock, or gave up, while the first held it"
    );

    held.release(config.acquire_timeout).await.unwrap();
    let second = tokio::time::timeout(Duration::from_secs(10), waiter)
        .await
        .expect("the second process takes the lock once it is released")
        .unwrap()
        .unwrap();
    second.release(config.acquire_timeout).await.unwrap();
    db.drop().await;
}
