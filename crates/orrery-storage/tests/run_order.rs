//! The run order of `docs/contracts/data-model.md` section 6 against the real
//! ClickHouse from `deploy/docker-compose.yml` (`just test-integration`).
//!
//! Every read of the `Storage` trait that orders runs is checked here with
//! runs that tie, against the order of the ids themselves (`Uuid`'s `Ord`,
//! the bytes of RFC 9562), which is what another engine has to give. The
//! ids are chosen so that a read ordering by ClickHouse's own `UUID`
//! comparison fails. Only the cursors of walks begun before that order
//! changed are specific to this engine.

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]
#![allow(clippy::too_many_lines)]

mod common;

use std::collections::HashSet;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use common::{TestDb, at, event, identity, project, scope};
use orrery_core::experiment::{ComparisonQuery, ExperimentsQuery, MAX_RUNS_PER_EXAMPLE};
use orrery_core::ids::{ExampleId, RunId, TraceId, WorkspaceScope};
use orrery_core::query::{
    ChangedRunsCursor, ChangedRunsQuery, RunQuery, RunSort, SortDirection, SortField, TimeRange,
};
use orrery_core::run::{EventKind, Payload, RunEvent, RunFields, RunType};
use orrery_core::thread::{ThreadQuery, ThreadTurnsQuery};
use orrery_core::time::Timestamp;
use orrery_core::usage::{CostUsage, TokenUsage, Usd};
use orrery_storage::{MAX_TRACE_RUNS, Storage, WriteBatch};
use serde_json::json;
use uuid::Uuid;

/// One step of splitmix64.
const fn mix(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// `n` ids whose halves are unrelated, so byte order and ClickHouse's differ.
fn spread(n: u64) -> Vec<Uuid> {
    (0..n)
        .map(|i| Uuid::from_u64_pair(mix(2 * i), mix(2 * i + 1)))
        .collect()
}

fn sorted(mut ids: Vec<Uuid>) -> Vec<Uuid> {
    ids.sort_unstable();
    ids
}

fn whole_range() -> TimeRange {
    TimeRange {
        from: at(-3_600),
        to: at(3_600),
    }
}

/// A finished root run started at `start`, equal to the others in every
/// sortable field, received at `at(100)`.
fn tied_root(scope: WorkspaceScope, id: Uuid, start: Timestamp, thread: Option<&str>) -> RunEvent {
    event(
        identity(scope, TraceId::from_uuid(id), RunId::from_uuid(id), start),
        EventKind::Start,
        1,
        at(100),
        RunFields {
            name: Some("tie".to_owned()),
            run_type: Some(RunType::new(RunType::LLM)),
            thread_id: thread.map(str::to_owned),
            end_time: Some(start.saturating_add_micros(1_000)),
            inputs: Some(Payload::inline(json!({ "in": id }).to_string())),
            outputs: Some(Payload::inline(json!({ "out": id }).to_string())),
            tokens: TokenUsage {
                total_tokens: Some(5),
                ..TokenUsage::default()
            },
            cost: CostUsage {
                total_cost: Some(Usd::from_nanos(5_000)),
                ..CostUsage::default()
            },
            ..RunFields::default()
        },
    )
}

async fn write(db: &TestDb, scope: WorkspaceScope, mut events: Vec<RunEvent>) {
    while !events.is_empty() {
        let rest = events.split_off(events.len().min(5_000));
        db.storage
            .write(WriteBatch::of_events(scope, events))
            .await
            .unwrap();
        events = rest;
    }
}

/// The ids of a workspace's runs in the order of a raw `ORDER BY`.
async fn raw_order(db: &TestDb, scope: WorkspaceScope, order: &str) -> Vec<Uuid> {
    let ids = db
        .raw
        .query_raw(&format!(
            "SELECT toString(run_id) FROM runs WHERE workspace_id = {{ws:UUID}} ORDER BY {order}"
        ))
        .param("ws", scope.workspace_id().to_string())
        .fetch_all::<String>()
        .await
        .unwrap();
    ids.iter().map(|id| id.parse().unwrap()).collect()
}

/// The ids of every page of `query`, from `query.cursor` on, and the
/// cursors they were reached by.
async fn walk(db: &TestDb, scope: WorkspaceScope, query: &RunQuery) -> (Vec<Uuid>, Vec<String>) {
    let mut query = query.clone();
    let (mut ids, mut cursors) = (Vec::new(), Vec::new());
    loop {
        let page = db.storage.query_runs(&scope, &query).await.unwrap();
        ids.extend(page.items.iter().map(|run| run.id.as_uuid()));
        let Some(cursor) = page.next_cursor else {
            return (ids, cursors);
        };
        cursors.push(cursor.clone());
        query.cursor = Some(cursor);
    }
}

/// A cursor as the runs list issued it before it ordered ids by their bytes.
fn old_runs_cursor(sort: RunSort, start: Timestamp, run: Uuid) -> String {
    let position = json!({
        "field": sort.field,
        "direction": sort.direction,
        "value": null,
        "start_time": start.as_micros(),
        "run_id": run,
    });
    format!(
        "runs1.{}",
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(&position).unwrap())
    )
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn tied_runs_read_and_page_in_the_order_of_their_ids() {
    let db = TestDb::new().await;
    let scope = scope();
    let ids = spread(23);
    let start = at(0);
    // A run on each side of the tie, with the ids that would pull it in.
    let (before, after) = (Uuid::max(), Uuid::nil());
    let mut events: Vec<RunEvent> = ids
        .iter()
        .map(|id| tied_root(scope, *id, start, None))
        .collect();
    events.push(tied_root(
        scope,
        before,
        start.saturating_add_micros(-1),
        None,
    ));
    events.push(tied_root(
        scope,
        after,
        start.saturating_add_micros(1),
        None,
    ));
    write(&db, scope, events).await;

    let mut ascending = vec![before];
    ascending.extend(sorted(ids.clone()));
    ascending.push(after);
    let mut descending = ascending.clone();
    descending.reverse();
    // The fixture shows the bug: ClickHouse's own order is another one.
    assert_ne!(raw_order(&db, scope, "start_time, run_id").await, ascending);

    for field in [
        SortField::StartTime,
        SortField::LatencyMs,
        SortField::TotalTokens,
        SortField::TotalCost,
        SortField::Name,
    ] {
        for (direction, expected) in [
            (SortDirection::Asc, &ascending),
            (SortDirection::Desc, &descending),
        ] {
            let mut query = RunQuery::new(vec![project()], whole_range());
            query.sort = RunSort { field, direction };
            query.include_feedback_stats = false;
            let page = db.storage.query_runs(&scope, &query).await.unwrap();
            let read: Vec<Uuid> = page.items.iter().map(|run| run.id.as_uuid()).collect();
            assert_eq!(&read, expected, "{field:?} {direction:?}");
            // A page boundary in the tie neither skips nor repeats a run.
            for limit in [1, 4, 7] {
                query.limit = limit;
                let (paged, _) = walk(&db, scope, &query).await;
                assert_eq!(&paged, expected, "{field:?} {direction:?} pages of {limit}");
            }
        }
    }
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_cursor_of_the_old_order_ends_its_walk_in_that_order() {
    let db = TestDb::new().await;
    let scope = scope();
    let ids = spread(23);
    let start = at(0);
    let events = ids
        .iter()
        .map(|id| tied_root(scope, *id, start, Some("old")))
        .collect();
    write(&db, scope, events).await;

    for (direction, order) in [
        (SortDirection::Asc, "start_time ASC, run_id ASC"),
        (SortDirection::Desc, "start_time DESC, run_id DESC"),
    ] {
        let old = raw_order(&db, scope, order).await;
        let sort = RunSort {
            field: SortField::StartTime,
            direction,
        };
        // Stopped in the middle of the tie, as a stored backfill may be.
        for stopped in [0, 6, 21] {
            let mut query = RunQuery::new(vec![project()], whole_range());
            query.sort = sort;
            query.limit = 4;
            query.include_feedback_stats = false;
            query.cursor = Some(old_runs_cursor(sort, start, old[stopped]));
            let (rest, cursors) = walk(&db, scope, &query).await;
            assert_eq!(rest, old[stopped + 1..], "{direction:?} after {stopped}");
            assert!(cursors.iter().all(|cursor| cursor.starts_with("runs1.")));
        }
    }

    // A thread's turns: the same walk.
    let old = raw_order(&db, scope, "start_time ASC, run_id ASC").await;
    let position = json!({ "start_time": start.as_micros(), "run_id": old[6] });
    let mut query = ThreadTurnsQuery {
        cursor: Some(format!(
            "turns1.{}",
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(&position).unwrap())
        )),
        limit: 4,
    };
    let mut rest = Vec::new();
    loop {
        let thread = db
            .storage
            .get_thread(&scope, project(), "old", &query, Timestamp::from_micros(0))
            .await
            .unwrap()
            .unwrap();
        rest.extend(thread.turns.iter().map(|turn| turn.id.as_uuid()));
        query.cursor = thread.next_cursor;
        let Some(cursor) = &query.cursor else { break };
        assert!(cursor.starts_with("turns1."));
    }
    assert_eq!(rest, old[7..]);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn changed_runs_of_one_receive_time_follow_their_ids() {
    let db = TestDb::new().await;
    let scope = scope();
    let ids = spread(23);
    let events = ids
        .iter()
        .map(|id| tied_root(scope, *id, at(0), None))
        .collect();
    write(&db, scope, events).await;
    let expected = sorted(ids);

    let mut query = ChangedRunsQuery::new(project(), at(99), 4);
    let mut read = Vec::new();
    loop {
        let runs = db.storage.changed_runs(&scope, &query).await.unwrap();
        let Some(last) = runs.last() else { break };
        query.after = ChangedRunsCursor::after(last);
        read.extend(runs.iter().map(|run| run.id.as_uuid()));
    }
    assert_eq!(read, expected);

    // The nil id comes before every run of a tie: a cursor moved to it
    // scans the tie again.
    let last = query.after.unwrap();
    let query = ChangedRunsQuery {
        after: Some(ChangedRunsCursor {
            run_id: RunId::from_uuid(Uuid::nil()),
            ..last
        }),
        limit: 100,
        ..query
    };
    let runs = db.storage.changed_runs(&scope, &query).await.unwrap();
    let read: Vec<Uuid> = runs.iter().map(|run| run.id.as_uuid()).collect();
    assert_eq!(read, expected);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_thread_of_tied_turns_follows_their_ids() {
    let db = TestDb::new().await;
    let scope = scope();
    let ids = spread(23);
    let events = ids
        .iter()
        .map(|id| tied_root(scope, *id, at(0), Some("ties")))
        .collect();
    write(&db, scope, events).await;
    let expected = sorted(ids);
    let (first, last) = (expected[0], expected[expected.len() - 1]);

    let mut query = ThreadTurnsQuery {
        cursor: None,
        limit: 4,
    };
    let mut turns = Vec::new();
    loop {
        let detail = db
            .storage
            .get_thread(&scope, project(), "ties", &query, Timestamp::from_micros(0))
            .await
            .unwrap()
            .unwrap();
        turns.extend(detail.turns.iter().map(|turn| turn.id.as_uuid()));
        let thread = detail.thread;
        let input = thread.first_inputs_preview.unwrap();
        let output = thread.last_outputs_preview.unwrap();
        assert!(input.contains(&first.to_string()), "{input}");
        assert!(output.contains(&last.to_string()), "{output}");
        query.cursor = detail.next_cursor;
        if query.cursor.is_none() {
            break;
        }
    }
    assert_eq!(turns, expected);

    let page = db
        .storage
        .query_threads(
            &scope,
            project(),
            &ThreadQuery {
                time_range: whole_range(),
                search: None,
                cursor: None,
                limit: 10,
            },
        )
        .await
        .unwrap();
    let thread = &page.items[0];
    let input = thread.first_inputs_preview.as_ref().unwrap();
    let output = thread.last_outputs_preview.as_ref().unwrap();
    assert!(input.contains(&first.to_string()), "{input}");
    assert!(output.contains(&last.to_string()), "{output}");
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_comparison_keeps_the_first_tied_runs_by_their_ids() {
    let db = TestDb::new().await;
    let scope = scope();
    let example = ExampleId::from_uuid(Uuid::from_u128(7));
    let cap = u64::try_from(MAX_RUNS_PER_EXAMPLE).unwrap();
    let ids = spread(cap + 20);
    let events = ids
        .iter()
        .map(|id| {
            let mut root = tied_root(scope, *id, at(0), None);
            root.fields.reference_example_id = Some(example);
            root
        })
        .collect();
    write(&db, scope, events).await;
    let mut expected = sorted(ids);
    expected.truncate(MAX_RUNS_PER_EXAMPLE);

    let page = db
        .storage
        .compare_experiments(
            &scope,
            &ComparisonQuery {
                experiments: ExperimentsQuery {
                    project_ids: vec![project()],
                    range: whole_range(),
                    feedback_keys: None,
                },
                cursor: None,
                limit: 10,
            },
        )
        .await
        .unwrap();
    let read: Vec<Uuid> = page.rows[0]
        .runs
        .iter()
        .map(|run| run.run_id.as_uuid())
        .collect();
    assert_eq!(read, expected);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn tied_siblings_of_a_trace_follow_their_ids() {
    let db = TestDb::new().await;
    let scope = scope();
    let root = Uuid::from_u128(1);
    let trace = TraceId::from_uuid(root);
    let ids = spread(23);
    let mut events = vec![event(
        identity(scope, trace, RunId::from_uuid(root), at(0)),
        EventKind::Start,
        1,
        at(0),
        RunFields::default(),
    )];
    events.extend(ids.iter().map(|id| {
        event(
            identity(scope, trace, RunId::from_uuid(*id), at(1)),
            EventKind::Start,
            2,
            at(1),
            RunFields {
                parent_run_id: Some(RunId::from_uuid(root)),
                ..RunFields::default()
            },
        )
    }));
    write(&db, scope, events).await;

    let tree = db.storage.get_trace(&scope, trace).await.unwrap().unwrap();
    let read: Vec<Uuid> = tree.runs[1..].iter().map(|run| run.id.as_uuid()).collect();
    assert_eq!(read, sorted(ids));
    let orders: Vec<&String> = tree.runs.iter().map(|run| &run.dotted_order).collect();
    assert!(orders.is_sorted(), "derived order is lexicographic");
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn the_caps_of_a_huge_trace_fall_by_the_order_of_its_ids() {
    let db = TestDb::new().await;
    let scope = scope();
    // Past every cap by bytes, and first in ClickHouse's order.
    let last = Uuid::from_u64_pair(u64::MAX, 0);
    // Before every other run in both orders.
    let (root, parent) = (Uuid::from_u128(1), Uuid::from_u128(2));
    let trace = TraceId::from_uuid(Uuid::from_u64_pair(0, u64::MAX));
    let start = at(1);
    let others = spread(MAX_TRACE_RUNS + 3);
    let run = |id: Uuid, seq: u64, parent: Uuid, tokens: Option<u64>| {
        event(
            identity(scope, trace, RunId::from_uuid(id), start),
            EventKind::Start,
            seq,
            start,
            RunFields {
                parent_run_id: Some(RunId::from_uuid(parent)),
                run_type: Some(RunType::new(RunType::LLM)),
                tokens: TokenUsage {
                    total_tokens: tokens,
                    ..TokenUsage::default()
                },
                ..RunFields::default()
            },
        )
    };
    let mut events = vec![
        event(
            identity(scope, trace, RunId::from_uuid(root), at(0)),
            EventKind::Start,
            1,
            at(0),
            RunFields::default(),
        ),
        run(parent, 2, root, None),
        run(last, 3, parent, Some(7)),
    ];
    events.extend(
        others
            .iter()
            .zip(4..)
            .map(|(id, seq)| run(*id, seq, root, None)),
    );
    write(&db, scope, events).await;

    // The tree keeps the earliest runs, and of a tie the first by id.
    let tree = db.storage.get_trace(&scope, trace).await.unwrap().unwrap();
    let mut kept = sorted(others.clone());
    kept.truncate(usize::try_from(MAX_TRACE_RUNS).unwrap() - 2);
    kept.extend([root, parent]);
    let read: HashSet<Uuid> = tree.runs.iter().map(|run| run.id.as_uuid()).collect();
    assert_eq!(read, kept.into_iter().collect::<HashSet<Uuid>>());

    // A subtree's sums read the first runs of the trace by id: `last` is
    // past them, so its parent's subtree misses it (langsmith-compat 9.1).
    let detail = db
        .storage
        .get_run(&scope, RunId::from_uuid(parent), None)
        .await
        .unwrap()
        .unwrap();
    assert_ne!(detail.summary.tokens.total_tokens, Some(7));

    // Traces share the cap in the order of their ids: this one fills it.
    let other = TraceId::from_uuid(Uuid::from_u64_pair(u64::MAX, 0));
    write(
        &db,
        scope,
        vec![event(
            identity(scope, other, RunId::from_uuid(other.as_uuid()), at(0)),
            EventKind::Start,
            1,
            at(0),
            RunFields::default(),
        )],
    )
    .await;
    let trees = db
        .storage
        .get_traces(&scope, &[other, trace])
        .await
        .unwrap();
    assert_eq!(trees.len(), 1);
    assert_eq!(trees[0].trace_id, trace);
    db.drop().await;
}
