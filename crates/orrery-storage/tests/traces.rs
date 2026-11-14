//! Trace loads against the real ClickHouse from
//! `deploy/docker-compose.yml` (`just test-integration`).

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
use orrery_core::dotted_order::DottedOrder;
use orrery_core::feedback::{NewFeedback, Score};
use orrery_core::filter::RunFilter;
use orrery_core::ids::{
    FeedbackId, OtelSpanId, OtelTraceId, ProjectId, RunId, TraceId, WorkspaceId, WorkspaceScope,
};
use orrery_core::query::{ChangedRunsQuery, RunQuery, SortDirection, TimeRange};
use orrery_core::rule::scan_filter;
use orrery_core::run::{EventKind, EventSource, Payload, RunEvent, RunFields, RunStatus, RunType};
use orrery_core::stats::{StatsInterval, StatsQuery};
use orrery_core::thread::ThreadQuery;
use orrery_core::time::Timestamp;
use orrery_core::trace::{ROOT_WAIT_PERIOD, RootState, TraceQuery, TraceSort, TraceSummary};
use orrery_core::usage::{CostUsage, TokenUsage, Usd};
use orrery_storage::{MAX_TRACE_RUNS, Storage, WriteBatch};
use uuid::Uuid;

/// A LangSmith run: start and end events with a dotted order.
fn langsmith_run(
    scope: WorkspaceScope,
    order: &DottedOrder,
    run_type: &str,
    tokens: Option<u64>,
) -> Vec<RunEvent> {
    let id = identity(scope, order.trace_id(), order.run_id(), order.start_time());
    let fields = RunFields {
        name: Some(format!("{run_type} run")),
        run_type: Some(RunType::new(run_type)),
        parent_run_id: order.parent_run_id(),
        dotted_order: Some(order.to_string()),
        ..RunFields::default()
    };
    let end_time = order.start_time().saturating_add_micros(1_000_000);
    let end = RunFields {
        end_time: Some(end_time),
        tokens: TokenUsage {
            total_tokens: tokens,
            ..TokenUsage::default()
        },
        cost: CostUsage {
            total_cost: tokens.map(|t| Usd::from_nanos(i64::try_from(t).unwrap() * 1_000)),
            ..Default::default()
        },
        ..fields.clone()
    };
    vec![
        event(id, EventKind::Start, 1, order.start_time(), fields),
        event(id, EventKind::End, 2, end_time, end),
    ]
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn langsmith_traces_load_in_dotted_order_with_model_totals() {
    let db = TestDb::new().await;
    let scope = scope();
    let root_id = RunId::new_v7();
    let root = DottedOrder::root(at(0), root_id);
    let llm = root.child(at(1), RunId::new_v7());
    let tool = root.child(at(3), RunId::new_v7());
    let nested = llm.child(at(2), RunId::new_v7());
    let mut events = Vec::new();
    events.extend(langsmith_run(scope, &root, "chain", Some(500)));
    events.extend(langsmith_run(scope, &llm, "llm", Some(100)));
    events.extend(langsmith_run(scope, &nested, "embedding", Some(7)));
    events.extend(langsmith_run(scope, &tool, "tool", Some(1_000)));
    events.reverse();
    db.storage
        .write(WriteBatch::of_events(scope, events))
        .await
        .unwrap();

    let tree = db
        .storage
        .get_trace(&scope, root.trace_id())
        .await
        .unwrap()
        .unwrap();
    let order: Vec<(RunId, u32)> = tree.runs.iter().map(|r| (r.id, r.depth)).collect();
    assert_eq!(
        order,
        [
            (root_id, 0),
            (llm.run_id(), 1),
            (nested.run_id(), 2),
            (tool.run_id(), 1)
        ]
    );
    for (run, expected) in tree.runs.iter().zip([&root, &llm, &nested, &tool]) {
        assert_eq!(run.dotted_order, expected.to_string());
        assert_eq!(run.status, RunStatus::Success);
        assert!(!run.placeholder);
    }
    assert_eq!(tree.run_count, 4);
    // Only model runs count: 100 + 7, not the chain's or tool's.
    assert_eq!(tree.total_tokens, Some(107));
    assert_eq!(tree.total_cost, Some(Usd::from_nanos(107_000)));
    assert_eq!(tree.start_time, Some(at(0)));
    assert_eq!(tree.end_time, Some(at(4)));

    // Several traces at once read like one at a time.
    let second = DottedOrder::root(at(10), RunId::new_v7());
    let second_child = second.child(at(11), RunId::new_v7());
    let mut events = langsmith_run(scope, &second, "chain", None);
    events.extend(langsmith_run(scope, &second_child, "llm", Some(3)));
    db.storage
        .write(WriteBatch::of_events(scope, events))
        .await
        .unwrap();
    let mut trees = db
        .storage
        .get_traces(
            &scope,
            &[
                second.trace_id(),
                root.trace_id(),
                TraceId::from_uuid(Uuid::now_v7()),
                root.trace_id(),
            ],
        )
        .await
        .unwrap();
    trees.sort_by_key(|tree| tree.start_time);
    let second_tree = db
        .storage
        .get_trace(&scope, second.trace_id())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(trees, [tree, second_tree]);
    assert!(db.storage.get_traces(&scope, &[]).await.unwrap().is_empty());
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
#[allow(clippy::too_many_lines)]
async fn otlp_children_before_their_parents_hang_under_placeholders() {
    let db = TestDb::new().await;
    let scope = scope();
    let otel_trace = OtelTraceId::from_hex("0af7651916cd43dd8448eb211c80319c").unwrap();
    let trace = TraceId::from_otel(otel_trace);
    let span = |hex: &str| RunId::from_otel(OtelSpanId::from_hex(hex).unwrap(), otel_trace);
    let (parent, child, grandchild) = (
        span("00000000000000a1"),
        span("00000000000000b2"),
        span("00000000000000c3"),
    );
    let otlp = |run: RunId, parent: Option<RunId>, start: i64| {
        let mut e = event(
            identity(scope, trace, run, at(start)),
            EventKind::End,
            1,
            at(start + 1),
            RunFields {
                parent_run_id: parent,
                name: Some(format!("span {start}")),
                end_time: Some(at(start + 1)),
                ..RunFields::default()
            },
        );
        e.source = EventSource::Otlp;
        e
    };
    // The child and grandchild arrive; the parent span does not (yet).
    db.storage
        .write(WriteBatch::of_events(
            scope,
            vec![
                otlp(grandchild, Some(child), 2),
                otlp(child, Some(parent), 1),
            ],
        ))
        .await
        .unwrap();
    let tree = db.storage.get_trace(&scope, trace).await.unwrap().unwrap();
    let shape: Vec<(RunId, u32, bool)> = tree
        .runs
        .iter()
        .map(|r| (r.id, r.depth, r.placeholder))
        .collect();
    assert_eq!(
        shape,
        [(parent, 0, true), (child, 1, false), (grandchild, 2, false)]
    );
    assert_eq!(tree.run_count, 2);
    // Derived dotted orders follow the parent chain.
    assert!(
        tree.runs[2]
            .dotted_order
            .starts_with(&tree.runs[1].dotted_order)
    );
    assert_eq!(tree.runs[2].dotted_order.matches('.').count(), 2);

    // A sibling that started earlier arrives later: the one shared
    // placeholder moves to the earliest direct child, without inventing a run.
    assert_eq!(tree.runs[0].start_time, at(1));
    let former_order = tree.runs[1].dotted_order.clone();
    let early = span("00000000000000d4");
    db.storage
        .write(WriteBatch::of_events(
            scope,
            vec![otlp(early, Some(parent), -3)],
        ))
        .await
        .unwrap();
    let provisional = db.storage.get_trace(&scope, trace).await.unwrap().unwrap();
    assert_eq!(provisional.run_count, 3);
    assert_eq!(provisional.runs.iter().filter(|r| r.placeholder).count(), 1);
    let missing = &provisional.runs[0];
    assert_eq!(missing.id, parent);
    assert_eq!(missing.start_time, at(-3));
    assert!(missing.end_time.is_none() && missing.latency_ms.is_none());
    assert!(missing.total_tokens.is_none() && missing.total_cost.is_none());
    assert_ne!(
        provisional
            .runs
            .iter()
            .find(|r| r.id == child)
            .unwrap()
            .dotted_order,
        former_order
    );
    assert_eq!(
        db.storage.get_trace(&scope, trace).await.unwrap().unwrap(),
        provisional
    );
    assert!(
        db.storage
            .get_run(&scope, parent, None)
            .await
            .unwrap()
            .is_none()
    );

    // The parent arrives: no placeholder any more.
    db.storage
        .write(WriteBatch::of_events(scope, vec![otlp(parent, None, -5)]))
        .await
        .unwrap();
    let tree = db.storage.get_trace(&scope, trace).await.unwrap().unwrap();
    assert!(tree.runs.iter().all(|r| !r.placeholder));
    assert_eq!(tree.runs[0].id, parent);
    assert_eq!(tree.run_count, 4);
    assert_eq!(tree.runs[0].start_time, at(-5));
    assert_eq!(
        db.storage.get_traces(&scope, &[trace]).await.unwrap(),
        [tree]
    );

    // Other workspaces and other traces see nothing.
    let other = WorkspaceScope::new(WorkspaceId::new_v7());
    assert!(db.storage.get_trace(&other, trace).await.unwrap().is_none());
    assert!(
        db.storage
            .get_trace(&scope, TraceId::from_uuid(Uuid::now_v7()))
            .await
            .unwrap()
            .is_none()
    );
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn huge_traces_are_capped_but_counted() {
    let db = TestDb::new().await;
    let scope = scope();
    let trace = TraceId::from_uuid(Uuid::now_v7());
    let root = RunId::from_uuid(trace.as_uuid());
    let total = MAX_TRACE_RUNS + 5;
    let base = Timestamp::parse("2026-10-27T00:00:00Z").unwrap();
    let events: Vec<RunEvent> = (0..total)
        .map(|i| {
            let run = if i == 0 { root } else { RunId::new_v7() };
            let start = base.saturating_add_micros(i64::try_from(i).unwrap());
            event(
                identity(scope, trace, run, start),
                EventKind::Start,
                i,
                start,
                RunFields {
                    parent_run_id: (i > 0).then_some(root),
                    ..RunFields::default()
                },
            )
        })
        .collect();
    db.storage
        .write(WriteBatch::of_events(scope, events))
        .await
        .unwrap();
    let tree = db.storage.get_trace(&scope, trace).await.unwrap().unwrap();
    assert_eq!(tree.run_count, total);
    assert_eq!(tree.runs.len(), usize::try_from(MAX_TRACE_RUNS).unwrap());
    assert_eq!(tree.runs[0].id, root);
    // Several traces share the cap: the earliest runs come back, counted.
    let small = TraceId::from_uuid(Uuid::now_v7());
    let small_start = base.saturating_add_micros(-1);
    db.storage
        .write(WriteBatch::of_events(
            scope,
            vec![event(
                identity(scope, small, RunId::from_uuid(small.as_uuid()), small_start),
                EventKind::Start,
                1,
                small_start,
                RunFields::default(),
            )],
        ))
        .await
        .unwrap();
    let trees = db
        .storage
        .get_traces(&scope, &[trace, small])
        .await
        .unwrap();
    let returned: usize = trees.iter().map(|t| t.runs.len()).sum();
    assert!(
        returned <= usize::try_from(MAX_TRACE_RUNS).unwrap() + 1,
        "{returned}"
    );
    for tree in &trees {
        assert_eq!(
            tree.run_count,
            if tree.trace_id == trace { total } else { 1 }
        );
    }
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_placeholder_past_the_cap_observes_no_usage() {
    // A rootless trace over the cap: its totals come from every run, and
    // the missing parent's placeholder, which has no parent of its own
    // either, is not the root those totals belong to.
    let db = TestDb::new().await;
    let scope = scope();
    let trace = TraceId::from_uuid(Uuid::now_v7());
    let missing = RunId::new_v7();
    let total = MAX_TRACE_RUNS + 2;
    let base = Timestamp::parse("2026-10-27T00:00:00Z").unwrap();
    let events: Vec<RunEvent> = (0..total)
        .map(|i| {
            let start = base.saturating_add_micros(i64::try_from(i).unwrap());
            event(
                identity(scope, trace, RunId::new_v7(), start),
                EventKind::Start,
                i,
                start,
                RunFields {
                    parent_run_id: Some(missing),
                    run_type: Some(RunType::new("llm")),
                    tokens: TokenUsage {
                        // The last run lies past the cap.
                        total_tokens: (i == total - 1).then_some(7),
                        ..TokenUsage::default()
                    },
                    ..RunFields::default()
                },
            )
        })
        .collect();
    db.storage
        .write(WriteBatch::of_events(scope, events))
        .await
        .unwrap();
    let tree = db.storage.get_trace(&scope, trace).await.unwrap().unwrap();
    assert_eq!(tree.run_count, total);
    assert_eq!(tree.total_tokens, Some(7));
    let placeholder = tree.runs.iter().find(|run| run.id == missing).unwrap();
    assert!(placeholder.placeholder);
    assert_eq!(placeholder.parent_run_id, None);
    assert_eq!(placeholder.total_tokens, None);
    assert_eq!(placeholder.total_cost, None);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_run_split_across_projects_reads_as_its_start_everywhere() {
    // The create went to the run's project; its end, received later, to
    // another (a patch naming another session, or a deferred update
    // written to `default`).
    let db = TestDb::new().await;
    let scope = scope();
    let uuid = Uuid::now_v7();
    let (trace, run) = (TraceId::from_uuid(uuid), RunId::from_uuid(uuid));
    let start = identity(scope, trace, run, at(0));
    let mut end = start;
    end.project_id = orrery_core::ids::ProjectId::new_v7();
    db.storage
        .write(WriteBatch::of_events(
            scope,
            vec![event(
                start,
                EventKind::Start,
                1,
                at(1),
                RunFields {
                    name: Some("created".to_owned()),
                    inputs: Some(orrery_core::run::Payload::inline(r#"{"q":1}"#)),
                    ..RunFields::default()
                },
            )],
        ))
        .await
        .unwrap();
    db.storage
        .write(WriteBatch::of_events(
            scope,
            vec![event(
                end,
                EventKind::End,
                2,
                at(5),
                RunFields {
                    end_time: Some(at(4)),
                    ..RunFields::default()
                },
            )],
        ))
        .await
        .unwrap();
    for hint in [Some(trace), None] {
        let detail = db
            .storage
            .get_run(&scope, run, hint)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(detail.summary.project_id, start.project_id, "{hint:?}");
        assert_eq!(detail.summary.name.as_deref(), Some("created"));
        assert!(detail.inputs.is_some());
    }
    let tree = db.storage.get_trace(&scope, trace).await.unwrap().unwrap();
    assert_eq!(tree.runs.len(), 1);
    assert_eq!(tree.runs[0].project_id, start.project_id);
    assert_eq!(tree.runs[0].name.as_deref(), Some("created"));
    let trees = db.storage.get_traces(&scope, &[trace]).await.unwrap();
    assert_eq!(trees[0].runs[0].project_id, start.project_id);
    db.drop().await;
}

/// The range of the summaries' tests: `at(0)` to `at(1000)`.
fn window() -> TimeRange {
    TimeRange {
        from: at(0),
        to: at(1_000),
    }
}

/// A span as OTLP delivers it: one end event, received when it ended.
fn span(
    scope: WorkspaceScope,
    trace: TraceId,
    run: RunId,
    parent: Option<RunId>,
    start: i64,
    fields: RunFields,
) -> RunEvent {
    event(
        identity(scope, trace, run, at(start)),
        EventKind::End,
        1,
        at(start + 1),
        RunFields {
            name: Some(format!("run at {start}")),
            run_type: fields.run_type.clone().or(Some(RunType::new("chain"))),
            parent_run_id: parent,
            end_time: Some(at(start + 1)),
            ..fields
        },
    )
}

fn in_project(mut run: RunEvent, project: ProjectId) -> RunEvent {
    run.identity.project_id = project;
    run
}

fn other_project() -> ProjectId {
    ProjectId::from_uuid(Uuid::from_u128(0x0190_f3a0_0000_7000_8000_0000_0000_0002))
}

async fn store(db: &TestDb, scope: WorkspaceScope, events: Vec<RunEvent>) {
    db.storage
        .write(WriteBatch::of_events(scope, events))
        .await
        .unwrap();
}

/// Every trace of the window in `project()`, oldest first, at `at(2000)`.
async fn summaries(db: &TestDb, scope: WorkspaceScope) -> Vec<TraceSummary> {
    let query = TraceQuery {
        sort: TraceSort {
            direction: SortDirection::Asc,
            ..TraceSort::default()
        },
        ..TraceQuery::new(vec![project()], window())
    };
    db.storage
        .query_traces(&scope, &query, at(2_000))
        .await
        .unwrap()
        .items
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

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_child_before_its_root_is_a_trace_with_an_unknown_outcome() {
    let db = TestDb::new().await;
    let scope = scope();
    let trace = TraceId::from_uuid(Uuid::now_v7());
    let (root, child) = (RunId::from_uuid(trace.as_uuid()), RunId::new_v7());
    store(
        &db,
        scope,
        vec![span(
            scope,
            trace,
            child,
            Some(root),
            10,
            RunFields {
                inputs: Some(Payload::inline("{\"q\":\"child\"}")),
                outputs: Some(Payload::inline("{\"a\":\"child\"}")),
                ..llm(5)
            },
        )],
    )
    .await;
    let items = summaries(&db, scope).await;
    assert_eq!(items.len(), 1);
    let summary = &items[0];
    assert_eq!(summary.trace_id, trace);
    assert_eq!(summary.head_run_id, child);
    assert_eq!(summary.start_time, at(10));
    assert_eq!(summary.name.as_deref(), Some("run at 10"));
    assert_eq!(summary.root_state, RootState::Awaiting);
    // The child succeeded; the trace's outcome is unknown, never success.
    assert_eq!(summary.status, None);
    assert_eq!(summary.end_time, None);
    assert_eq!(summary.latency_ms, None);
    assert_eq!(summary.inputs_preview, None);
    assert_eq!(summary.outputs_preview, None);
    assert_eq!(summary.run_count, 1);
    assert_eq!(summary.total_tokens, Some(5));
    // Another workspace sees nothing of it.
    let other = WorkspaceScope::new(WorkspaceId::new_v7());
    assert_eq!(summaries(&db, other).await, Vec::new());
    assert!(
        db.storage
            .trace_facts(&other, &[trace], at(2_000))
            .await
            .unwrap()
            .is_empty()
    );
    // The child is no root, but its trace has been quiet past the settle
    // window: `root_only` lists it for its missing parent (ADR 0041).
    let roots = RunQuery {
        root_only: true,
        ..RunQuery::new(vec![project()], window())
    };
    let listed = |items: Vec<orrery_core::run::RunSummary>| {
        items
            .into_iter()
            .map(|run| (run.id, run.is_root, run.parent_missing))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        listed(db.storage.query_runs(&scope, &roots).await.unwrap().items),
        vec![(child, false, true)]
    );

    // The root lands: the same trace, with the root's outcome and a head
    // that moved.
    store(
        &db,
        scope,
        vec![span(
            scope,
            trace,
            root,
            None,
            5,
            RunFields {
                error: Some(Payload::inline("\"boom\"")),
                ..RunFields::default()
            },
        )],
    )
    .await;
    let items = summaries(&db, scope).await;
    assert_eq!(items.len(), 1);
    let summary = &items[0];
    assert_eq!(summary.head_run_id, root);
    assert_eq!(summary.start_time, at(5));
    assert_eq!(summary.root_state, RootState::Present);
    assert_eq!(summary.status, Some(RunStatus::Error));
    assert_eq!(summary.end_time, Some(at(6)));
    assert_eq!(summary.run_count, 2);
    assert_eq!(summary.error_run_count, 1);
    // With its parent stored, the child is a child again.
    assert_eq!(
        listed(db.storage.query_runs(&scope, &roots).await.unwrap().items),
        vec![(root, true, false)]
    );
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn an_earlier_orphan_takes_over_and_two_tops_give_one_entry() {
    let db = TestDb::new().await;
    let scope = scope();
    let trace = TraceId::from_uuid(Uuid::now_v7());
    let (missing, later, earlier) = (RunId::new_v7(), RunId::new_v7(), RunId::new_v7());
    let inner = RunId::new_v7();
    store(
        &db,
        scope,
        vec![
            span(scope, trace, later, Some(missing), 20, RunFields::default()),
            // A stored parent: never a head, however early it starts.
            span(scope, trace, inner, Some(later), 3, RunFields::default()),
        ],
    )
    .await;
    let items = summaries(&db, scope).await;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].head_run_id, later);
    store(
        &db,
        scope,
        vec![span(
            scope,
            trace,
            earlier,
            Some(missing),
            10,
            RunFields::default(),
        )],
    )
    .await;
    let items = summaries(&db, scope).await;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].head_run_id, earlier);
    assert_eq!(items[0].start_time, at(10));
    assert_eq!(items[0].run_count, 3);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_head_out_of_scope_gives_no_entry() {
    let db = TestDb::new().await;
    let scope = scope();
    // A root before the window, a child inside.
    let before = TraceId::from_uuid(Uuid::now_v7());
    let before_root = RunId::from_uuid(before.as_uuid());
    // A root in another project, a child here.
    let elsewhere = TraceId::from_uuid(Uuid::now_v7());
    let elsewhere_root = RunId::from_uuid(elsewhere.as_uuid());
    // Two roots, the first in another project.
    let multi = TraceId::from_uuid(Uuid::now_v7());
    let (first_root, second_root) = (RunId::from_uuid(multi.as_uuid()), RunId::new_v7());
    // A rootless trace whose head lies before the window.
    let past = TraceId::from_uuid(Uuid::now_v7());
    let (past_head, past_missing) = (RunId::new_v7(), RunId::new_v7());
    store(
        &db,
        scope,
        vec![
            span(scope, before, before_root, None, -100, RunFields::default()),
            span(
                scope,
                before,
                RunId::new_v7(),
                Some(before_root),
                10,
                RunFields::default(),
            ),
            in_project(
                span(
                    scope,
                    elsewhere,
                    elsewhere_root,
                    None,
                    11,
                    RunFields::default(),
                ),
                other_project(),
            ),
            span(
                scope,
                elsewhere,
                RunId::new_v7(),
                Some(elsewhere_root),
                12,
                RunFields::default(),
            ),
            in_project(
                span(scope, multi, first_root, None, 13, RunFields::default()),
                other_project(),
            ),
            span(scope, multi, second_root, None, 14, RunFields::default()),
            span(
                scope,
                past,
                past_head,
                Some(past_missing),
                -5,
                RunFields::default(),
            ),
            span(
                scope,
                past,
                RunId::new_v7(),
                Some(past_head),
                15,
                RunFields::default(),
            ),
        ],
    )
    .await;
    assert_eq!(summaries(&db, scope).await, Vec::new());
    // Each trace has one entry, under its head's project.
    let both = TraceQuery::new(vec![project(), other_project()], window());
    let page = db
        .storage
        .query_traces(&scope, &both, at(2_000))
        .await
        .unwrap();
    let mut heads: Vec<_> = page
        .items
        .iter()
        .map(|t| (t.trace_id, t.project_id))
        .collect();
    heads.sort();
    let mut expected = vec![(elsewhere, other_project()), (multi, other_project())];
    expected.sort();
    assert_eq!(heads, expected);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_trace_of_only_a_cycle_is_headed_by_its_first_run() {
    let db = TestDb::new().await;
    let scope = scope();
    let trace = TraceId::from_uuid(Uuid::now_v7());
    let (a, b) = (RunId::new_v7(), RunId::new_v7());
    store(
        &db,
        scope,
        vec![
            span(scope, trace, a, Some(b), 20, RunFields::default()),
            span(scope, trace, b, Some(a), 10, RunFields::default()),
        ],
    )
    .await;
    let items = summaries(&db, scope).await;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].head_run_id, b);
    assert_eq!(items[0].root_state, RootState::Awaiting);
    assert_eq!(items[0].status, None);
    assert!(!items[0].remote_parent);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_run_under_conflicting_identities_counts_once() {
    // The same run id under two start times: the identity with a start
    // wins, so it is the head, and the trace has one run.
    let db = TestDb::new().await;
    let scope = scope();
    let trace = TraceId::from_uuid(Uuid::now_v7());
    let (run, missing) = (RunId::new_v7(), RunId::new_v7());
    let start = event(
        identity(scope, trace, run, at(20)),
        EventKind::Start,
        1,
        at(20),
        RunFields {
            parent_run_id: Some(missing),
            ..RunFields::default()
        },
    );
    let stray = event(
        identity(scope, trace, run, at(10)),
        EventKind::Update,
        2,
        at(21),
        RunFields {
            parent_run_id: Some(missing),
            ..RunFields::default()
        },
    );
    store(&db, scope, vec![start, stray]).await;
    let items = summaries(&db, scope).await;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].head_run_id, run);
    assert_eq!(items[0].start_time, at(20));
    assert_eq!(items[0].run_count, 1);
    db.drop().await;
}

/// What the reads that look for rootless traces find in `project()`: traces
/// under a `root_state` filter, the stats count and the threads.
async fn rootless_reads(db: &TestDb, scope: WorkspaceScope) -> (usize, u64, usize) {
    let filtered = TraceQuery {
        root_state: vec![RootState::Absent, RootState::Awaiting],
        ..TraceQuery::new(vec![project()], window())
    };
    let traces = db
        .storage
        .query_traces(&scope, &filtered, at(2_000))
        .await
        .unwrap();
    let stats = StatsQuery {
        from: window().from,
        to: window().to,
        interval: StatsInterval::OneHour,
        root_only: true,
    };
    let counts = db
        .storage
        .project_rootless_counts(&scope, project(), &stats)
        .await
        .unwrap();
    let threads = db
        .storage
        .query_threads(&scope, project(), &ThreadQuery::new(window()))
        .await
        .unwrap();
    (
        traces.items.len(),
        counts.totals.rootless_trace_count,
        threads.items.len(),
    )
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_losing_identity_without_a_parent_does_not_hide_a_rootless_trace() {
    // The stray update names no parent, so its row reads as a root, yet the
    // selected run has a parent: the trace is rootless by data model 5.7.
    let db = TestDb::new().await;
    let scope = scope();
    let trace = TraceId::from_uuid(Uuid::now_v7());
    let (run, missing) = (RunId::new_v7(), RunId::new_v7());
    let start = event(
        identity(scope, trace, run, at(20)),
        EventKind::Start,
        1,
        at(20),
        RunFields {
            parent_run_id: Some(missing),
            thread_id: Some("t".into()),
            ..RunFields::default()
        },
    );
    let stray = event(
        identity(scope, trace, run, at(10)),
        EventKind::Update,
        2,
        at(21),
        RunFields {
            outputs: Some(Payload::inline("1")),
            ..RunFields::default()
        },
    );
    store(&db, scope, vec![start, stray]).await;
    let items = summaries(&db, scope).await;
    assert_eq!(items.len(), 1);
    assert_ne!(items[0].root_state, RootState::Present);
    assert_eq!(rootless_reads(&db, scope).await, (1, 1, 1));
    db.drop().await;
}

/// A strict expected failure of an open issue: a rootless read cannot see a
/// conflict whose other side lies outside its scope (data model section 14).
/// When a change lets it, this test fails: drop `should_panic` then.
#[tokio::test]
#[ignore = "needs containers: just test-integration"]
#[should_panic(expected = "hidden by a stray root row")]
async fn a_losing_identity_hides_a_rootless_trace_when_the_selected_one_is_out_of_scope() {
    let db = TestDb::new().await;
    let scope = scope();
    let trace = TraceId::from_uuid(Uuid::now_v7());
    let (head, run) = (RunId::new_v7(), RunId::new_v7());
    let selected = in_project(
        event(
            identity(scope, trace, run, at(30)),
            EventKind::Start,
            1,
            at(30),
            RunFields {
                parent_run_id: Some(head),
                ..RunFields::default()
            },
        ),
        other_project(),
    );
    let stray = event(
        identity(scope, trace, run, at(40)),
        EventKind::Update,
        2,
        at(41),
        RunFields {
            outputs: Some(Payload::inline("1")),
            ..RunFields::default()
        },
    );
    let top = span(
        scope,
        trace,
        head,
        Some(RunId::new_v7()),
        20,
        RunFields {
            thread_id: Some("t".into()),
            ..RunFields::default()
        },
    );
    store(&db, scope, vec![top, selected, stray]).await;
    let items = summaries(&db, scope).await;
    let found = rootless_reads(&db, scope).await;
    db.drop().await;
    assert_eq!(items.len(), 1);
    assert_ne!(items[0].root_state, RootState::Present);
    assert_eq!(found, (1, 1, 1), "hidden by a stray root row");
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn the_first_root_of_several_heads_a_trace() {
    let db = TestDb::new().await;
    let scope = scope();
    let trace = TraceId::from_uuid(Uuid::now_v7());
    let (first, second) = (RunId::from_uuid(trace.as_uuid()), RunId::new_v7());
    store(
        &db,
        scope,
        vec![
            span(scope, trace, second, None, 20, llm(2)),
            span(scope, trace, first, None, 10, llm(3)),
        ],
    )
    .await;
    let items = summaries(&db, scope).await;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].head_run_id, first);
    assert_eq!(items[0].status, Some(RunStatus::Success));
    assert_eq!(items[0].total_tokens, Some(5));
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_trace_past_the_cap_keeps_its_state_from_its_newest_run() {
    let db = TestDb::new().await;
    let scope = scope();
    let trace = TraceId::from_uuid(Uuid::now_v7());
    let missing = RunId::new_v7();
    let total = MAX_TRACE_RUNS + 1;
    let events: Vec<RunEvent> = (0..total)
        .map(|i| {
            let start = at(0).saturating_add_micros(i64::try_from(i).unwrap());
            let last = i == total - 1;
            event(
                identity(scope, trace, RunId::new_v7(), start),
                EventKind::Start,
                i,
                // Only the run past the cap is recent.
                if last { at(5_000) } else { at(0) },
                RunFields {
                    parent_run_id: Some(missing),
                    ..RunFields::default()
                },
            )
        })
        .collect();
    store(&db, scope, events).await;
    let near = at(5_000)
        .saturating_add(ROOT_WAIT_PERIOD)
        .saturating_add_micros(-1);
    let facts = db
        .storage
        .trace_facts(&scope, &[trace], near)
        .await
        .unwrap();
    let facts = facts[&trace];
    assert_eq!(facts.root_state, RootState::Awaiting);
    assert_eq!(facts.run_count, total);
    assert_eq!(facts.last_received_at, at(5_000));
    let far = at(5_000).saturating_add(ROOT_WAIT_PERIOD);
    let facts = db.storage.trace_facts(&scope, &[trace], far).await.unwrap();
    assert_eq!(facts[&trace].root_state, RootState::Absent);
    let too_many = vec![trace; orrery_storage::MAX_TRACE_LOOKUP + 1];
    assert!(
        db.storage
            .trace_facts(&scope, &too_many, far)
            .await
            .is_err()
    );
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_parent_is_remote_only_when_every_top_says_so() {
    let db = TestDb::new().await;
    let scope = scope();
    let flagged = |flags: u32| RunFields {
        attributes: Some(format!("{{\"flags\":{flags}}}")),
        ..RunFields::default()
    };
    let missing = RunId::new_v7();
    let remote = TraceId::from_uuid(Uuid::now_v7());
    let killed = TraceId::from_uuid(Uuid::now_v7());
    let bare = TraceId::from_uuid(Uuid::now_v7());
    let rooted = TraceId::from_uuid(Uuid::now_v7());
    let mut events = vec![
        span(
            scope,
            remote,
            RunId::new_v7(),
            Some(missing),
            1,
            flagged(0x301),
        ),
        span(
            scope,
            remote,
            RunId::new_v7(),
            Some(missing),
            2,
            flagged(0x300),
        ),
        // The known bit without the remote bit says the parent is local.
        span(
            scope,
            bare,
            RunId::new_v7(),
            Some(missing),
            3,
            flagged(0x100),
        ),
        span(
            scope,
            rooted,
            RunId::from_uuid(rooted.as_uuid()),
            None,
            4,
            flagged(0x300),
        ),
    ];
    // The field shape: 44 tops of a killed agent, one of them remote.
    for i in 0..44 {
        let flags = if i == 0 { 0x300 } else { 0x100 };
        events.push(span(
            scope,
            killed,
            RunId::new_v7(),
            Some(missing),
            5 + i,
            flagged(flags),
        ));
    }
    store(&db, scope, events).await;
    let items = summaries(&db, scope).await;
    let of = |trace: TraceId| items.iter().find(|t| t.trace_id == trace).unwrap();
    assert!(of(remote).remote_parent);
    assert!(!of(killed).remote_parent);
    assert!(!of(bare).remote_parent);
    assert!(!of(rooted).remote_parent);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_remote_parent_needs_both_flag_bits() {
    let db = TestDb::new().await;
    let scope = scope();
    let flagged = |flags: u32| RunFields {
        attributes: Some(format!("{{\"flags\":{flags}}}")),
        ..RunFields::default()
    };
    let (both, unknown) = (
        TraceId::from_uuid(Uuid::now_v7()),
        TraceId::from_uuid(Uuid::now_v7()),
    );
    let missing = RunId::new_v7();
    store(
        &db,
        scope,
        vec![
            span(
                scope,
                both,
                RunId::new_v7(),
                Some(missing),
                1,
                flagged(0x300),
            ),
            // The remote bit means nothing while the known bit is off.
            span(
                scope,
                unknown,
                RunId::new_v7(),
                Some(missing),
                2,
                flagged(0x200),
            ),
        ],
    )
    .await;
    let items = summaries(&db, scope).await;
    let of = |trace: TraceId| items.iter().find(|t| t.trace_id == trace).unwrap();
    assert!(of(both).remote_parent);
    assert!(!of(unknown).remote_parent);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_rootless_traces_facts_cover_every_run() {
    let db = TestDb::new().await;
    let scope = scope();
    let trace = TraceId::from_uuid(Uuid::now_v7());
    let (head, retried) = (RunId::new_v7(), RunId::new_v7());
    let model = |nanos: i64, first_token: i64| RunFields {
        first_token_time: Some(at(first_token)),
        cost: CostUsage {
            total_cost: Some(Usd::from_nanos(nanos)),
            ..CostUsage::default()
        },
        ..llm(4)
    };
    let failed = || RunFields {
        error: Some(Payload::inline("\"boom\"")),
        ..RunFields::default()
    };
    let later = event(
        identity(scope, trace, retried, at(12)),
        EventKind::Update,
        2,
        at(30),
        RunFields {
            outputs: Some(Payload::inline("1")),
            ..RunFields::default()
        },
    );
    store(
        &db,
        scope,
        vec![
            span(scope, trace, head, Some(RunId::new_v7()), 10, model(5, 15)),
            span(scope, trace, RunId::new_v7(), Some(head), 11, model(7, 12)),
            // An error stays an error run under a later event without one.
            span(scope, trace, retried, Some(head), 12, failed()),
            later,
            span(scope, trace, RunId::new_v7(), Some(head), 13, failed()),
        ],
    )
    .await;
    let items = summaries(&db, scope).await;
    assert_eq!(items.len(), 1);
    let summary = &items[0];
    assert_eq!(summary.run_count, 4);
    assert_eq!(summary.error_run_count, 2);
    assert_eq!(summary.first_token_time, Some(at(12)));
    assert_eq!(summary.total_tokens, Some(8));
    assert_eq!(summary.total_cost, Some(Usd::from_nanos(12)));
    let query = StatsQuery {
        from: at(0),
        to: at(120),
        interval: StatsInterval::OneMinute,
        root_only: true,
    };
    let counts = db
        .storage
        .project_rootless_counts(&scope, project(), &query)
        .await
        .unwrap();
    assert_eq!(counts.totals.rootless_trace_count, 1);
    assert_eq!(counts.totals.rootless_error_trace_count, 1);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_rooted_trace_reads_its_thread_from_its_root() {
    let db = TestDb::new().await;
    let scope = scope();
    let (silent, named) = (
        TraceId::from_uuid(Uuid::now_v7()),
        TraceId::from_uuid(Uuid::now_v7()),
    );
    let in_thread = |thread: &str| RunFields {
        thread_id: Some(thread.to_owned()),
        ..RunFields::default()
    };
    let (silent_root, named_root) = (
        RunId::from_uuid(silent.as_uuid()),
        RunId::from_uuid(named.as_uuid()),
    );
    store(
        &db,
        scope,
        vec![
            span(scope, silent, silent_root, None, 10, RunFields::default()),
            span(
                scope,
                silent,
                RunId::new_v7(),
                Some(silent_root),
                11,
                in_thread("child"),
            ),
            span(scope, named, named_root, None, 20, in_thread("root")),
            // Started before its root, so the first run with an id.
            span(
                scope,
                named,
                RunId::new_v7(),
                Some(named_root),
                19,
                in_thread("child"),
            ),
        ],
    )
    .await;
    let items = summaries(&db, scope).await;
    let of = |trace: TraceId| items.iter().find(|t| t.trace_id == trace).unwrap();
    assert_eq!(of(silent).thread_id, None);
    assert_eq!(of(named).thread_id.as_deref(), Some("root"));
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_trace_summary_holds_the_feedback_of_its_head() {
    let db = TestDb::new().await;
    let scope = scope();
    let trace = TraceId::from_uuid(Uuid::now_v7());
    let (head, child) = (RunId::new_v7(), RunId::new_v7());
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
                RunFields::default(),
            ),
            span(scope, trace, child, Some(head), 11, RunFields::default()),
        ],
    )
    .await;
    let scored = |run: RunId, key: &str| {
        let mut feedback = NewFeedback::new(FeedbackId::new_v7(), key);
        feedback.run_id = Some(run);
        feedback.score = Some(Score::Bool(true));
        feedback
    };
    db.storage
        .create_feedback(
            &scope,
            vec![scored(head, "on head"), scored(child, "on child")],
        )
        .await
        .unwrap();
    let items = summaries(&db, scope).await;
    let keys: Vec<&str> = items[0].feedback_stats.keys().map(String::as_str).collect();
    assert_eq!(keys, ["on head"]);
    assert_eq!(items[0].feedback_stats["on head"].n, 1);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_filter_or_search_matches_a_trace_through_any_of_its_runs() {
    let db = TestDb::new().await;
    let scope = scope();
    let missing = RunId::new_v7();
    let failed = TraceId::from_uuid(Uuid::now_v7());
    let (head, failing) = (RunId::new_v7(), RunId::new_v7());
    let clean = TraceId::from_uuid(Uuid::now_v7());
    store(
        &db,
        scope,
        vec![
            span(scope, failed, head, Some(missing), 10, llm(7)),
            span(
                scope,
                failed,
                failing,
                Some(head),
                11,
                RunFields {
                    error: Some(Payload::inline("\"needle\"")),
                    ..RunFields::default()
                },
            ),
            span(
                scope,
                clean,
                RunId::new_v7(),
                Some(missing),
                20,
                RunFields::default(),
            ),
        ],
    )
    .await;
    let run = |filter: serde_json::Value, search: Option<&str>| {
        let storage = &db.storage;
        let search = search.map(str::to_owned);
        async move {
            let filter: Option<RunFilter> = serde_json::from_value(filter).unwrap();
            let query = TraceQuery {
                filter,
                search,
                ..TraceQuery::new(vec![project()], window())
            };
            let page = storage
                .query_traces(&scope, &query, at(2_000))
                .await
                .unwrap();
            page.items
                .into_iter()
                .map(|t| t.trace_id)
                .collect::<Vec<_>>()
        }
    };
    // A masked error is found, and the row's outcome stays unknown.
    let error = serde_json::json!({"op": "eq", "field": "status", "value": "error"});
    assert_eq!(run(error, None).await, vec![failed]);
    assert_eq!(
        run(serde_json::Value::Null, Some("needle")).await,
        vec![failed]
    );
    // A usage filter compares a run's rollup, as a runs query does.
    let usage = serde_json::json!({"op": "gte", "field": "total_tokens", "value": 7});
    assert_eq!(run(usage, None).await, vec![failed]);
    let none = serde_json::json!({"op": "gt", "field": "total_tokens", "value": 7});
    assert_eq!(run(none, None).await, Vec::new());
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn root_states_filter_and_pages_walk_every_trace_once() {
    let db = TestDb::new().await;
    let scope = scope();
    let missing = RunId::new_v7();
    let mut events = Vec::new();
    let mut expected = Vec::new();
    for i in 0..7_i64 {
        let trace = TraceId::from_uuid(Uuid::now_v7());
        let (run, parent) = if i % 2 == 0 {
            (RunId::from_uuid(trace.as_uuid()), None)
        } else {
            (RunId::new_v7(), Some(missing))
        };
        // Every run but the last starts with its neighbour's.
        events.push(span(
            scope,
            trace,
            run,
            parent,
            10 + i / 2,
            RunFields::default(),
        ));
        expected.push(trace);
    }
    store(&db, scope, events).await;
    for direction in [SortDirection::Asc, SortDirection::Desc] {
        let mut seen = Vec::new();
        let mut cursor = None;
        let mut pages = 0;
        loop {
            let query = TraceQuery {
                sort: TraceSort {
                    direction,
                    ..TraceSort::default()
                },
                limit: 2,
                cursor: cursor.take(),
                ..TraceQuery::new(vec![project()], window())
            };
            let page = db
                .storage
                .query_traces(&scope, &query, at(2_000))
                .await
                .unwrap();
            seen.extend(
                page.items
                    .iter()
                    .map(|t| (t.start_time, t.head_run_id, t.trace_id)),
            );
            pages += 1;
            match page.next_cursor {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        assert_eq!(pages, 4);
        let mut sorted = seen.clone();
        sorted.sort();
        if direction == SortDirection::Desc {
            sorted.reverse();
        }
        assert_eq!(seen, sorted);
        let mut traces: Vec<_> = seen.iter().map(|t| t.2).collect();
        traces.sort();
        let mut all = expected.clone();
        all.sort();
        assert_eq!(traces, all);
    }
    // A cursor belongs to its direction.
    let asc = TraceQuery {
        sort: TraceSort {
            direction: SortDirection::Asc,
            ..TraceSort::default()
        },
        limit: 1,
        ..TraceQuery::new(vec![project()], window())
    };
    let first = db
        .storage
        .query_traces(&scope, &asc, at(2_000))
        .await
        .unwrap();
    let desc = TraceQuery {
        cursor: first.next_cursor,
        ..TraceQuery::new(vec![project()], window())
    };
    assert!(
        db.storage
            .query_traces(&scope, &desc, at(2_000))
            .await
            .is_err()
    );

    let states = |root_state: Vec<RootState>, now: Timestamp| {
        let storage = &db.storage;
        async move {
            let query = TraceQuery {
                root_state,
                ..TraceQuery::new(vec![project()], window())
            };
            storage
                .query_traces(&scope, &query, now)
                .await
                .unwrap()
                .items
                .len()
        }
    };
    let soon = at(100);
    let late = at(100).saturating_add(ROOT_WAIT_PERIOD);
    assert_eq!(states(vec![RootState::Present], soon).await, 4);
    assert_eq!(states(vec![RootState::Awaiting], soon).await, 3);
    assert_eq!(states(vec![RootState::Absent], soon).await, 0);
    assert_eq!(states(vec![RootState::Absent], late).await, 3);
    assert_eq!(
        states(vec![RootState::Awaiting, RootState::Absent], late).await,
        3
    );
    assert_eq!(states(Vec::new(), late).await, 7);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_late_child_does_not_hide_a_newer_head() {
    // A trace with a late child sorts first by its bound, yet its head is
    // old: the scan must read on and not stop at the first full page.
    let db = TestDb::new().await;
    let scope = scope();
    let long = TraceId::from_uuid(Uuid::now_v7());
    let long_root = RunId::from_uuid(long.as_uuid());
    let newest = TraceId::from_uuid(Uuid::now_v7());
    store(
        &db,
        scope,
        vec![
            span(scope, long, long_root, None, 1, RunFields::default()),
            span(
                scope,
                long,
                RunId::new_v7(),
                Some(long_root),
                900,
                RunFields::default(),
            ),
            span(
                scope,
                newest,
                RunId::from_uuid(newest.as_uuid()),
                None,
                500,
                RunFields::default(),
            ),
        ],
    )
    .await;
    let query = TraceQuery {
        limit: 1,
        ..TraceQuery::new(vec![project()], window())
    };
    let page = db
        .storage
        .query_traces(&scope, &query, at(2_000))
        .await
        .unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].trace_id, newest);
    let next = TraceQuery {
        cursor: page.next_cursor,
        ..query
    };
    let page = db
        .storage
        .query_traces(&scope, &next, at(2_000))
        .await
        .unwrap();
    assert_eq!(page.items[0].trace_id, long);
    assert_eq!(page.next_cursor, None);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn heads_tied_at_the_edge_of_a_read_reach_the_page() {
    // 65 traces of one start, read 64 at a time. The first read fills the
    // page, and the trace it leaves out holds the head that leads it: each
    // direction leaves out the other end of the ids.
    let db = TestDb::new().await;
    let scope = scope();
    let id = |n: u128| Uuid::from_u128(0x0190_f3a0_0000_7000_8000_0000_0000_0000 + n);
    let mut events = Vec::new();
    for i in 1..=65 {
        let (trace, run) = (TraceId::from_uuid(id(i)), RunId::from_uuid(id(1_000 - i)));
        events.push(span(scope, trace, run, None, 10, RunFields::default()));
    }
    store(&db, scope, events).await;
    for (direction, first) in [(SortDirection::Asc, 65), (SortDirection::Desc, 1)] {
        let query = TraceQuery {
            limit: 1,
            sort: TraceSort {
                direction,
                ..TraceSort::default()
            },
            ..TraceQuery::new(vec![project()], window())
        };
        let page = db
            .storage
            .query_traces(&scope, &query, at(2_000))
            .await
            .unwrap();
        assert_eq!(
            page.items[0].trace_id,
            TraceId::from_uuid(id(first)),
            "{direction:?}"
        );
    }
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_new_head_with_an_old_child_leads_the_page() {
    // Newest first, a trace is bounded by its latest run in scope. Its
    // earliest run would put this one behind 70 others and past the stop.
    let db = TestDb::new().await;
    let scope = scope();
    let mut events = Vec::new();
    for i in 0..70 {
        let trace = TraceId::from_uuid(Uuid::now_v7());
        let root = RunId::from_uuid(trace.as_uuid());
        events.push(span(
            scope,
            trace,
            root,
            None,
            100 + i,
            RunFields::default(),
        ));
    }
    let newest = TraceId::from_uuid(Uuid::now_v7());
    let root = RunId::from_uuid(newest.as_uuid());
    events.push(span(scope, newest, root, None, 500, RunFields::default()));
    events.push(span(
        scope,
        newest,
        RunId::new_v7(),
        Some(root),
        1,
        RunFields::default(),
    ));
    store(&db, scope, events).await;
    let query = TraceQuery {
        limit: 1,
        ..TraceQuery::new(vec![project()], window())
    };
    let page = db
        .storage
        .query_traces(&scope, &query, at(2_000))
        .await
        .unwrap();
    assert_eq!(page.items[0].trace_id, newest);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_scan_reads_on_past_a_window_of_traces_headed_elsewhere() {
    // More candidates than the first window lists sort before the one
    // trace of the page, and every one of them is headed before the range.
    let db = TestDb::new().await;
    let scope = scope();
    let mut events = Vec::new();
    for i in 0..1_100 {
        let trace = TraceId::from_uuid(Uuid::now_v7());
        let root = RunId::from_uuid(trace.as_uuid());
        events.push(span(scope, trace, root, None, -10, RunFields::default()));
        events.push(span(
            scope,
            trace,
            RunId::new_v7(),
            Some(root),
            200 + i % 100,
            RunFields::default(),
        ));
    }
    let wanted = TraceId::from_uuid(Uuid::now_v7());
    let root = RunId::from_uuid(wanted.as_uuid());
    events.push(span(scope, wanted, root, None, 100, RunFields::default()));
    store(&db, scope, events).await;
    let query = TraceQuery::new(vec![project()], window());
    let page = db
        .storage
        .query_traces(&scope, &query, at(2_000))
        .await
        .unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].trace_id, wanted);
    assert_eq!(page.next_cursor, None);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn summed_llm_rows_equal_the_trace_total_and_each_run_keeps_its_tokens() {
    // The field case: two llm runs of 17,494 and 17,591 tokens under a
    // missing parent. No row shows the trace's total on top of its own.
    let db = TestDb::new().await;
    let scope = scope();
    let trace = TraceId::from_uuid(Uuid::now_v7());
    let (root, first, second) = (
        RunId::from_uuid(trace.as_uuid()),
        RunId::new_v7(),
        RunId::new_v7(),
    );
    store(
        &db,
        scope,
        vec![
            span(scope, trace, first, Some(root), 10, llm(17_494)),
            span(scope, trace, second, Some(root), 11, llm(17_591)),
        ],
    )
    .await;
    let llm_rows = || {
        let storage = &db.storage;
        async move {
            let filter = serde_json::json!({"op": "eq", "field": "run_type", "value": "llm"});
            let query = RunQuery {
                filter: Some(serde_json::from_value(filter).unwrap()),
                ..RunQuery::new(vec![project()], window())
            };
            let mut rows: Vec<_> = storage
                .query_runs(&scope, &query)
                .await
                .unwrap()
                .items
                .into_iter()
                .map(|run| (run.id, run.tokens.total_tokens))
                .collect();
            rows.sort();
            rows
        }
    };
    let before = llm_rows().await;
    let sum: u64 = before.iter().filter_map(|(_, tokens)| *tokens).sum();
    let items = summaries(&db, scope).await;
    assert_eq!(items[0].total_tokens, Some(sum));
    assert_eq!(sum, 35_085);

    store(
        &db,
        scope,
        vec![span(scope, trace, root, None, 5, RunFields::default())],
    )
    .await;
    assert_eq!(llm_rows().await, before);
    assert_eq!(summaries(&db, scope).await[0].total_tokens, Some(35_085));
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn rootless_counts_go_by_the_head_and_leave_stats_alone() {
    let db = TestDb::new().await;
    let scope = scope();
    let missing = RunId::new_v7();
    let (killed, failed, rooted) = (
        TraceId::from_uuid(Uuid::now_v7()),
        TraceId::from_uuid(Uuid::now_v7()),
        TraceId::from_uuid(Uuid::now_v7()),
    );
    let failed_head = RunId::new_v7();
    let elsewhere = TraceId::from_uuid(Uuid::now_v7());
    store(
        &db,
        scope,
        vec![
            span(scope, killed, RunId::new_v7(), Some(missing), 10, llm(4)),
            span(
                scope,
                failed,
                failed_head,
                Some(missing),
                70,
                RunFields::default(),
            ),
            span(
                scope,
                failed,
                RunId::new_v7(),
                Some(failed_head),
                71,
                RunFields {
                    error: Some(Payload::inline("\"boom\"")),
                    ..RunFields::default()
                },
            ),
            span(
                scope,
                rooted,
                RunId::from_uuid(rooted.as_uuid()),
                None,
                20,
                RunFields::default(),
            ),
            // A rootless trace headed elsewhere is counted there, not here.
            in_project(
                span(
                    scope,
                    elsewhere,
                    RunId::new_v7(),
                    Some(missing),
                    15,
                    RunFields::default(),
                ),
                other_project(),
            ),
            span(
                scope,
                elsewhere,
                RunId::new_v7(),
                Some(RunId::new_v7()),
                16,
                RunFields::default(),
            ),
        ],
    )
    .await;
    let query = StatsQuery {
        from: at(0),
        to: at(120),
        interval: StatsInterval::OneMinute,
        root_only: true,
    };
    let stats = db
        .storage
        .project_stats(&scope, project(), &query)
        .await
        .unwrap();
    assert_eq!(stats.totals.run_count, 1);
    assert_eq!(stats.totals.error_count, 0);
    assert_eq!(stats.totals.total_tokens, 4);
    let counts = db
        .storage
        .project_rootless_counts(&scope, project(), &query)
        .await
        .unwrap();
    assert_eq!(counts.totals.rootless_trace_count, 2);
    assert_eq!(counts.totals.rootless_error_trace_count, 1);
    let first = counts.buckets[&query.interval.bucket_start(at(10))];
    assert_eq!(first.rootless_trace_count, 1);
    assert_eq!(first.rootless_error_trace_count, 0);
    let second = counts.buckets[&query.interval.bucket_start(at(70))];
    assert_eq!(second.rootless_trace_count, 1);
    assert_eq!(second.rootless_error_trace_count, 1);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn rootless_counts_leave_out_a_head_before_their_range() {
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
                RunFields::default(),
            ),
            span(
                scope,
                trace,
                RunId::new_v7(),
                Some(head),
                50,
                RunFields::default(),
            ),
        ],
    )
    .await;
    let counts = |from: i64| {
        let storage = &db.storage;
        async move {
            let query = StatsQuery {
                from: at(from),
                to: at(120),
                interval: StatsInterval::OneMinute,
                root_only: true,
            };
            storage
                .project_rootless_counts(&scope, project(), &query)
                .await
                .unwrap()
        }
    };
    let late = counts(40).await;
    assert_eq!(late.totals.rootless_trace_count, 0);
    assert!(late.buckets.is_empty());
    assert_eq!(counts(0).await.totals.rootless_trace_count, 1);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_default_rule_skips_a_head_and_an_explicit_filter_reaches_it() {
    // A head's fields are a child's: a judge would score the wrong input
    // and output, so a rule without a filter stays on root runs.
    let db = TestDb::new().await;
    let scope = scope();
    let trace = TraceId::from_uuid(Uuid::now_v7());
    let head = RunId::new_v7();
    store(
        &db,
        scope,
        vec![span(
            scope,
            trace,
            head,
            Some(RunId::new_v7()),
            10,
            RunFields::default(),
        )],
    )
    .await;
    let changed = |filter: Option<RunFilter>| {
        let storage = &db.storage;
        async move {
            let query = ChangedRunsQuery {
                filter: Some(scan_filter(filter.as_ref())),
                ..ChangedRunsQuery::new(project(), at(-1), 10)
            };
            let runs = storage.changed_runs(&scope, &query).await.unwrap();
            runs.into_iter().map(|run| run.id).collect::<Vec<_>>()
        }
    };
    assert_eq!(changed(None).await, Vec::new());
    let explicit = serde_json::json!({"op": "eq", "field": "run_type", "value": "chain"});
    let explicit = serde_json::from_value(explicit).unwrap();
    assert_eq!(changed(Some(explicit)).await, vec![head]);
    db.drop().await;
}
