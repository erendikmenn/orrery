//! What each kind of read may take, against the real ClickHouse from
//! `deploy/docker-compose.yml` (`just test-integration`): pages and point
//! reads have the short deadline, aggregates and ingest's own reads do not,
//! and an expired read never leaves more queries in ClickHouse than there are
//! heavy-read turns.

// Test code: failures panic.
#![allow(clippy::expect_used, clippy::indexing_slicing, clippy::unwrap_used)]

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use common::{TestDb, at, event, identity, project, scope};
use orrery_core::feedback::NewFeedback;
use orrery_core::ids::{FeedbackId, RunId, TraceId, WorkspaceScope};
use orrery_core::query::{RunQuery, TimeRange};
use orrery_core::run::{EventKind, RunFields, RunType};
use orrery_core::stats::{StatsInterval, StatsQuery};
use orrery_storage::{ClickHouseStorage, Storage, StorageError, WriteBatch};

const RUNS: i64 = 60_000;

/// `RUNS` finished root runs, spread over one hour.
async fn seed(db: &TestDb, scope: WorkspaceScope) -> RunId {
    let mut last = RunId::new_v7();
    for chunk in (0..RUNS).collect::<Vec<_>>().chunks(10_000) {
        let events = chunk
            .iter()
            .map(|n| {
                last = RunId::new_v7();
                let start = at(n % 3_600);
                event(
                    identity(scope, TraceId::from_uuid(last.as_uuid()), last, start),
                    EventKind::Start,
                    u64::try_from(n + 1).unwrap(),
                    start,
                    RunFields {
                        run_type: Some(RunType::new("llm")),
                        end_time: Some(start.saturating_add_micros(1_000 * (n % 977))),
                        ..RunFields::default()
                    },
                )
            })
            .collect();
        db.storage
            .write(WriteBatch::of_events(scope, events))
            .await
            .unwrap();
    }
    last
}

fn stats_query() -> StatsQuery {
    StatsQuery {
        from: at(0),
        to: at(3_600),
        interval: StatsInterval::OneHour,
        root_only: true,
    }
}

const fn unavailable<T>(read: &Result<T, StorageError>) -> bool {
    matches!(read, Err(StorageError::Unavailable { .. }))
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn only_user_reads_of_runs_and_pages_have_the_short_deadline() {
    let db = TestDb::new().await;
    let scope = scope();
    let run = seed(&db, scope).await;
    let mut config = common::config(&db.name);
    // Shorter than any query: every read under it expires.
    config.reads.deadline = Duration::from_micros(1);
    let store = ClickHouseStorage::new(config).unwrap();

    let stats = store
        .project_stats(&scope, project(), &stats_query())
        .await
        .unwrap();
    assert_eq!(stats.totals.run_count, u64::try_from(RUNS).unwrap());
    let range = TimeRange {
        from: at(0),
        to: at(3_600),
    };
    let totals = store
        .project_totals(&scope, project(), &range, true)
        .await
        .unwrap();
    assert_eq!(totals.run_count, u64::try_from(RUNS).unwrap());
    assert_eq!(
        store.ingest_identities(&scope, &[run]).await.unwrap().len(),
        1
    );
    let mut entry = NewFeedback::new(FeedbackId::new_v7(), "quality");
    entry.run_id = Some(run);
    assert_eq!(
        store
            .prepare_feedback(&scope, vec![entry])
            .await
            .unwrap()
            .len(),
        1
    );

    assert!(unavailable(&store.run_identities(&scope, &[run]).await));
    assert!(unavailable(&store.get_run(&scope, run, None).await));
    assert!(unavailable(
        &store
            .query_runs(&scope, &RunQuery::new(vec![project()], range))
            .await
    ));
    store.shutdown().await;
    db.drop().await;
}

/// The check that keeps an aggregate alive runs under a limit of its own:
/// ClickHouse refuses `SELECT 1` under the 1 ms a read deadline this short
/// turns into, so an aggregate slower than the first check would fail.
#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn the_liveness_check_is_not_held_to_a_short_read_deadline() {
    let db = TestDb::new().await;
    let mut config = common::config(&db.name);
    config.reads.deadline = Duration::from_micros(1);
    let store = ClickHouseStorage::new(config).unwrap();
    assert_eq!(store.liveness_check().await.unwrap(), 1);
    store.shutdown().await;
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn expired_reads_leave_no_more_queries_in_clickhouse_than_turns() {
    const TURNS: usize = 2;
    let db = TestDb::new().await;
    let scope = scope();
    seed(&db, scope).await;
    let mut config = common::config(&db.name);
    config.reads.heavy_concurrency = TURNS;
    config.reads.aggregate_deadline = Duration::from_millis(15);
    let store = ClickHouseStorage::new(config).unwrap();

    let running = |raw: clickhouse::Client, database: String| async move {
        raw.query(
            "SELECT count() FROM system.processes \
             WHERE current_database = ? AND query NOT LIKE '%system.processes%'",
        )
        .bind(database)
        .fetch_one::<u64>()
        .await
        .unwrap()
    };
    let stop = Arc::new(AtomicBool::new(false));
    let expired = Arc::new(AtomicUsize::new(0));
    let mut clients = Vec::new();
    for _ in 0..12 {
        let (store, stop, expired) = (store.clone(), Arc::clone(&stop), Arc::clone(&expired));
        clients.push(tokio::spawn(async move {
            while !stop.load(Ordering::SeqCst) {
                let read = store.project_stats(&scope, project(), &stats_query()).await;
                if unavailable(&read) {
                    expired.fetch_add(1, Ordering::SeqCst);
                }
            }
        }));
    }
    let started = Instant::now();
    let mut peak = 0;
    while started.elapsed() < Duration::from_secs(3) {
        peak = peak.max(running(db.raw.clone(), db.name.clone()).await);
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    stop.store(true, Ordering::SeqCst);
    for client in clients {
        client.await.unwrap();
    }
    assert!(expired.load(Ordering::SeqCst) > 0, "no read ever expired");
    assert!(
        peak <= u64::try_from(TURNS).unwrap(),
        "{peak} queries ran at once"
    );

    // Nothing keeps running after the clients are gone.
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(running(db.raw.clone(), db.name.clone()).await, 0);
    store.shutdown().await;
    db.drop().await;
}
