//! Trace loads against the real ClickHouse from
//! `deploy/docker-compose.yml` (`just test-integration`).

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
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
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

    // The parent arrives: no placeholder any more.
    db.storage
        .write(WriteBatch::of_events(scope, vec![otlp(parent, None, 0)]))
        .await
        .unwrap();
    let tree = db.storage.get_trace(&scope, trace).await.unwrap().unwrap();
    assert!(tree.runs.iter().all(|r| !r.placeholder));
    assert_eq!(tree.runs[0].id, parent);
    assert_eq!(tree.run_count, 3);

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
    db.drop().await;
}
