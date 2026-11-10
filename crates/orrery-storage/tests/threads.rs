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
        .get_thread(&scope, project(), "thread-a", &turns_query, at(0))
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
        .get_thread(&scope, project(), "thread-a", &turns_query, at(0))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rest.turns.len(), 1);
    assert_eq!(rest.turns[0].id, turns_a[2].run_id);
    assert!(rest.next_cursor.is_none());

    let b_detail = db
        .storage
        .get_thread(
            &scope,
            project(),
            "thread-b",
            &ThreadTurnsQuery::default(),
            at(0),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(b_detail.turns[0].id, turn_b.run_id);
    for (project_id, thread) in [(project(), "nope"), (ProjectId::new_v7(), "thread-a")] {
        assert!(
            db.storage
                .get_thread(
                    &scope,
                    project_id,
                    thread,
                    &ThreadTurnsQuery::default(),
                    at(0)
                )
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
            at(0),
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
    let oldest_trace = TraceId::new_v7();
    let events = [
        (oldest_trace, 10, Some(100), oldest, None),
        (TraceId::new_v7(), 20, Some(30), RunId::new_v7(), None),
        (TraceId::new_v7(), 40, None, RunId::new_v7(), None),
        // A child of a trace with a root: never a turn, whatever it ends.
        (oldest_trace, 15, Some(500), RunId::new_v7(), Some(oldest)),
    ]
    .map(|(trace, start, end, run, parent)| {
        event(
            identity(scope, trace, run, at(start)),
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
        .get_thread(
            &scope,
            project(),
            "history",
            &ThreadTurnsQuery::default(),
            at(0),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(detail.thread.last_end_time, Some(at(100)));
    assert_eq!(detail.thread.last_start_time, at(40));
    db.drop().await;
}

/// A run as OTLP delivers it, with an optional thread id.
fn span(
    scope: WorkspaceScope,
    trace: TraceId,
    run: RunId,
    parent: Option<RunId>,
    start: i64,
    thread: Option<&str>,
    fields: RunFields,
) -> RunEvent {
    event(
        identity(scope, trace, run, at(start)),
        EventKind::End,
        1,
        at(start + 1),
        RunFields {
            name: Some(format!("span at {start}")),
            run_type: fields.run_type.clone().or(Some(RunType::new("chain"))),
            parent_run_id: parent,
            thread_id: thread.map(str::to_owned),
            end_time: Some(at(start + 1)),
            ..fields
        },
    )
}

fn llm(tokens: u64) -> RunFields {
    RunFields {
        run_type: Some(RunType::new("llm")),
        tokens: TokenUsage {
            total_tokens: Some(tokens),
            ..TokenUsage::default()
        },
        ..RunFields::default()
    }
}

fn failed() -> RunFields {
    RunFields {
        error: Some(Payload::inline("\"boom\"")),
        ..RunFields::default()
    }
}

fn wide() -> ThreadQuery {
    ThreadQuery::new(TimeRange {
        from: at(0),
        to: at(1_000),
    })
}

async fn store(db: &TestDb, scope: WorkspaceScope, events: Vec<RunEvent>) {
    db.storage
        .write(WriteBatch::of_events(scope, events))
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_rootless_trace_with_an_id_on_its_children_is_a_turn() {
    let db = TestDb::new().await;
    let scope = scope();
    let trace = TraceId::from_uuid(Uuid::now_v7());
    let (missing, head, error) = (RunId::new_v7(), RunId::new_v7(), RunId::new_v7());
    store(
        &db,
        scope,
        vec![
            span(scope, trace, head, Some(missing), 10, Some("t"), llm(3)),
            span(scope, trace, error, Some(head), 11, Some("t"), failed()),
        ],
    )
    .await;
    let page = db
        .storage
        .query_threads(&scope, project(), &wide())
        .await
        .unwrap();
    assert_eq!(page.items.len(), 1);
    let thread = &page.items[0];
    assert_eq!(thread.thread_id, "t");
    assert_eq!(thread.turn_count, 1);
    assert_eq!(thread.rootless_turn_count, 1);
    assert_eq!(thread.error_count, 0);
    assert_eq!(thread.rootless_error_turn_count, 1);
    assert_eq!(thread.first_start_time, at(10));
    assert_eq!(thread.last_start_time, at(10));
    assert_eq!(thread.last_end_time, None);
    assert_eq!(thread.first_inputs_preview, None);
    assert_eq!(thread.last_outputs_preview, None);
    assert_eq!(thread.total_tokens, Some(3));

    let detail = db
        .storage
        .get_thread(
            &scope,
            project(),
            "t",
            &ThreadTurnsQuery::default(),
            at(100),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(detail.thread.turn_count, 1);
    assert_eq!(detail.thread.rootless_error_turn_count, 1);
    // The turn is the head run, which reads as it does everywhere.
    assert_eq!(detail.turns.len(), 1);
    assert_eq!(detail.turns[0].id, head);
    assert!(!detail.turns[0].is_root);
    assert_eq!(detail.turns[0].status, orrery_core::run::RunStatus::Success);
    // Its trace says what the run cannot.
    assert_eq!(detail.rootless_traces.len(), 1);
    let summary = &detail.rootless_traces[0];
    assert_eq!(summary.head_run_id, head);
    assert_eq!(summary.status, None);
    assert_eq!(summary.error_run_count, 1);
    assert_eq!(summary.thread_id.as_deref(), Some("t"));
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn an_id_on_the_root_alone_gives_no_turn_until_it_lands() {
    let db = TestDb::new().await;
    let scope = scope();
    let trace = TraceId::from_uuid(Uuid::now_v7());
    let (root, child) = (RunId::from_uuid(trace.as_uuid()), RunId::new_v7());
    store(
        &db,
        scope,
        vec![span(scope, trace, child, Some(root), 10, None, llm(3))],
    )
    .await;
    let page = db
        .storage
        .query_threads(&scope, project(), &wide())
        .await
        .unwrap();
    assert!(page.items.is_empty());
    let none = db
        .storage
        .get_thread(
            &scope,
            project(),
            "t",
            &ThreadTurnsQuery::default(),
            at(100),
        )
        .await
        .unwrap();
    assert!(none.is_none());
    store(
        &db,
        scope,
        vec![span(
            scope,
            trace,
            root,
            None,
            5,
            Some("t"),
            RunFields::default(),
        )],
    )
    .await;
    let page = db
        .storage
        .query_threads(&scope, project(), &wide())
        .await
        .unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].turn_count, 1);
    assert_eq!(page.items[0].rootless_turn_count, 0);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_turn_vanishes_when_a_root_without_the_id_lands() {
    // The id on the children alone: a child of a trace with a root never
    // forms a turn.
    let db = TestDb::new().await;
    let scope = scope();
    let trace = TraceId::from_uuid(Uuid::now_v7());
    let (root, child) = (RunId::from_uuid(trace.as_uuid()), RunId::new_v7());
    store(
        &db,
        scope,
        vec![span(scope, trace, child, Some(root), 10, Some("t"), llm(3))],
    )
    .await;
    let page = db
        .storage
        .query_threads(&scope, project(), &wide())
        .await
        .unwrap();
    assert_eq!(page.items.len(), 1);
    store(
        &db,
        scope,
        vec![span(
            scope,
            trace,
            root,
            None,
            5,
            None,
            RunFields::default(),
        )],
    )
    .await;
    let page = db
        .storage
        .query_threads(&scope, project(), &wide())
        .await
        .unwrap();
    assert!(page.items.is_empty());
    let gone = db
        .storage
        .get_thread(
            &scope,
            project(),
            "t",
            &ThreadTurnsQuery::default(),
            at(100),
        )
        .await
        .unwrap();
    assert!(gone.is_none());
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_head_without_an_id_takes_the_first_id_of_its_trace() {
    // The head has no id; the first of its children that has one names the
    // thread, also when that child starts past the range.
    let db = TestDb::new().await;
    let scope = scope();
    let trace = TraceId::from_uuid(Uuid::now_v7());
    let (missing, head) = (RunId::new_v7(), RunId::new_v7());
    store(
        &db,
        scope,
        vec![
            span(
                scope,
                trace,
                head,
                Some(missing),
                10,
                None,
                RunFields::default(),
            ),
            span(
                scope,
                trace,
                RunId::new_v7(),
                Some(head),
                2_000,
                Some("first"),
                RunFields::default(),
            ),
            span(
                scope,
                trace,
                RunId::new_v7(),
                Some(head),
                3_000,
                Some("second"),
                RunFields::default(),
            ),
        ],
    )
    .await;
    let page = db
        .storage
        .query_threads(&scope, project(), &wide())
        .await
        .unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].thread_id, "first");
    assert_eq!(page.items[0].first_start_time, at(10));
    let detail = db
        .storage
        .get_thread(
            &scope,
            project(),
            "first",
            &ThreadTurnsQuery::default(),
            at(100),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(detail.turns[0].id, head);
    let second = db
        .storage
        .get_thread(
            &scope,
            project(),
            "second",
            &ThreadTurnsQuery::default(),
            at(100),
        )
        .await
        .unwrap();
    assert!(second.is_none());
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn outcome_fields_come_from_root_turns_and_totals_from_every_turn() {
    let db = TestDb::new().await;
    let scope = scope();
    // Two rootless turns around one root turn, with a project-crossing
    // llm run under the second.
    let (early, late) = (
        TraceId::from_uuid(Uuid::now_v7()),
        TraceId::from_uuid(Uuid::now_v7()),
    );
    let (missing, early_head, late_head) = (RunId::new_v7(), RunId::new_v7(), RunId::new_v7());
    let (root_turn, root_events) = turn(scope, Some("t"), 50, "asked", true, 100);
    let mut crossing = span(
        scope,
        late,
        RunId::new_v7(),
        Some(late_head),
        91,
        None,
        llm(5),
    );
    crossing.identity.project_id = ProjectId::from_uuid(Uuid::now_v7());
    let mut events = root_events;
    events.extend([
        span(
            scope,
            early,
            early_head,
            Some(missing),
            10,
            Some("t"),
            RunFields {
                inputs: Some(Payload::inline("{\"q\":\"head input\"}")),
                ..llm(7)
            },
        ),
        span(
            scope,
            late,
            late_head,
            Some(missing),
            90,
            Some("t"),
            RunFields {
                outputs: Some(Payload::inline("{\"a\":\"head output\"}")),
                ..llm(11)
            },
        ),
        crossing,
    ]);
    store(&db, scope, events).await;
    let page = db
        .storage
        .query_threads(&scope, project(), &wide())
        .await
        .unwrap();
    assert_eq!(page.items.len(), 1);
    let thread = &page.items[0];
    assert_eq!(thread.turn_count, 3);
    assert_eq!(thread.rootless_turn_count, 2);
    assert_eq!(thread.error_count, 1);
    assert_eq!(thread.rootless_error_turn_count, 0);
    assert_eq!(thread.first_start_time, at(10));
    assert_eq!(thread.last_start_time, at(90));
    // A head's end, input and output are a child's, never the thread's.
    assert_eq!(thread.last_end_time, Some(at(55)));
    assert!(
        thread
            .first_inputs_preview
            .as_deref()
            .unwrap()
            .contains("asked")
    );
    assert!(
        thread
            .last_outputs_preview
            .as_deref()
            .unwrap()
            .contains("asked")
    );
    // Each trace once: 100 of the root turn's llm child, 7, and 11 + 5
    // over the second rootless trace, whatever project a run is in.
    assert_eq!(thread.total_tokens, Some(123));
    let detail = db
        .storage
        .get_thread(
            &scope,
            project(),
            "t",
            &ThreadTurnsQuery::default(),
            at(100),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(detail.thread.total_tokens, Some(123));
    let order: Vec<_> = detail.turns.iter().map(|t| t.id).collect();
    assert_eq!(order, vec![early_head, root_turn.run_id, late_head]);
    let traces: Vec<_> = detail.rootless_traces.iter().map(|t| t.trace_id).collect();
    assert_eq!(traces, vec![early, late]);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn rootless_turns_page_with_root_turns() {
    let db = TestDb::new().await;
    let scope = scope();
    let missing = RunId::new_v7();
    let mut events = Vec::new();
    // Thread "b" has an old root turn, and a rootless turn that makes it
    // the most recent; "c" is rootless; "a" holds two roots.
    events.extend(turn(scope, Some("a"), 20, "a1", false, 1).1);
    events.extend(turn(scope, Some("a"), 30, "a2", false, 1).1);
    events.extend(turn(scope, Some("b"), 10, "b1", false, 1).1);
    let (b_trace, c_trace) = (
        TraceId::from_uuid(Uuid::now_v7()),
        TraceId::from_uuid(Uuid::now_v7()),
    );
    let b_head = RunId::new_v7();
    events.push(span(
        scope,
        b_trace,
        b_head,
        Some(missing),
        40,
        Some("b"),
        RunFields::default(),
    ));
    events.push(span(
        scope,
        c_trace,
        RunId::new_v7(),
        Some(missing),
        25,
        Some("c"),
        RunFields::default(),
    ));
    store(&db, scope, events).await;
    let mut names = Vec::new();
    let mut query = ThreadQuery { limit: 1, ..wide() };
    loop {
        let page = db
            .storage
            .query_threads(&scope, project(), &query)
            .await
            .unwrap();
        names.extend(page.items.iter().map(|t| t.thread_id.clone()));
        match page.next_cursor {
            Some(cursor) => query.cursor = Some(cursor),
            None => break,
        }
    }
    assert_eq!(names, ["b", "a", "c"]);

    // Turns page in start order across both kinds.
    let mut seen = Vec::new();
    let mut traces = 0;
    let mut turns = ThreadTurnsQuery {
        limit: 1,
        ..ThreadTurnsQuery::default()
    };
    loop {
        let detail = db
            .storage
            .get_thread(&scope, project(), "b", &turns, at(100))
            .await
            .unwrap()
            .unwrap();
        seen.extend(detail.turns.iter().map(|t| (t.start_time, t.is_root)));
        traces += detail.rootless_traces.len();
        match detail.next_cursor {
            Some(cursor) => turns.cursor = Some(cursor),
            None => break,
        }
    }
    assert_eq!(seen, [(at(10), true), (at(40), false)]);
    assert_eq!(traces, 1);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_rootless_turn_belongs_to_its_heads_project_and_answers_a_search_by_itself() {
    let db = TestDb::new().await;
    let scope = scope();
    let elsewhere = ProjectId::from_uuid(Uuid::now_v7());
    let missing = RunId::new_v7();
    let (trace, found) = (
        TraceId::from_uuid(Uuid::now_v7()),
        TraceId::from_uuid(Uuid::now_v7()),
    );
    let head = RunId::new_v7();
    let mut foreign_head = span(
        scope,
        trace,
        head,
        Some(missing),
        10,
        Some("t"),
        RunFields::default(),
    );
    foreign_head.identity.project_id = elsewhere;
    store(
        &db,
        scope,
        vec![
            foreign_head,
            // Here, but under a head of the other project.
            span(
                scope,
                trace,
                RunId::new_v7(),
                Some(head),
                11,
                Some("t"),
                RunFields::default(),
            ),
            span(
                scope,
                found,
                RunId::new_v7(),
                Some(missing),
                20,
                Some("s"),
                RunFields {
                    inputs: Some(Payload::inline("{\"q\":\"needle\"}")),
                    ..RunFields::default()
                },
            ),
        ],
    )
    .await;
    let names = |project_id: ProjectId, query: ThreadQuery| {
        let storage = &db.storage;
        async move {
            let page = storage
                .query_threads(&scope, project_id, &query)
                .await
                .unwrap();
            page.items
                .into_iter()
                .map(|t| t.thread_id)
                .collect::<Vec<_>>()
        }
    };
    assert_eq!(names(project(), wide()).await, ["s"]);
    assert_eq!(names(elsewhere, wide()).await, ["t"]);
    let search = |text: &str| ThreadQuery {
        search: Some(text.to_owned()),
        ..wide()
    };
    assert_eq!(names(project(), search("needle")).await, ["s"]);
    assert_eq!(
        names(project(), search("absent")).await,
        Vec::<String>::new()
    );
    db.drop().await;
}

/// Every turn of `thread` in `project()`, walked `limit` at a time.
async fn walk_turns(db: &TestDb, scope: WorkspaceScope, thread: &str, limit: u32) -> Vec<RunId> {
    let mut seen = Vec::new();
    let mut query = ThreadTurnsQuery {
        limit,
        ..ThreadTurnsQuery::default()
    };
    loop {
        let detail = db
            .storage
            .get_thread(&scope, project(), thread, &query, at(100))
            .await
            .unwrap()
            .unwrap();
        seen.extend(detail.turns.iter().map(|t| t.id));
        assert!(seen.len() < 100, "the walk repeats turns: {seen:?}");
        match detail.next_cursor {
            Some(cursor) => query.cursor = Some(cursor),
            None => return seen,
        }
    }
}

fn run_id(text: &str) -> RunId {
    RunId::from_uuid(text.parse().unwrap())
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn turns_that_start_together_page_in_byte_order() {
    // ClickHouse's `UUID` comparison reads the low half first, so each pair
    // below sorts one way as bytes and the other way there.
    let db = TestDb::new().await;
    let scope = scope();
    let first = run_id("00000000-0000-7000-8000-000000000009");
    let second = run_id("00000001-0000-7000-8000-000000000001");
    let third = run_id("00000002-0000-7000-8000-000000000000");
    let root = |run: RunId, start: i64, thread: &str, fields: RunFields| {
        span(
            scope,
            TraceId::from_uuid(Uuid::now_v7()),
            run,
            None,
            start,
            Some(thread),
            fields,
        )
    };
    let head = |run: RunId, start: i64, thread: &str| {
        span(
            scope,
            TraceId::from_uuid(Uuid::now_v7()),
            run,
            Some(RunId::new_v7()),
            start,
            Some(thread),
            RunFields::default(),
        )
    };
    let said = |text: &str| RunFields {
        inputs: Some(Payload::inline(format!("\"in {text}\""))),
        outputs: Some(Payload::inline(format!("\"out {text}\""))),
        ..RunFields::default()
    };
    store(
        &db,
        scope,
        vec![
            root(first, 10, "roots", said("first")),
            root(second, 10, "roots", said("second")),
            root(third, 10, "roots", said("third")),
            // Each kind of turn on either side of the other.
            root(
                run_id("00000000-0000-7000-8000-00000000000a"),
                20,
                "root first",
                said("r"),
            ),
            head(
                run_id("00000001-0000-7000-8000-000000000002"),
                20,
                "root first",
            ),
            head(
                run_id("00000000-0000-7000-8000-00000000000b"),
                30,
                "head first",
            ),
            root(
                run_id("00000001-0000-7000-8000-000000000003"),
                30,
                "head first",
                said("r"),
            ),
        ],
    )
    .await;
    for limit in [1, 2, 3] {
        assert_eq!(
            walk_turns(&db, scope, "roots", limit).await,
            [first, second, third],
            "limit {limit}"
        );
    }
    for thread in ["root first", "head first"] {
        let mut whole = walk_turns(&db, scope, thread, 50).await;
        assert_eq!(walk_turns(&db, scope, thread, 1).await, whole);
        whole.sort_unstable();
        assert_eq!(walk_turns(&db, scope, thread, 1).await, whole);
    }
    // A thread's first and last turn follow the same order.
    let detail = db
        .storage
        .get_thread(
            &scope,
            project(),
            "roots",
            &ThreadTurnsQuery::default(),
            at(100),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        detail.thread.first_inputs_preview.as_deref(),
        Some("\"in first\"")
    );
    assert_eq!(
        detail.thread.last_outputs_preview.as_deref(),
        Some("\"out third\"")
    );
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_list_of_threads_outgrows_one_query_parameter() {
    // Over 128 KiB of thread names: such a list follows the range.
    let db = TestDb::new().await;
    let scope = scope();
    let missing = RunId::new_v7();
    let mut events = Vec::new();
    for i in 0..4_000 {
        let thread = Uuid::now_v7().to_string();
        events.push(span(
            scope,
            TraceId::from_uuid(Uuid::now_v7()),
            RunId::new_v7(),
            Some(missing),
            10 + i % 100,
            Some(&thread),
            RunFields {
                inputs: Some(Payload::inline("\"needle\"")),
                ..RunFields::default()
            },
        ));
    }
    events.extend(turn(scope, Some("rooted"), 500, "needle", false, 1).1);
    store(&db, scope, events).await;
    let page = db
        .storage
        .query_threads(&scope, project(), &wide())
        .await
        .unwrap();
    assert_eq!(page.items.len(), 50);
    assert_eq!(page.items[0].thread_id, "rooted");
    assert!(page.next_cursor.is_some());
    let search = ThreadQuery {
        search: Some("needle".into()),
        ..wide()
    };
    let found = db
        .storage
        .query_threads(&scope, project(), &search)
        .await
        .unwrap();
    assert_eq!(found.items.len(), 50);
    assert_eq!(found.items[0].thread_id, "rooted");
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn thread_ids_at_their_limit_list_past_one_query_parameter() {
    let db = TestDb::new().await;
    let scope = scope();
    let missing = RunId::new_v7();
    let long = |i: i64, fill: &str| format!("{i:04}{}", fill.repeat(1_020));
    let mut events = Vec::new();
    // Rootless threads, read by name, whose quotes double in a parameter,
    // and root threads, whose feedback is read by name.
    for i in 0..200 {
        events.push(span(
            scope,
            TraceId::from_uuid(Uuid::now_v7()),
            RunId::new_v7(),
            Some(missing),
            10 + i,
            Some(&long(i, "'")),
            RunFields::default(),
        ));
        events.extend(turn(scope, Some(&long(i, "r")), 300 + i, "q", false, 1).1);
    }
    store(&db, scope, events).await;
    let oldest_root = long(0, "r");
    let mut on_thread = NewFeedback::new(FeedbackId::new_v7(), "helpful");
    on_thread.project_id = Some(project());
    on_thread.thread_id = Some(oldest_root.clone());
    on_thread.score = Some(Score::Number(1.0));
    db.storage
        .create_feedback(&scope, vec![on_thread])
        .await
        .unwrap();
    let query = ThreadQuery {
        limit: 200,
        ..wide()
    };
    let page = db
        .storage
        .query_threads(&scope, project(), &query)
        .await
        .unwrap();
    assert_eq!(page.items.len(), 200);
    let oldest = &page.items[199];
    assert_eq!(oldest.thread_id, oldest_root);
    assert_eq!(oldest.feedback_stats["helpful"].n, 1);
    let next = ThreadQuery {
        cursor: page.next_cursor,
        ..query
    };
    let page = db
        .storage
        .query_threads(&scope, project(), &next)
        .await
        .unwrap();
    assert_eq!(page.items.len(), 200);
    assert_eq!(page.items[0].thread_id, long(199, "'"));
    assert_eq!(page.next_cursor, None);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn one_thread_outgrows_one_query_parameter_of_turns() {
    let db = TestDb::new().await;
    let scope = scope();
    let missing = RunId::new_v7();
    let mut events = Vec::new();
    let mut last = None;
    for i in 0..4_000 {
        let run = RunId::new_v7();
        events.push(span(
            scope,
            TraceId::from_uuid(Uuid::now_v7()),
            run,
            Some(missing),
            10 + i % 100,
            Some("heads"),
            llm(1),
        ));
        last = Some(run);
        events.extend(turn(scope, Some("roots"), 10 + i % 100, "q", false, 1).1);
    }
    store(&db, scope, events).await;
    // Feedback on a turn past the first list of ids.
    let mut on_turn = NewFeedback::new(FeedbackId::new_v7(), "helpful");
    on_turn.run_id = last;
    on_turn.score = Some(Score::Bool(true));
    db.storage
        .create_feedback(&scope, vec![on_turn])
        .await
        .unwrap();
    for thread in ["heads", "roots"] {
        let detail = db
            .storage
            .get_thread(
                &scope,
                project(),
                thread,
                &ThreadTurnsQuery::default(),
                at(2_000),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(detail.thread.turn_count, 4_000, "{thread}");
        assert_eq!(detail.thread.total_tokens, Some(4_000), "{thread}");
        assert_eq!(
            detail.thread.feedback_stats.contains_key("helpful"),
            thread == "heads",
            "{thread}"
        );
    }
    let page = db
        .storage
        .query_threads(&scope, project(), &wide())
        .await
        .unwrap();
    assert_eq!(page.items.len(), 2);
    assert!(page.items.iter().all(|t| t.turn_count == 4_000));
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn rootless_turns_walk_once_among_root_turns() {
    let db = TestDb::new().await;
    let scope = scope();
    let missing = RunId::new_v7();
    let head = |thread: &str, start: i64| {
        let run = RunId::new_v7();
        let trace = TraceId::from_uuid(Uuid::now_v7());
        let event = span(
            scope,
            trace,
            run,
            Some(missing),
            start,
            Some(thread),
            RunFields::default(),
        );
        (run, event)
    };
    let (root, mut events) = turn(scope, Some("mixed"), 20, "q", false, 1);
    let mut expected = Vec::new();
    for start in [10, 30, 40, 50] {
        let (run, event) = head("mixed", start);
        expected.push(run);
        events.push(event);
    }
    expected.insert(1, root.run_id);
    let mut alone = Vec::new();
    for start in [10, 20, 30] {
        let (run, event) = head("heads", start);
        alone.push(run);
        events.push(event);
    }
    store(&db, scope, events).await;
    for limit in 1..=6 {
        assert_eq!(
            walk_turns(&db, scope, "mixed", limit).await,
            expected,
            "limit {limit}"
        );
        assert_eq!(
            walk_turns(&db, scope, "heads", limit).await,
            alone,
            "limit {limit}"
        );
    }
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_thread_read_holds_the_heads_of_its_project_alone() {
    let db = TestDb::new().await;
    let scope = scope();
    let elsewhere = ProjectId::from_uuid(Uuid::now_v7());
    let missing = RunId::new_v7();
    let (here, there) = (RunId::new_v7(), RunId::new_v7());
    let mut foreign = span(
        scope,
        TraceId::from_uuid(Uuid::now_v7()),
        there,
        Some(missing),
        20,
        Some("t"),
        RunFields::default(),
    );
    foreign.identity.project_id = elsewhere;
    let own = span(
        scope,
        TraceId::from_uuid(Uuid::now_v7()),
        here,
        Some(missing),
        10,
        Some("t"),
        RunFields::default(),
    );
    store(&db, scope, vec![own, foreign]).await;
    for (project_id, head) in [(project(), here), (elsewhere, there)] {
        let detail = db
            .storage
            .get_thread(
                &scope,
                project_id,
                "t",
                &ThreadTurnsQuery::default(),
                at(100),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(detail.thread.turn_count, 1);
        assert_eq!(detail.thread.rootless_turn_count, 1);
        let turns: Vec<RunId> = detail.turns.iter().map(|t| t.id).collect();
        assert_eq!(turns, [head]);
    }
    let unrelated = ProjectId::from_uuid(Uuid::now_v7());
    let nothing = db
        .storage
        .get_thread(
            &scope,
            unrelated,
            "t",
            &ThreadTurnsQuery::default(),
            at(100),
        )
        .await
        .unwrap();
    assert!(nothing.is_none());
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_head_before_the_range_is_no_turn_of_it() {
    let db = TestDb::new().await;
    let scope = scope();
    let trace = TraceId::from_uuid(Uuid::now_v7());
    let head = RunId::new_v7();
    store(
        &db,
        scope,
        vec![
            span(
                scope,
                trace,
                head,
                Some(RunId::new_v7()),
                5,
                Some("t"),
                RunFields::default(),
            ),
            span(
                scope,
                trace,
                RunId::new_v7(),
                Some(head),
                50,
                Some("t"),
                RunFields::default(),
            ),
        ],
    )
    .await;
    let threads = |query: ThreadQuery| {
        let storage = &db.storage;
        async move {
            let page = storage
                .query_threads(&scope, project(), &query)
                .await
                .unwrap();
            page.items
                .into_iter()
                .map(|t| t.turn_count)
                .collect::<Vec<_>>()
        }
    };
    assert_eq!(threads(ThreadQuery::new(range(40, 100))).await, [0_u64; 0]);
    assert_eq!(threads(ThreadQuery::new(range(0, 100))).await, [1]);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_page_of_threads_reads_on_past_threads_read_by_name() {
    // "x1" and "x2" sort first among root runs and past every other thread
    // only through a rootless turn: on the page after them, they fill the
    // root runs' rows and leave, and "y" and "z" must still come.
    let db = TestDb::new().await;
    let scope = scope();
    let missing = RunId::new_v7();
    let mut events = Vec::new();
    for (thread, root, head) in [("x1", 90, 200), ("x2", 89, 199)] {
        events.extend(turn(scope, Some(thread), root, "q", false, 1).1);
        events.push(span(
            scope,
            TraceId::from_uuid(Uuid::now_v7()),
            RunId::new_v7(),
            Some(missing),
            head,
            Some(thread),
            RunFields::default(),
        ));
    }
    events.extend(turn(scope, Some("y"), 50, "q", false, 1).1);
    events.extend(turn(scope, Some("z"), 40, "q", false, 1).1);
    store(&db, scope, events).await;
    let mut names = Vec::new();
    let mut query = ThreadQuery { limit: 1, ..wide() };
    loop {
        let page = db
            .storage
            .query_threads(&scope, project(), &query)
            .await
            .unwrap();
        names.extend(page.items.iter().map(|t| t.thread_id.clone()));
        match page.next_cursor {
            Some(cursor) => query.cursor = Some(cursor),
            None => break,
        }
    }
    assert_eq!(names, ["x1", "x2", "y", "z"]);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_rootless_turn_with_two_failed_runs_counts_once() {
    let db = TestDb::new().await;
    let scope = scope();
    let trace = TraceId::from_uuid(Uuid::now_v7());
    let head = RunId::new_v7();
    store(
        &db,
        scope,
        vec![
            span(
                scope,
                trace,
                head,
                Some(RunId::new_v7()),
                10,
                Some("t"),
                failed(),
            ),
            span(
                scope,
                trace,
                RunId::new_v7(),
                Some(head),
                11,
                Some("t"),
                failed(),
            ),
        ],
    )
    .await;
    let page = db
        .storage
        .query_threads(&scope, project(), &wide())
        .await
        .unwrap();
    assert_eq!(page.items[0].rootless_error_turn_count, 1);
    let detail = db
        .storage
        .get_thread(
            &scope,
            project(),
            "t",
            &ThreadTurnsQuery::default(),
            at(100),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(detail.thread.rootless_error_turn_count, 1);
    assert_eq!(detail.rootless_traces[0].error_run_count, 2);
    db.drop().await;
}
