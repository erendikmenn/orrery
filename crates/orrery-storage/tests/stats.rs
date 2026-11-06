//! Project statistics against the real ClickHouse from
//! `deploy/docker-compose.yml` (`just test-integration`).

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

mod common;

use common::{TestDb, at, event, identity, project, scope};
use orrery_core::ids::{ProjectId, RunId, TraceId, WorkspaceId, WorkspaceScope};
use orrery_core::query::TimeRange;
use orrery_core::run::{EventKind, Payload, RunEvent, RunFields, RunType};
use orrery_core::stats::{StatsInterval, StatsQuery};
use orrery_core::usage::{CostUsage, TokenUsage, Usd};
use orrery_storage::{Storage, StorageError, WriteBatch};
use uuid::Uuid;

/// A root run started at `start` seconds lasting `latency_ms` (open when
/// `None`), with an llm child of 10 tokens (6 + 4) costing $0.001.
fn root_with_llm(
    scope: WorkspaceScope,
    start: i64,
    latency_ms: Option<i64>,
    failed: bool,
    first_token_ms: Option<i64>,
) -> Vec<RunEvent> {
    let uuid = Uuid::now_v7();
    let (trace, run) = (TraceId::from_uuid(uuid), RunId::from_uuid(uuid));
    let root = identity(scope, trace, run, at(start));
    let mut events = vec![event(
        root,
        EventKind::Start,
        1,
        at(start),
        RunFields {
            run_type: Some(RunType::new("chain")),
            first_token_time: first_token_ms.map(|ms| at(start).saturating_add_micros(ms * 1_000)),
            ..RunFields::default()
        },
    )];
    if let Some(latency) = latency_ms {
        let end = at(start).saturating_add_micros(latency * 1_000);
        events.push(event(
            root,
            EventKind::End,
            2,
            end,
            RunFields {
                end_time: Some(end),
                error: failed.then(|| Payload::inline("\"failed\"")),
                // Repeats the child's usage: never counted.
                tokens: TokenUsage {
                    total_tokens: Some(10),
                    ..TokenUsage::default()
                },
                ..RunFields::default()
            },
        ));
    }
    let child = identity(scope, trace, RunId::new_v7(), at(start));
    let child_end = at(start).saturating_add_micros(50_000);
    events.push(event(
        child,
        EventKind::End,
        3,
        child_end,
        RunFields {
            parent_run_id: Some(run),
            run_type: Some(RunType::new("llm")),
            end_time: Some(child_end),
            tokens: TokenUsage {
                prompt_tokens: Some(6),
                completion_tokens: Some(4),
                total_tokens: Some(10),
            },
            cost: CostUsage {
                total_cost: Usd::from_dollars(0.001),
                ..CostUsage::default()
            },
            ..RunFields::default()
        },
    ));
    events
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn token_sums_saturate_instead_of_wrapping() {
    let db = TestDb::new().await;
    let scope = scope();
    let mut events = Vec::new();
    for (start, tokens) in [(0, u64::MAX), (60, u64::MAX), (120, u64::MAX), (180, 3_103)] {
        let mut run = root_with_llm(scope, start, Some(100), false, None);
        for event in &mut run {
            if event.fields.run_type.is_some() && event.fields.parent_run_id.is_some() {
                event.fields.tokens = TokenUsage {
                    prompt_tokens: Some(tokens),
                    completion_tokens: Some(1),
                    total_tokens: Some(tokens),
                };
            }
        }
        events.extend(run);
    }
    db.storage
        .write(WriteBatch::of_events(scope, events))
        .await
        .unwrap();
    let query = StatsQuery {
        from: at(0),
        to: at(3_600),
        interval: StatsInterval::OneHour,
        root_only: true,
    };
    let stats = db
        .storage
        .project_stats(&scope, project(), &query)
        .await
        .unwrap();
    assert_eq!(stats.totals.prompt_tokens, u64::MAX);
    assert_eq!(stats.totals.total_tokens, u64::MAX);
    assert_eq!(stats.totals.completion_tokens, 4);
    assert_eq!(stats.buckets[0].prompt_tokens, u64::MAX);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
#[allow(clippy::too_many_lines)]
async fn stats_bucket_counts_latencies_and_model_usage() {
    let db = TestDb::new().await;
    let scope = scope();
    let mut events = Vec::new();
    // Hour 0: four ended roots, one failed.
    for (i, latency) in [100, 200, 300, 400].into_iter().enumerate() {
        let start = i64::try_from(i).unwrap() * 60;
        events.extend(root_with_llm(scope, start, Some(latency), i == 1, None));
    }
    // Hour 1: nothing. Hour 2: two open roots and one ended, streaming,
    // whose model runs have tokens but no known cost.
    let mut unpriced = Vec::new();
    unpriced.extend(root_with_llm(scope, 7_200, None, false, None));
    unpriced.extend(root_with_llm(scope, 7_260, None, false, None));
    unpriced.extend(root_with_llm(scope, 7_320, Some(1_000), false, Some(250)));
    for event in &mut unpriced {
        event.fields.cost = CostUsage::default();
    }
    events.extend(unpriced);
    // Outside the range, and in another project or workspace.
    events.extend(root_with_llm(scope, 10_800, Some(5), false, None));
    let mut elsewhere = root_with_llm(scope, 30, Some(5), false, None);
    let other_project = ProjectId::new_v7();
    for event in &mut elsewhere {
        event.identity.project_id = other_project;
    }
    events.extend(elsewhere);
    db.storage
        .write(WriteBatch::of_events(scope, events))
        .await
        .unwrap();
    let intruder = WorkspaceScope::new(WorkspaceId::new_v7());
    db.storage
        .write(WriteBatch::of_events(
            intruder,
            root_with_llm(intruder, 0, Some(9), true, None),
        ))
        .await
        .unwrap();

    let query = StatsQuery {
        from: at(0),
        to: at(10_800),
        interval: StatsInterval::OneHour,
        root_only: true,
    };
    let stats = db
        .storage
        .project_stats(&scope, project(), &query)
        .await
        .unwrap();
    assert_eq!(stats.buckets.len(), 3);
    let bucket_starts: Vec<_> = stats.buckets.iter().map(|b| b.start).collect();
    assert_eq!(bucket_starts, [at(0), at(3_600), at(7_200)]);

    let first = &stats.buckets[0];
    assert_eq!((first.run_count, first.error_count), (4, 1));
    assert_eq!(first.error_rate, Some(0.25));
    let p50 = first.latency_p50_ms.unwrap();
    assert!((200.0..=300.0).contains(&p50), "{p50}");
    assert!(first.latency_p99_ms.unwrap() >= 390.0);
    assert_eq!(first.first_token_p50_ms, None);
    // Model runs only: the chains' repeated usage is not counted.
    assert_eq!(
        (
            first.prompt_tokens,
            first.completion_tokens,
            first.total_tokens
        ),
        (24, 16, 40)
    );
    assert_eq!(first.total_cost, Usd::from_dollars(0.004));
    // Only total costs were reported: the parts are unknown, not 0.
    assert_eq!(first.prompt_cost, None);
    assert_eq!(first.completion_cost, None);

    let gap = &stats.buckets[1];
    assert_eq!(gap.run_count, 0);
    assert_eq!(gap.error_rate, None);
    assert_eq!(gap.latency_p50_ms, None);
    assert_eq!(gap.total_cost, None);

    let last = &stats.buckets[2];
    assert_eq!(last.run_count, 3);
    assert_eq!(last.latency_p50_ms, Some(1_000.0));
    assert_eq!(last.first_token_p50_ms, Some(250.0));
    // Tokens without a known cost: the cost is unknown, never 0.
    assert_eq!(last.total_tokens, 30);
    assert_eq!(last.total_cost, None);

    assert_eq!(stats.totals.run_count, 7);
    assert_eq!(stats.totals.error_count, 1);
    assert_eq!(stats.totals.total_tokens, 70);
    assert_eq!(stats.totals.total_cost, Usd::from_dollars(0.004));
    assert_eq!(stats.totals.start, at(0));

    // Counting every run: roots and their llm children.
    let all_runs = StatsQuery {
        root_only: false,
        ..query
    };
    let stats = db
        .storage
        .project_stats(&scope, project(), &all_runs)
        .await
        .unwrap();
    assert_eq!(stats.buckets[0].run_count, 8);
    assert_eq!(stats.totals.run_count, 14);
    assert_eq!(stats.totals.total_tokens, 70);

    // Too many buckets are refused; an empty project counts nothing.
    let too_fine = StatsQuery {
        interval: StatsInterval::OneMinute,
        to: at(1_000_000),
        ..query
    };
    assert!(matches!(
        db.storage.project_stats(&scope, project(), &too_fine).await,
        Err(StorageError::Invalid(_))
    ));
    let empty = db
        .storage
        .project_stats(&scope, ProjectId::new_v7(), &query)
        .await
        .unwrap();
    assert_eq!(empty.totals.run_count, 0);
    assert_eq!(empty.totals.total_cost, None);
    assert!(empty.buckets.iter().all(|b| b.run_count == 0));
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn totals_span_long_ranges_and_last_starts_are_per_project() {
    let db = TestDb::new().await;
    let scope = scope();
    let other_project = ProjectId::new_v7();
    let mut events = Vec::new();
    events.extend(root_with_llm(scope, 0, Some(100), false, None));
    events.extend(root_with_llm(scope, 60, Some(300), true, None));
    events.extend(root_with_llm(scope, 30 * 86_400, None, false, None));
    let mut elsewhere = root_with_llm(scope, 90, Some(5), false, None);
    for event in &mut elsewhere {
        event.identity.project_id = other_project;
    }
    events.extend(elsewhere);
    db.storage
        .write(WriteBatch::of_events(scope, events))
        .await
        .unwrap();
    let intruder = WorkspaceScope::new(WorkspaceId::new_v7());
    db.storage
        .write(WriteBatch::of_events(
            intruder,
            root_with_llm(intruder, 999, Some(9), true, None),
        ))
        .await
        .unwrap();

    // The totals of a range equal those of the bucketed stats.
    let query = StatsQuery {
        from: at(0),
        to: at(3_600),
        interval: StatsInterval::OneMinute,
        root_only: true,
    };
    let stats = db
        .storage
        .project_stats(&scope, project(), &query)
        .await
        .unwrap();
    let range = TimeRange {
        from: query.from,
        to: query.to,
    };
    let totals = db
        .storage
        .project_totals(&scope, project(), &range, true)
        .await
        .unwrap();
    assert_eq!(totals, stats.totals);
    assert_eq!((totals.run_count, totals.error_count), (2, 1));

    // A range far too long for buckets.
    let history = TimeRange {
        from: at(-400 * 86_400),
        to: at(400 * 86_400),
    };
    let everything = db
        .storage
        .project_totals(&scope, project(), &history, false)
        .await
        .unwrap();
    assert_eq!(everything.run_count, 6);
    assert_eq!(everything.total_tokens, 30);
    let empty = TimeRange {
        from: at(1),
        to: at(1),
    };
    assert!(
        db.storage
            .project_totals(&scope, project(), &empty, true)
            .await
            .is_err()
    );

    // The latest run start of each project, never another workspace's.
    let last = db
        .storage
        .last_run_starts(&scope, &[project(), other_project, ProjectId::new_v7()])
        .await
        .unwrap();
    assert_eq!(last.len(), 2);
    assert_eq!(last[&project()], at(30 * 86_400));
    assert_eq!(last[&other_project], at(90));
    assert!(
        db.storage
            .last_run_starts(&intruder, &[other_project])
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        db.storage
            .last_run_starts(&scope, &[])
            .await
            .unwrap()
            .is_empty()
    );
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn percentiles_of_many_runs_are_the_same_on_every_read() {
    const RUNS: i64 = 160_000;
    let db = TestDb::new().await;
    let scope = scope();
    // Many more runs than the 8,192 values of the percentile sample, in
    // several parts, so the read aggregates them on several threads and
    // merges their samples in whatever order the threads finish.
    let mut events = Vec::new();
    for i in 0..RUNS {
        let uuid = Uuid::now_v7();
        let root = identity(
            scope,
            TraceId::from_uuid(uuid),
            RunId::from_uuid(uuid),
            at(i % 3_000),
        );
        let latency = 100 + (i * 7_919) % 5_000;
        let end = at(i % 3_000).saturating_add_micros(latency * 1_000);
        events.push(event(
            root,
            EventKind::End,
            1,
            end,
            RunFields {
                end_time: Some(end),
                first_token_time: Some(at(i % 3_000).saturating_add_micros(latency * 500)),
                ..RunFields::default()
            },
        ));
    }
    for part in events.chunks(20_000) {
        db.storage
            .write(WriteBatch::of_events(scope, part.to_vec()))
            .await
            .unwrap();
    }
    let query = StatsQuery {
        from: at(0),
        to: at(3_600),
        interval: StatsInterval::OneHour,
        root_only: true,
    };
    let first = db
        .storage
        .project_stats(&scope, project(), &query)
        .await
        .unwrap();
    assert_eq!(first.totals.run_count, u64::try_from(RUNS).unwrap());
    let p50 = first.totals.latency_p50_ms.unwrap();
    assert!((2_000.0..3_100.0).contains(&p50), "{p50}");
    for _ in 0..8 {
        let again = db
            .storage
            .project_stats(&scope, project(), &query)
            .await
            .unwrap();
        assert_eq!(again.totals, first.totals);
        assert_eq!(again.buckets, first.buckets);
    }
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn stats_reads_are_bounded_in_memory() {
    let db = TestDb::new().await;
    let scope = scope();
    db.storage
        .write(WriteBatch::of_events(
            scope,
            root_with_llm(scope, 0, Some(100), false, None),
        ))
        .await
        .unwrap();
    let query = StatsQuery {
        from: at(0),
        to: at(3_600),
        interval: StatsInterval::OneHour,
        root_only: true,
    };
    db.storage
        .project_stats(&scope, project(), &query)
        .await
        .unwrap();
    db.raw.query("SYSTEM FLUSH LOGS").execute().await.unwrap();
    let settings: Vec<(String, String, String)> = db
        .raw
        .query(
            "SELECT Settings['max_memory_usage'], Settings['max_bytes_before_external_group_by'], \
                    Settings['optimize_aggregation_in_order'] \
             FROM system.query_log \
             WHERE type = 'QueryFinish' AND current_database = ? \
               AND query LIKE '%GROUPING SETS%' AND event_date >= yesterday()",
        )
        .bind(&db.name)
        .fetch_all()
        .await
        .unwrap();
    let limit = orrery_storage::ReadLimits::default().max_query_memory;
    assert_eq!(
        settings,
        [(limit.to_string(), (limit / 2).to_string(), "1".to_owned())]
    );
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn the_latest_run_start_reads_one_granule_per_project() {
    let db = TestDb::new().await;
    let scope = scope();
    // 30,000 runs of one project, spread over a day.
    let events: Vec<RunEvent> = (0..30_000_i64)
        .map(|i| {
            let uuid = Uuid::now_v7();
            event(
                identity(
                    scope,
                    TraceId::from_uuid(uuid),
                    RunId::from_uuid(uuid),
                    at(i * 2),
                ),
                EventKind::Start,
                1,
                at(i * 2),
                RunFields::default(),
            )
        })
        .collect();
    db.storage
        .write(WriteBatch::of_events(scope, events))
        .await
        .unwrap();
    let starts = db
        .storage
        .last_run_starts(&scope, &[project(), ProjectId::new_v7()])
        .await
        .unwrap();
    assert_eq!(starts.len(), 1);
    assert_eq!(starts[&project()], at(59_998));
    db.raw.query("SYSTEM FLUSH LOGS").execute().await.unwrap();
    let read: u64 = db
        .raw
        .query(
            "SELECT read_rows FROM system.query_log \
             WHERE type = 'QueryFinish' AND current_database = ? \
               AND query LIKE '%last_start%' AND event_date >= yesterday() \
             ORDER BY event_time_microseconds DESC LIMIT 1",
        )
        .bind(&db.name)
        .fetch_one()
        .await
        .unwrap();
    assert!(read <= 3 * 8_192, "{read} rows read");
    db.drop().await;
}
