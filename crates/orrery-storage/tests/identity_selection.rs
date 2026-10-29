//! O4: identity choice agrees across detail, trees, batch reads and rollups.
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::too_many_lines)]
mod common;
use common::{TestDb, at, event, identity, scope};
use orrery_core::{
    ids::{ProjectId, RunId, TraceId},
    query::{RunQuery, TimeRange},
    run::{EventKind, RunFields, RunType},
    usage::TokenUsage,
};
use orrery_storage::{RunKey, Storage, WriteBatch};
use uuid::Uuid;

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn identity_ties_and_rollups_agree_before_and_after_storage_merges() {
    let db = TestDb::new().await;
    let scope = scope();
    let trace = TraceId::from_uuid(Uuid::from_u128(1));
    let other_trace = TraceId::from_uuid(Uuid::from_u128(2));
    let root = RunId::new_v7();
    let model = RunId::new_v7();
    let root_identity = identity(scope, trace, root, at(0));
    let mut winner = identity(scope, trace, model, at(20));
    winner.project_id = ProjectId::from_uuid(Uuid::from_u128(1));
    let mut losing = winner;
    losing.project_id = ProjectId::from_uuid(Uuid::from_u128(2));
    losing.start_time = at(10);
    let mut update_only = winner;
    update_only.project_id = ProjectId::from_uuid(Uuid::nil());
    let mut another_trace = winner;
    another_trace.trace_id = other_trace;
    let mut events = vec![event(
        root_identity,
        EventKind::Start,
        1,
        at(100),
        RunFields {
            run_type: Some(RunType::chain()),
            ..RunFields::default()
        },
    )];
    for (id, kind, received, tokens, name) in [
        (losing, EventKind::Start, at(100), 50, "loser"),
        (winner, EventKind::Start, at(100), 3, "winner"),
        (update_only, EventKind::Update, at(200), 90, "late-update"),
        (another_trace, EventKind::Start, at(100), 100, "other-trace"),
    ] {
        events.push(event(
            id,
            kind,
            2,
            received,
            RunFields {
                name: Some(name.into()),
                run_type: Some(RunType::from("llm")),
                parent_run_id: Some(root),
                tokens: TokenUsage {
                    total_tokens: Some(tokens),
                    ..TokenUsage::default()
                },
                ..RunFields::default()
            },
        ));
    }
    for row in events.into_iter().rev() {
        db.storage
            .write(WriteBatch::of_events(scope, vec![row]))
            .await
            .unwrap();
    }
    for optimized in [false, true] {
        if optimized {
            for table in ["run_events", "runs"] {
                db.raw
                    .query_raw(&format!("OPTIMIZE TABLE {table} FINAL"))
                    .execute()
                    .await
                    .unwrap();
            }
        }
        for hint in [None, Some(trace)] {
            let detail = db
                .storage
                .get_run(&scope, model, hint)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(detail.summary.name.as_deref(), Some("winner"));
            assert_eq!(detail.summary.project_id, winner.project_id);
            assert_eq!(detail.summary.tokens.total_tokens, Some(3));
        }
        assert_eq!(
            db.storage
                .get_run(&scope, model, Some(other_trace))
                .await
                .unwrap()
                .unwrap()
                .summary
                .name
                .as_deref(),
            Some("other-trace")
        );
        let batch = db
            .storage
            .get_runs(
                &scope,
                &[RunKey {
                    trace_id: trace,
                    run_id: model,
                }],
            )
            .await
            .unwrap();
        assert_eq!(batch[0].summary.name.as_deref(), Some("winner"));
        assert_eq!(batch[0].summary.tokens.total_tokens, Some(3));
        let tree = db.storage.get_trace(&scope, trace).await.unwrap().unwrap();
        assert_eq!(tree.run_count, 2);
        assert_eq!(tree.total_tokens, Some(3));
        assert_eq!(tree.runs[0].total_tokens, Some(3));
        assert_eq!(tree.runs[1].name.as_deref(), Some("winner"));
        assert!(tree.runs[1].identity_conflict);
        assert_eq!(
            db.storage.get_traces(&scope, &[trace]).await.unwrap(),
            vec![tree]
        );
        let mut query = RunQuery::new(
            vec![root_identity.project_id],
            TimeRange {
                from: at(-1),
                to: at(300),
            },
        );
        query.root_only = true;
        let page = db.storage.query_runs(&scope, &query).await.unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].tokens.total_tokens, Some(3));
        let identities = db.storage.run_identities(&scope, &[model]).await.unwrap();
        assert_eq!(identities.len(), 4);
        assert_eq!(identities[0].identity, winner);
    }
    db.storage
        .write(WriteBatch::of_events(
            scope,
            vec![event(
                losing,
                EventKind::Update,
                3,
                at(300),
                RunFields {
                    name: Some("newest-started-identity".into()),
                    tokens: TokenUsage {
                        total_tokens: Some(11),
                        ..TokenUsage::default()
                    },
                    ..RunFields::default()
                },
            )],
        ))
        .await
        .unwrap();
    let newest = db
        .storage
        .get_run(&scope, model, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(newest.summary.project_id, losing.project_id);
    assert_eq!(newest.summary.tokens.total_tokens, Some(11));
    assert_eq!(
        db.storage
            .get_trace(&scope, trace)
            .await
            .unwrap()
            .unwrap()
            .total_tokens,
        Some(11)
    );
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn cycle_metadata_preserves_raw_edges_and_keeps_early_tails_attached() {
    let db = TestDb::new().await;
    let scope = scope();
    let trace = TraceId::new_v7();
    let a = RunId::new_v7();
    let b = RunId::new_v7();
    let tail = RunId::new_v7();
    let single = RunId::new_v7();
    for (run, parent, start) in [(tail, a, 0), (a, b, 20), (single, single, 30), (b, a, 10)] {
        db.storage
            .write(WriteBatch::of_events(
                scope,
                vec![event(
                    identity(scope, trace, run, at(start)),
                    EventKind::Start,
                    1,
                    at(100),
                    RunFields {
                        parent_run_id: Some(parent),
                        ..RunFields::default()
                    },
                )],
            ))
            .await
            .unwrap();
    }
    let tree = db.storage.get_trace(&scope, trace).await.unwrap().unwrap();
    assert_eq!(
        tree.runs
            .iter()
            .map(|r| (r.id, r.depth, r.cycle))
            .collect::<Vec<_>>(),
        [
            (b, 0, true),
            (a, 1, true),
            (tail, 2, false),
            (single, 0, true)
        ]
    );
    assert_eq!(tree.runs[0].parent_run_id, Some(a));
    assert_eq!(tree.runs[0].rendered_parent_run_id, None);
    assert_eq!(tree.runs[2].rendered_parent_run_id, Some(a));
    assert_eq!(tree.runs[3].parent_run_id, Some(single));
    assert_eq!(tree.runs[3].rendered_parent_run_id, None);
    assert_eq!(
        db.storage.get_traces(&scope, &[trace]).await.unwrap(),
        vec![tree]
    );
    db.drop().await;
}
