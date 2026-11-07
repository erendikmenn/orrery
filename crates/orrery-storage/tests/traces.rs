//! Trace loads against the real ClickHouse from
//! `deploy/docker-compose.yml` (`just test-integration`).

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

mod common;

use common::{TestDb, at, event, identity, scope};
use orrery_core::dotted_order::DottedOrder;
use orrery_core::ids::{OtelSpanId, OtelTraceId, RunId, TraceId, WorkspaceId, WorkspaceScope};
use orrery_core::run::{EventKind, EventSource, RunEvent, RunFields, RunStatus, RunType};
use orrery_core::time::Timestamp;
use orrery_core::usage::{TokenUsage, Usd};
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
        cost: orrery_core::usage::CostUsage {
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
