//! B-2 query exclusions with independently specified result sets.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

mod common;

use std::collections::{BTreeMap, BTreeSet};

use common::{TestDb, at, event, identity, project, root, scope};
use orrery_core::filter::{CompareOp, FilterValue, RunField, RunFilter};
use orrery_core::ids::{RunId, WorkspaceScope};
use orrery_core::query::{RunQuery, RunSort, SortDirection, SortField, TimeRange};
use orrery_core::run::{EventKind, Payload, RunFields};
use orrery_core::usage::{CostUsage, TokenUsage, Usd};
use orrery_storage::{Storage as _, WriteBatch};

fn query() -> RunQuery {
    RunQuery::new(
        vec![project()],
        TimeRange {
            from: at(0),
            to: at(10),
        },
    )
}

fn compare(op: CompareOp, field: RunField, value: FilterValue) -> RunFilter {
    RunFilter::Compare { op, field, value }
}

async fn ids(db: &TestDb, scope: &WorkspaceScope, query: &RunQuery) -> BTreeSet<RunId> {
    db.storage
        .query_runs(scope, query)
        .await
        .unwrap()
        .items
        .into_iter()
        .map(|r| r.id)
        .collect()
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_null_comparisons_exclude_missing_values_except_neq() {
    let db = TestDb::new().await;
    let scope = scope();
    let (trace, missing) = root();
    let named = RunId::new_v7();
    db.storage
        .write(WriteBatch::of_events(
            scope,
            vec![
                event(
                    identity(scope, trace, missing, at(1)),
                    EventKind::Start,
                    1,
                    at(1),
                    RunFields::default(),
                ),
                event(
                    identity(scope, trace, named, at(2)),
                    EventKind::Start,
                    2,
                    at(2),
                    RunFields {
                        name: Some("known".into()),
                        ..RunFields::default()
                    },
                ),
            ],
        ))
        .await
        .unwrap();
    for (op, expected) in [
        (CompareOp::Eq, BTreeSet::from([named])),
        (CompareOp::Neq, BTreeSet::from([missing])),
        (CompareOp::Gt, BTreeSet::new()),
        (CompareOp::Gte, BTreeSet::from([named])),
        (CompareOp::Lt, BTreeSet::new()),
        (CompareOp::Lte, BTreeSet::from([named])),
    ] {
        let mut q = query();
        q.filter = Some(compare(
            op,
            RunField::Name,
            FilterValue::Text("known".into()),
        ));
        assert_eq!(ids(&db, &scope, &q).await, expected);
    }
    let mut q = query();
    q.filter = Some(RunFilter::Not(Box::new(compare(
        CompareOp::Eq,
        RunField::Name,
        FilterValue::Text("known".into()),
    ))));
    assert_eq!(ids(&db, &scope, &q).await, BTreeSet::from([missing]));
    for (is_null, expected) in [(true, missing), (false, named)] {
        q.filter = Some(RunFilter::IsNull {
            field: RunField::Name,
            is_null,
        });
        assert_eq!(ids(&db, &scope, &q).await, BTreeSet::from([expected]));
    }
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_root_metadata_and_preview_queries_do_not_leak_other_values() {
    let db = TestDb::new().await;
    let scope = scope();
    let (trace, parent) = root();
    let child = RunId::new_v7();
    let payload = format!("{}suffix-must-not-appear", "é".repeat(2048));
    db.storage
        .write(WriteBatch::of_events(
            scope,
            vec![
                event(
                    identity(scope, trace, parent, at(1)),
                    EventKind::Start,
                    1,
                    at(1),
                    RunFields {
                        inputs: Some(Payload::inline(&payload)),
                        metadata: Some(BTreeMap::from([("nested.key".into(), "exact".into())])),
                        ..RunFields::default()
                    },
                ),
                event(
                    identity(scope, trace, child, at(2)),
                    EventKind::Start,
                    2,
                    at(2),
                    RunFields {
                        parent_run_id: Some(parent),
                        metadata: Some(BTreeMap::from([("nested.key".into(), "different".into())])),
                        ..RunFields::default()
                    },
                ),
            ],
        ))
        .await
        .unwrap();
    let mut q = query();
    q.root_only = true;
    assert_eq!(ids(&db, &scope, &q).await, BTreeSet::from([parent]));
    let page = db.storage.query_runs(&scope, &q).await.unwrap();
    let preview = page.items[0].inputs_preview.as_ref().unwrap();
    assert_eq!(preview, &"é".repeat(2048));
    assert!(!preview.contains("suffix"));
    assert_eq!(
        db.storage
            .get_run(&scope, parent, None)
            .await
            .unwrap()
            .unwrap()
            .inputs
            .unwrap()
            .text,
        payload
    );
    q.root_only = false;
    for (key, value, expected) in [
        ("nested.key", None, BTreeSet::from([parent, child])),
        ("nested.key", Some("exact"), BTreeSet::from([parent])),
        ("nested.key", Some("exa"), BTreeSet::new()),
        ("nested", None, BTreeSet::new()),
        ("absent", None, BTreeSet::new()),
    ] {
        q.filter = Some(RunFilter::Metadata {
            key: key.into(),
            value: value.map(str::to_owned),
        });
        assert_eq!(ids(&db, &scope, &q).await, expected);
    }
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_rollup_filters_ignore_repeated_chain_usage_and_keep_own_details() {
    let db = TestDb::new().await;
    let scope = scope();
    let (trace, parent) = root();
    let child = RunId::new_v7();
    let (other_trace, other) = root();
    let own_details =
        r#"{"input_token_details":{"cache_read":991},"input_cost_details":{"cache_read":9}}"#;
    let events = [
        (trace, parent, None, "chain", 999, Some(own_details), None),
        (
            trace,
            child,
            Some(parent),
            "llm",
            7,
            Some(r#"{"input_token_details":{"cache_read":3}}"#),
            Some(at(2)),
        ),
        (other_trace, other, None, "llm", 8, None, None),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, (trace, id, parent, kind, total, details, first))| {
        event(
            identity(scope, trace, id, at(1)),
            EventKind::Start,
            u64::try_from(i + 1).unwrap(),
            at(1),
            RunFields {
                run_type: Some(kind.into()),
                parent_run_id: parent,
                first_token_time: first,
                usage_details: details.map(str::to_owned),
                tokens: TokenUsage {
                    total_tokens: Some(total),
                    ..TokenUsage::default()
                },
                cost: CostUsage {
                    total_cost: Some(Usd::from_nanos(i64::try_from(total).unwrap() * 1_000_000)),
                    ..CostUsage::default()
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
    let detail = db
        .storage
        .get_run(&scope, parent, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(detail.summary.tokens.total_tokens, Some(7));
    assert_eq!(
        detail.summary.cost.total_cost,
        Some(Usd::from_nanos(7_000_000))
    );
    assert_eq!(detail.usage_details.as_deref(), Some(own_details));
    assert_eq!(detail.summary.first_token_time, None);
    let child_detail = db
        .storage
        .get_run(&scope, child, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(child_detail.summary.first_token_time, Some(at(2)));
    assert_ne!(detail.usage_details, child_detail.usage_details);
    let mut q = query();
    q.root_only = true;
    for (field, boundary) in [(RunField::TotalTokens, 7.0), (RunField::TotalCost, 0.007)] {
        q.filter = Some(compare(CompareOp::Gt, field, FilterValue::Number(boundary)));
        assert_eq!(ids(&db, &scope, &q).await, BTreeSet::from([other]));
    }
    q.filter = None;
    for field in [SortField::TotalTokens, SortField::TotalCost] {
        q.sort = RunSort {
            field,
            direction: SortDirection::Desc,
        };
        let page = db.storage.query_runs(&scope, &q).await.unwrap();
        assert_eq!(
            page.items.iter().map(|r| r.id).collect::<Vec<_>>(),
            [other, parent]
        );
    }
    db.drop().await;
}
