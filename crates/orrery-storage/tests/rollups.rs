//! Token and cost rollups of run reads, filters and sorts against the real
//! ClickHouse from `deploy/docker-compose.yml`, checked against the
//! reference rollup of `orrery-core` (`docs/contracts/langsmith-compat.md`
//! section 9.1).

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]
#![allow(clippy::too_many_lines)]

mod common;

use std::collections::HashMap;

use common::{TestDb, at, event, identity, project, scope};
use orrery_core::dotted_order::segment_text;
use orrery_core::filter::{CompareOp, FilterValue, RunField, RunFilter};
use orrery_core::ids::{RunId, TraceId, WorkspaceScope};
use orrery_core::query::{RunQuery, RunSort, SortDirection, SortField, TimeRange};
use orrery_core::rollup::{UsageNode, rollups};
use orrery_core::run::{EventKind, RunEvent, RunFields, RunType};
use orrery_core::usage::{CostUsage, TokenUsage, Usd};
use orrery_storage::{RunKey, Storage, WriteBatch};

/// One run of a test trace.
struct Spec {
    run: RunId,
    parent: Option<RunId>,
    dotted_order: Option<String>,
    run_type: &'static str,
    total: Option<u64>,
}

impl Spec {
    fn usage(&self) -> (TokenUsage, CostUsage) {
        let tokens = self
            .total
            .map_or_else(TokenUsage::default, |total| TokenUsage {
                prompt_tokens: Some(total - 1),
                completion_tokens: Some(1),
                total_tokens: Some(total),
            });
        let cost = CostUsage {
            total_cost: self
                .total
                .map(|t| Usd::from_nanos(i64::try_from(t).unwrap() * 1_000)),
            ..CostUsage::default()
        };
        (tokens, cost)
    }

    /// A start and an end event; the end carries the usage, and a second
    /// end with other usage is older, so it must lose.
    fn events(&self, scope: WorkspaceScope, trace: TraceId, start: i64) -> Vec<RunEvent> {
        let id = identity(scope, trace, self.run, at(start));
        let (tokens, cost) = self.usage();
        let end = at(start + 1);
        let older = at(start).saturating_add_micros(1);
        vec![
            event(
                id,
                EventKind::Start,
                1,
                at(start),
                RunFields {
                    run_type: Some(RunType::new(self.run_type)),
                    parent_run_id: self.parent,
                    dotted_order: self.dotted_order.clone(),
                    ..RunFields::default()
                },
            ),
            event(
                id,
                EventKind::End,
                2,
                older,
                RunFields {
                    end_time: Some(older),
                    tokens: TokenUsage {
                        total_tokens: Some(999_999),
                        ..TokenUsage::default()
                    },
                    ..RunFields::default()
                },
            ),
            event(
                id,
                EventKind::End,
                3,
                end,
                RunFields {
                    end_time: Some(end),
                    tokens,
                    cost,
                    ..RunFields::default()
                },
            ),
        ]
    }

    fn node(&self) -> UsageNode {
        let (tokens, cost) = self.usage();
        UsageNode {
            run_id: self.run,
            parent_run_id: self.parent,
            dotted_order: self.dotted_order.clone(),
            run_type: Some(self.run_type.to_owned()),
            tokens,
            cost,
        }
    }
}

/// A LangSmith-style trace (stored dotted orders; the middle run's own
/// events never arrive) and its specs.
fn langsmith_trace(start: i64, model_tokens: u64) -> (TraceId, Vec<Spec>) {
    let (trace, root) = common::root();
    let (missing, llm, tool, embedding) = (
        RunId::new_v7(),
        RunId::new_v7(),
        RunId::new_v7(),
        RunId::new_v7(),
    );
    let t = at(start);
    let root_order = segment_text(t, root);
    let missing_order = format!("{root_order}.{}", segment_text(t, missing));
    let specs = vec![
        Spec {
            run: root,
            parent: None,
            dotted_order: Some(root_order.clone()),
            run_type: "chain",
            total: None,
        },
        // Under a parent that is never stored: still under the root.
        Spec {
            run: llm,
            parent: Some(missing),
            dotted_order: Some(format!("{missing_order}.{}", segment_text(t, llm))),
            run_type: "llm",
            total: Some(model_tokens),
        },
        Spec {
            run: tool,
            parent: Some(root),
            dotted_order: Some(format!("{root_order}.{}", segment_text(t, tool))),
            run_type: "tool",
            // A tool repeating usage counts for nobody.
            total: Some(1_000),
        },
        Spec {
            run: embedding,
            parent: Some(tool),
            dotted_order: Some(format!(
                "{root_order}.{}.{}",
                segment_text(t, tool),
                segment_text(t, embedding)
            )),
            run_type: "embedding",
            total: Some(4),
        },
    ];
    (trace, specs)
}

/// An OTLP-style trace (parents only, no dotted orders), four levels deep.
fn otlp_trace() -> (TraceId, Vec<Spec>) {
    let (trace, root) = common::root();
    let (agent, step, chat, chat2, idle) = (
        RunId::new_v7(),
        RunId::new_v7(),
        RunId::new_v7(),
        RunId::new_v7(),
        RunId::new_v7(),
    );
    let spec = |run, parent, run_type, total| Spec {
        run,
        parent,
        dotted_order: None,
        run_type,
        total,
    };
    let specs = vec![
        spec(root, None, "chain", None),
        spec(agent, Some(root), "chain", Some(77)),
        spec(step, Some(agent), "chain", None),
        spec(chat, Some(step), "llm", Some(20)),
        spec(chat2, Some(agent), "llm", Some(9)),
        // No model run below: its usage is unknown, not 0.
        spec(idle, Some(root), "tool", None),
    ];
    (trace, specs)
}

fn compare(field: RunField, op: CompareOp, value: u64) -> RunFilter {
    RunFilter::Compare {
        op,
        field,
        #[allow(clippy::cast_precision_loss)]
        value: FilterValue::Number(value as f64),
    }
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn reads_filters_and_sorts_use_subtree_rollups() {
    let db = TestDb::new().await;
    let scope = scope();
    let (ls_trace, ls_specs) = langsmith_trace(0, 30);
    let (small_trace, small_specs) = langsmith_trace(10, 3);
    let (otel_trace, otel_specs) = otlp_trace();
    let mut events = Vec::new();
    for (trace, specs, start) in [
        (ls_trace, &ls_specs, 0),
        (small_trace, &small_specs, 10),
        (otel_trace, &otel_specs, 20),
    ] {
        for spec in specs {
            events.extend(spec.events(scope, trace, start));
        }
    }
    db.storage
        .write(WriteBatch::of_events(scope, events))
        .await
        .unwrap();
    // Another workspace's runs in the same trace never count.
    let intruder = common::scope();
    let mut foreign = Vec::new();
    for spec in &ls_specs {
        foreign.extend(spec.events(intruder, ls_trace, 0));
    }
    db.storage
        .write(WriteBatch::of_events(intruder, foreign))
        .await
        .unwrap();

    // Every run of every trace reads back as the reference computes.
    for (trace, specs) in [
        (ls_trace, &ls_specs),
        (small_trace, &small_specs),
        (otel_trace, &otel_specs),
    ] {
        let expected = rollups(&specs.iter().map(Spec::node).collect::<Vec<_>>());
        let keys: Vec<RunKey> = specs
            .iter()
            .map(|s| RunKey {
                trace_id: trace,
                run_id: s.run,
            })
            .collect();
        let details = db.storage.get_runs(&scope, &keys).await.unwrap();
        assert_eq!(details.len(), specs.len());
        for detail in &details {
            let want = expected[&detail.summary.id];
            assert_eq!(detail.summary.tokens, want.tokens, "{}", detail.summary.id);
            assert_eq!(detail.summary.cost, want.cost, "{}", detail.summary.id);
            let one = db
                .storage
                .get_run(&scope, detail.summary.id, None)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(one.summary.tokens, want.tokens);
        }
        // The tree's skeletons and totals agree.
        let tree = db.storage.get_trace(&scope, trace).await.unwrap().unwrap();
        for skeleton in tree.runs.iter().filter(|s| !s.placeholder) {
            assert_eq!(
                skeleton.total_tokens,
                expected[&skeleton.id].tokens.total_tokens
            );
        }
        let root = &tree.runs[0];
        assert_eq!(root.total_tokens, tree.total_tokens);
    }
    // Spot checks of the semantics.
    let ls = rollups(&ls_specs.iter().map(Spec::node).collect::<Vec<_>>());
    assert_eq!(ls[&ls_specs[0].run].tokens.total_tokens, Some(34));
    assert_eq!(ls[&ls_specs[2].run].tokens.total_tokens, Some(4));
    let otel = rollups(&otel_specs.iter().map(Spec::node).collect::<Vec<_>>());
    assert_eq!(otel[&otel_specs[0].run].tokens.total_tokens, Some(29));
    assert_eq!(otel[&otel_specs[1].run].tokens.total_tokens, Some(29));
    assert_eq!(otel[&otel_specs[2].run].tokens.total_tokens, Some(20));

    // Root filters compare trace totals; sorts order by rollups.
    let range = TimeRange {
        from: at(-60),
        to: at(3_600),
    };
    let mut query = RunQuery::new(vec![project()], range);
    query.root_only = true;
    query.filter = Some(compare(RunField::TotalTokens, CompareOp::Gt, 10));
    let page = db.storage.query_runs(&scope, &query).await.unwrap();
    let ids: Vec<RunId> = page.items.iter().map(|r| r.id).collect();
    assert_eq!(ids, vec![otel_specs[0].run, ls_specs[0].run]);
    assert_eq!(page.items[0].tokens.total_tokens, Some(29));

    // Every run sorted by total tokens, two per page.
    let mut query = RunQuery::new(vec![project()], range);
    query.sort = RunSort {
        field: SortField::TotalTokens,
        direction: SortDirection::Desc,
    };
    query.limit = 2;
    let mut seen = Vec::new();
    loop {
        let page = db.storage.query_runs(&scope, &query).await.unwrap();
        seen.extend(page.items.iter().map(|r| (r.id, r.tokens.total_tokens)));
        match page.next_cursor {
            Some(next) => query.cursor = Some(next),
            None => break,
        }
    }
    let mut expected: HashMap<RunId, Option<u64>> = HashMap::new();
    for (map, specs) in [
        (
            rollups(&ls_specs.iter().map(Spec::node).collect::<Vec<_>>()),
            &ls_specs,
        ),
        (
            rollups(&small_specs.iter().map(Spec::node).collect::<Vec<_>>()),
            &small_specs,
        ),
        (otel, &otel_specs),
    ] {
        for spec in specs {
            expected.insert(spec.run, map[&spec.run].tokens.total_tokens);
        }
    }
    assert_eq!(seen.len(), expected.len());
    for (id, tokens) in &seen {
        assert_eq!(expected[id], *tokens, "{id}");
    }
    let values: Vec<Option<u64>> = seen.iter().map(|(_, t)| *t).collect();
    let known: Vec<u64> = values.iter().flatten().copied().collect();
    assert!(known.windows(2).all(|w| w[0] >= w[1]), "{values:?}");
    // Runs without a value come last.
    let first_none = values.iter().position(Option::is_none).unwrap();
    assert!(values[first_none..].iter().all(Option::is_none));

    // A non-root run filtered by its subtree: the OTLP agent (29), not its
    // own 77.
    let mut query = RunQuery::new(vec![project()], range);
    query.filter = Some(RunFilter::And(vec![
        compare(RunField::TotalTokens, CompareOp::Eq, 29),
        RunFilter::Compare {
            op: CompareOp::Eq,
            field: RunField::IsRoot,
            value: FilterValue::Bool(false),
        },
    ]));
    let page = db.storage.query_runs(&scope, &query).await.unwrap();
    let ids: Vec<RunId> = page.items.iter().map(|r| r.id).collect();
    assert_eq!(ids, vec![otel_specs[1].run]);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_root_run_rolls_up_its_whole_trace_past_the_read_cap() {
    // More runs than a page's rollups read of one trace (50,000, by run
    // id), with the root's id the greatest, so the root itself is past the
    // cap: its rollup is still its whole trace's totals, as filters and
    // the trace tree have them.
    let db = TestDb::new().await;
    let scope = scope();
    let root = RunId::from_uuid(uuid::Uuid::max());
    let trace = TraceId::from_uuid(uuid::Uuid::now_v7());
    let children = 50_001_u64;
    let mut events = vec![event(
        identity(scope, trace, root, at(0)),
        EventKind::Start,
        1,
        at(0),
        RunFields {
            run_type: Some(RunType::new("chain")),
            ..RunFields::default()
        },
    )];
    let mut first_child = None;
    for i in 0..children {
        let child = RunId::new_v7();
        first_child.get_or_insert(child);
        events.push(event(
            identity(scope, trace, child, at(1)),
            EventKind::Start,
            i + 2,
            at(1),
            RunFields {
                run_type: Some(RunType::new("llm")),
                parent_run_id: Some(root),
                tokens: TokenUsage {
                    prompt_tokens: Some(1),
                    completion_tokens: Some(0),
                    total_tokens: Some(1),
                },
                ..RunFields::default()
            },
        ));
    }
    while !events.is_empty() {
        let rest = events.split_off(events.len().min(5_000));
        db.storage
            .write(WriteBatch::of_events(scope, events))
            .await
            .unwrap();
        events = rest;
    }
    let detail = db
        .storage
        .get_run(&scope, root, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(detail.summary.tokens.total_tokens, Some(children));
    let tree = db.storage.get_trace(&scope, trace).await.unwrap().unwrap();
    assert_eq!(tree.total_tokens, Some(children));
    let root_skeleton = tree.runs.iter().find(|r| r.id == root).unwrap();
    assert_eq!(root_skeleton.total_tokens, Some(children));
    let child = db
        .storage
        .get_run(&scope, first_child.unwrap(), None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(child.summary.tokens.total_tokens, Some(1));
    db.drop().await;
}
