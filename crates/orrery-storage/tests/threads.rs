//! Threads against the real ClickHouse from `deploy/docker-compose.yml`
//! (`just test-integration`).

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]
#![allow(clippy::too_many_lines)]

mod common;

use common::{TestDb, at, event, identity, project, scope};
use orrery_core::feedback::{NewFeedback, Score};
use orrery_core::ids::{FeedbackId, ProjectId, RunId, TraceId, WorkspaceId, WorkspaceScope};
use orrery_core::query::TimeRange;
use orrery_core::run::{EventKind, Payload, RunEvent, RunFields, RunIdentity, RunType};
use orrery_core::thread::{ThreadQuery, ThreadTurnsQuery};
use orrery_core::usage::{CostUsage, TokenUsage, Usd};
use orrery_storage::{Storage, WriteBatch};
use uuid::Uuid;

/// A turn (root run) of `thread` started at `start` seconds, with an llm
/// child of `tokens` tokens; returns the turn's identity and its events.
fn turn(
    scope: WorkspaceScope,
    thread: Option<&str>,
    start: i64,
    question: &str,
    failed: bool,
    tokens: u64,
) -> (RunIdentity, Vec<RunEvent>) {
    let uuid = Uuid::now_v7();
    let (trace, run) = (TraceId::from_uuid(uuid), RunId::from_uuid(uuid));
    let root = identity(scope, trace, run, at(start));
    let child = identity(scope, trace, RunId::new_v7(), at(start + 1));
    let thread = thread.map(str::to_owned);
    let root_start = event(
        root,
        EventKind::Start,
        1,
        at(start),
        RunFields {
            name: Some("turn".into()),
            run_type: Some(RunType::new("chain")),
            thread_id: thread.clone(),
            inputs: Some(Payload::inline(format!("{{\"q\":\"{question}\"}}"))),
            ..RunFields::default()
        },
    );
    let root_end = event(
        root,
        EventKind::End,
        2,
        at(start + 5),
        RunFields {
            end_time: Some(at(start + 5)),
            outputs: Some(Payload::inline(format!(
                "{{\"a\":\"answer to {question}\"}}"
            ))),
            error: failed.then(|| Payload::inline("\"failed\"")),
            // A chain repeating its child's usage must not be counted.
            tokens: TokenUsage {
                total_tokens: Some(tokens),
                ..TokenUsage::default()
            },
            ..RunFields::default()
        },
    );
    let child_end = event(
        child,
        EventKind::End,
        3,
        at(start + 2),
        RunFields {
            parent_run_id: Some(run),
            run_type: Some(RunType::new("llm")),
            // Children inherit the thread id through metadata.
            thread_id: thread,
            end_time: Some(at(start + 2)),
            tokens: TokenUsage {
                total_tokens: Some(tokens),
                ..TokenUsage::default()
            },
            cost: CostUsage {
                total_cost: Some(Usd::from_nanos(i64::try_from(tokens).unwrap() * 100)),
                ..CostUsage::default()
            },
            ..RunFields::default()
        },
    );
    (root, vec![root_start, root_end, child_end])
}

fn range(from: i64, to: i64) -> TimeRange {
    TimeRange {
        from: at(from),
        to: at(to),
    }
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn threads_group_turns_with_model_totals_and_feedback() {
    let db = TestDb::new().await;
    let scope = scope();
    let mut events = Vec::new();
    let mut turns_a = Vec::new();
    for (i, question) in ["hello", "refund please", "thanks"].iter().enumerate() {
        let start = i64::try_from(i).unwrap() * 100;
        let (id, e) = turn(scope, Some("thread-a"), start, question, false, 10);
        turns_a.push(id);
        events.extend(e);
    }
    let (turn_b, e) = turn(scope, Some("thread-b"), 150, "broken", true, 3);
    events.extend(e);
    // No thread id: not a thread.
    events.extend(turn(scope, None, 160, "alone", false, 1).1);
    // Same thread id in another project and another workspace.
    let (mut elsewhere, mut e) = turn(scope, Some("thread-a"), 170, "other project", false, 1);
    elsewhere.project_id = ProjectId::new_v7();
    for event in &mut e {
        event.identity.project_id = elsewhere.project_id;
    }
    events.extend(e);
    let intruder = WorkspaceScope::new(WorkspaceId::new_v7());
    let (_, foreign) = turn(intruder, Some("thread-a"), 180, "foreign", false, 1);
    db.storage
        .write(WriteBatch::of_events(intruder, foreign))
        .await
        .unwrap();
    events.reverse();
    db.storage
        .write(WriteBatch::of_events(scope, events))
        .await
        .unwrap();

    // Feedback on a turn and on the thread itself.
    let mut on_turn = NewFeedback::new(FeedbackId::new_v7(), "helpful");
    on_turn.run_id = Some(turns_a[0].run_id);
    on_turn.score = Some(Score::Bool(true));
    let mut on_thread = NewFeedback::new(FeedbackId::new_v7(), "helpful");
    on_thread.project_id = Some(project());
    on_thread.thread_id = Some("thread-a".into());
    on_thread.score = Some(Score::Number(0.0));
    db.storage
        .create_feedback(&scope, vec![on_turn, on_thread])
        .await
        .unwrap();

    let page = db
        .storage
        .query_threads(&scope, project(), &ThreadQuery::new(range(0, 1_000)))
        .await
        .unwrap();
    let names: Vec<&str> = page.items.iter().map(|t| t.thread_id.as_str()).collect();
    assert_eq!(
        names,
        ["thread-a", "thread-b"],
        "most recently active first"
    );
    let a = &page.items[0];
    assert_eq!(a.turn_count, 3);
    assert_eq!(a.error_count, 0);
    assert_eq!(a.first_start_time, at(0));
    assert_eq!(a.last_start_time, at(200));
    assert_eq!(a.last_end_time, Some(at(205)));
    assert_eq!(a.first_inputs_preview.as_deref(), Some(r#"{"q":"hello"}"#));
    assert_eq!(
        a.last_outputs_preview.as_deref(),
        Some(r#"{"a":"answer to thanks"}"#)
    );
    // Only the llm children count: 3 x 10, not the chains' repeats.
    assert_eq!(a.total_tokens, Some(30));
    assert_eq!(a.total_cost, Some(Usd::from_nanos(3_000)));
    let helpful = &a.feedback_stats["helpful"];
    assert_eq!(helpful.n, 2);
    assert_eq!(helpful.avg, Some(0.5));
    let b = &page.items[1];
    assert_eq!((b.turn_count, b.error_count), (1, 1));
    assert!(b.feedback_stats.is_empty());
    assert!(page.next_cursor.is_none());

    // Pages of one thread each.
    let mut query = ThreadQuery::new(range(0, 1_000));
    query.limit = 1;
    let first = db
        .storage
        .query_threads(&scope, project(), &query)
        .await
        .unwrap();
    query.cursor = first.next_cursor.clone();
    let second = db
        .storage
        .query_threads(&scope, project(), &query)
        .await
        .unwrap();
    assert_eq!(first.items[0].thread_id, "thread-a");
    assert_eq!(second.items[0].thread_id, "thread-b");
    assert!(second.next_cursor.is_none());

    // The range counts the turns in it; search keeps matching threads.
    let narrow = db
        .storage
        .query_threads(&scope, project(), &ThreadQuery::new(range(50, 140)))
        .await
        .unwrap();
    assert_eq!(narrow.items.len(), 1);
    assert_eq!(narrow.items[0].turn_count, 1);
    let mut search = ThreadQuery::new(range(0, 1_000));
    search.search = Some("REFUND".into());
    let found = db
        .storage
        .query_threads(&scope, project(), &search)
        .await
        .unwrap();
    assert_eq!(found.items.len(), 1);
    assert_eq!(found.items[0].thread_id, "thread-a");
    assert_eq!(
        found.items[0].turn_count, 1,
        "only matching turns are counted"
    );

    // Another workspace sees only its own thread.
    let theirs = db
        .storage
        .query_threads(&intruder, project(), &ThreadQuery::new(range(0, 1_000)))
        .await
        .unwrap();
    assert_eq!(theirs.items.len(), 1);
    assert_eq!(theirs.items[0].turn_count, 1);

    // One thread: every turn in start order, paged.
    let mut turns_query = ThreadTurnsQuery {
        limit: 2,
        ..ThreadTurnsQuery::default()
    };
    let detail = db
        .storage
        .get_thread(&scope, project(), "thread-a", &turns_query)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(detail.thread.turn_count, 3);
    assert_eq!(detail.thread.total_tokens, Some(30));
    assert_eq!(detail.thread.feedback_stats["helpful"].n, 2);
    let ids: Vec<RunId> = detail.turns.iter().map(|t| t.id).collect();
    assert_eq!(ids, [turns_a[0].run_id, turns_a[1].run_id]);
    assert_eq!(
        detail.turns[0].feedback_stats.as_ref().unwrap()["helpful"].n,
        1
    );
    turns_query.cursor = detail.next_cursor;
    let rest = db
        .storage
        .get_thread(&scope, project(), "thread-a", &turns_query)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rest.turns.len(), 1);
    assert_eq!(rest.turns[0].id, turns_a[2].run_id);
    assert!(rest.next_cursor.is_none());

    let b_detail = db
        .storage
        .get_thread(&scope, project(), "thread-b", &ThreadTurnsQuery::default())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(b_detail.turns[0].id, turn_b.run_id);
    for (project_id, thread) in [(project(), "nope"), (ProjectId::new_v7(), "thread-a")] {
        assert!(
            db.storage
                .get_thread(&scope, project_id, thread, &ThreadTurnsQuery::default())
                .await
                .unwrap()
                .is_none()
        );
    }
    let other = db
        .storage
        .get_thread(
            &scope,
            elsewhere.project_id,
            "thread-a",
            &ThreadTurnsQuery::default(),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(other.thread.turn_count, 1);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn last_end_is_known_root_history_within_the_selected_range() {
    let db = TestDb::new().await;
    let scope = scope();
    let oldest = RunId::new_v7();
    let events = [
        (10, Some(100), oldest, None),
        (20, Some(30), RunId::new_v7(), None),
        (40, None, RunId::new_v7(), None),
        (15, Some(500), RunId::new_v7(), Some(oldest)),
    ]
    .map(|(start, end, run, parent)| {
        event(
            identity(scope, TraceId::new_v7(), run, at(start)),
            EventKind::Start,
            1,
            at(start),
            RunFields {
                end_time: end.map(at),
                thread_id: Some("history".into()),
                parent_run_id: parent,
                ..RunFields::default()
            },
        )
    });
    db.storage
        .write(WriteBatch::of_events(scope, events.to_vec()))
        .await
        .unwrap();
    for (from, to, expected, count) in [
        (0, 41, Some(100), 3),
        (20, 41, Some(30), 2),
        (40, 41, None, 1),
        (10, 20, Some(100), 1),
    ] {
        let page = db
            .storage
            .query_threads(&scope, project(), &ThreadQuery::new(range(from, to)))
            .await
            .unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].turn_count, count);
        assert_eq!(page.items[0].last_end_time, expected.map(at));
    }
    let detail = db
        .storage
        .get_thread(&scope, project(), "history", &ThreadTurnsQuery::default())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(detail.thread.last_end_time, Some(at(100)));
    assert_eq!(detail.thread.last_start_time, at(40));
    db.drop().await;
}
