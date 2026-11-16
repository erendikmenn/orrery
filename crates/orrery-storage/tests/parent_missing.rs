//! K6 (ADR 0041): a run whose parent never arrived is listed as a root,
//! marked `parent_missing`, once its rootless trace has been quiet for the
//! settle window; the parent's arrival makes it a child again. Rule scans
//! find such runs through `settled_orphans`.

#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

mod common;

use common::{TestDb, at, event, identity, project, scope};
use orrery_core::ids::{ProjectId, RunId, TraceId, WorkspaceScope};
use orrery_core::query::{ChangedRunsQuery, RunQuery, TimeRange};
use orrery_core::run::{EventKind, RunEvent, RunFields, RunSummary};
use orrery_core::time::Timestamp;
use orrery_storage::{Storage, WriteBatch};
use uuid::Uuid;

/// A run started at `start` and ended a second later, both received at
/// `received`, under `parent` when given.
fn run(
    scope: WorkspaceScope,
    trace: TraceId,
    id: RunId,
    parent: Option<RunId>,
    start: Timestamp,
    received: Timestamp,
) -> Vec<RunEvent> {
    let identity = identity(scope, trace, id, start);
    let fields = RunFields {
        name: Some(format!("run {id}")),
        parent_run_id: parent,
        ..RunFields::default()
    };
    let end = RunFields {
        end_time: Some(start.saturating_add_micros(1_000_000)),
        ..fields.clone()
    };
    vec![
        event(identity, EventKind::Start, 1, received, fields),
        event(identity, EventKind::End, 2, received, end),
    ]
}

// Preserve the existing tests' inclusive bounds while using the new
// exclusive-since seek contract; none of their refusal assertions change.
async fn settled(
    db: &TestDb,
    scope: &WorkspaceScope,
    projects: &[ProjectId],
    from: Timestamp,
    to: Timestamp,
    limit: u32,
) -> Vec<RunSummary> {
    let mut query =
        ChangedRunsQuery::of_projects(projects.to_vec(), from.saturating_add_micros(-1), limit);
    query.until = Some(to);
    db.storage
        .settled_orphans(scope, &query)
        .await
        .unwrap()
        .into_iter()
        .map(|positioned| positioned.run)
        .collect()
}

async fn listed(db: &TestDb, scope: &WorkspaceScope) -> Vec<(RunId, bool, bool)> {
    let mut query = RunQuery::new(
        vec![project()],
        TimeRange {
            from: at(-3_600),
            to: at(3_600),
        },
    );
    query.root_only = true;
    let mut items: Vec<_> = db
        .storage
        .query_runs(scope, &query)
        .await
        .unwrap()
        .items
        .into_iter()
        .map(|run| (run.id, run.is_root, run.parent_missing))
        .collect();
    items.sort();
    items
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn root_only_lists_settled_orphans_until_their_parent_arrives() {
    let db = TestDb::new().await;
    let scope = scope();
    let old = at(0);
    // A killed agent: its root never left the process; its tool did, and the
    // tool's own child. Quiet since `old`.
    let killed = TraceId::from_uuid(Uuid::now_v7());
    let lost_root = RunId::new_v7();
    let tool = RunId::new_v7();
    let inner = RunId::new_v7();
    // A live trace, its root still running: not quiet yet.
    let live = TraceId::from_uuid(Uuid::now_v7());
    let live_child = RunId::new_v7();
    // A rooted trace.
    let (rooted, root) = common::root();
    let child = RunId::new_v7();
    let mut events = Vec::new();
    events.extend(run(scope, killed, tool, Some(lost_root), at(1), old));
    events.extend(run(scope, killed, inner, Some(tool), at(2), old));
    events.extend(run(
        scope,
        live,
        live_child,
        Some(RunId::new_v7()),
        at(1),
        Timestamp::now(),
    ));
    events.extend(run(scope, rooted, root, None, at(0), old));
    events.extend(run(scope, rooted, child, Some(root), at(1), old));
    db.storage
        .write(WriteBatch::of_events(scope, events))
        .await
        .unwrap();

    let mut expected = vec![(tool, false, true), (root, true, false)];
    expected.sort();
    assert_eq!(listed(&db, &scope).await, expected);

    // Rules find the same run in the window its trace's last event is in.
    let orphans = settled(&db, &scope, &[project()], old, old, 100).await;
    assert_eq!(
        orphans
            .iter()
            .map(|r| (r.id, r.parent_missing))
            .collect::<Vec<_>>(),
        vec![(tool, true)]
    );
    assert!(
        settled(
            &db,
            &scope,
            &[project()],
            old.saturating_add_micros(1),
            at(60),
            100
        )
        .await
        .is_empty()
    );

    // The parent arrives: it is the root again, and the tool a child.
    db.storage
        .write(WriteBatch::of_events(
            scope,
            run(scope, killed, lost_root, None, at(0), Timestamp::now()),
        ))
        .await
        .unwrap();
    let mut expected = vec![(lost_root, true, false), (root, true, false)];
    expected.sort();
    assert_eq!(listed(&db, &scope).await, expected);
    // Up to now, only the live trace is rootless: settled as of now, its
    // child is the one run found.
    let after = settled(&db, &scope, &[project()], old, Timestamp::now(), 100).await;
    assert_eq!(
        after.iter().map(|r| r.id).collect::<Vec<_>>(),
        vec![live_child]
    );
    db.drop().await;
}

// K6 / RL-015 / ADR 0041: missing-parent eligibility belongs to the selected
// full identity, never to another project/start row sharing its trace/run ids.
#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_missing_parent_marker_never_transfers_to_a_losing_identity() {
    let db = TestDb::new().await;
    let scope = scope();
    let trace = TraceId::from_uuid(Uuid::now_v7());
    let id = RunId::new_v7();
    let stored_parent = RunId::new_v7();
    let other_project = ProjectId::new_v7();
    let old = at(0);
    let mut events = run(scope, trace, id, Some(RunId::new_v7()), at(10), old);
    events.extend(run(
        scope,
        trace,
        stored_parent,
        Some(RunId::new_v7()),
        at(5),
        old,
    ));
    let mut losing = run(scope, trace, id, Some(stored_parent), at(20), old);
    for event in &mut losing {
        event.identity.project_id = other_project;
    }
    events.extend(losing);
    db.storage
        .write(WriteBatch::of_events(scope, events))
        .await
        .unwrap();

    let selected = listed(&db, &scope).await;
    assert_eq!(selected.len(), 2);
    assert!(selected.contains(&(id, false, true)));
    assert!(selected.contains(&(stored_parent, false, true)));
    let mut query = RunQuery::new(
        vec![other_project],
        TimeRange {
            from: at(-3_600),
            to: at(3_600),
        },
    );
    query.root_only = true;
    let listed = db.storage.query_runs(&scope, &query).await.unwrap().items;
    let scheduled = settled(&db, &scope, &[other_project], old, old, 100).await;
    assert!(
        listed.is_empty() && scheduled.is_empty(),
        "a losing identity with a stored parent leaked into {} root rows and {} rule candidates",
        listed.len(),
        scheduled.len()
    );
    db.drop().await;
}

// K6 / ADR0041: the key chosen by a root-only page must survive both late
// materialization paths when projects share the same run/start/trace tuple.
#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_root_page_keeps_full_identity_through_both_materialization_paths() {
    use orrery_core::query::SortField;
    use orrery_core::run::RunType;
    use orrery_core::usage::Usd;

    let db = TestDb::new().await;
    let scope = scope();
    let trace = TraceId::new_v7();
    let id = RunId::new_v7();
    let missing = RunId::new_v7();
    let stored_parent = RunId::new_v7();
    let losing_project = ProjectId::from_uuid(Uuid::from_u128(u128::MAX));
    let parent_project = ProjectId::from_uuid(Uuid::from_u128(u128::MAX - 1));
    let mut events = Vec::new();
    for (project_id, parent, tokens) in [
        (project(), missing, 11),
        (losing_project, stored_parent, 999),
    ] {
        let mut identity_events = run(scope, trace, id, Some(parent), at(10), at(0));
        for event in &mut identity_events {
            event.identity.project_id = project_id;
            event.fields.run_type = Some(RunType::new("llm"));
            event.fields.tokens.total_tokens = Some(tokens);
            event.fields.cost.total_cost = Some(Usd::from_nanos(i64::try_from(tokens).unwrap()));
        }
        events.extend(identity_events);
    }
    let mut parent = run(
        scope,
        trace,
        stored_parent,
        Some(RunId::new_v7()),
        at(5),
        at(0),
    );
    for event in &mut parent {
        event.identity.project_id = parent_project;
    }
    events.extend(parent);
    db.storage
        .write(WriteBatch::of_events(scope, events))
        .await
        .unwrap();
    let mut single = RunQuery::new(
        vec![project()],
        TimeRange {
            from: at(0),
            to: at(30),
        },
    );
    single.root_only = true;
    let control = db.storage.query_runs(&scope, &single).await.unwrap();
    assert_eq!(control.items.len(), 1);
    assert_eq!(control.items[0].id, id);
    assert_eq!(control.items[0].project_id, project());
    assert_eq!(control.items[0].tokens.total_tokens, Some(11));
    let mut violations = Vec::new();
    for field in [
        SortField::StartTime,
        SortField::Name,
        SortField::TotalTokens,
        SortField::TotalCost,
    ] {
        let mut query = single.clone();
        query.project_ids.push(losing_project);
        query.sort.field = field;
        let page = db.storage.query_runs(&scope, &query).await.unwrap();
        let keys: Vec<_> = page
            .items
            .iter()
            .map(|row| {
                (
                    row.id,
                    row.project_id,
                    row.parent_run_id,
                    row.parent_missing,
                )
            })
            .collect();
        if keys != vec![(id, project(), Some(missing), true)] || page.next_cursor.is_some() {
            violations.push(format!("{field:?}: {keys:?}"));
        }
    }
    assert!(
        violations.is_empty(),
        "full-identity materialization violations: {violations:?}"
    );
    db.drop().await;
}

// K6 / ADR0041: candidate discovery must not let a losing root hide a
// selected missing-parent sibling when the winning identity is out of scope.
#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_losing_root_never_hides_a_selected_missing_parent_in_the_range() {
    let mut violations = Vec::new();
    for winner_in_other_project in [false, true] {
        let db = TestDb::new().await;
        let scope = scope();
        let trace = TraceId::new_v7();
        let conflicted = RunId::new_v7();
        let surviving = RunId::new_v7();
        let mut events = run(scope, trace, conflicted, None, at(10), at(0));
        let mut winner = run(
            scope,
            trace,
            conflicted,
            Some(RunId::new_v7()),
            at(200),
            at(1),
        );
        if winner_in_other_project {
            for event in &mut winner {
                event.identity.project_id = ProjectId::from_uuid(Uuid::from_u128(u128::MAX));
            }
        }
        events.extend(winner);
        events.extend(run(
            scope,
            trace,
            surviving,
            Some(RunId::new_v7()),
            at(20),
            at(0),
        ));
        db.storage
            .write(WriteBatch::of_events(scope, events))
            .await
            .unwrap();
        let mut narrow = RunQuery::new(
            vec![project()],
            TimeRange {
                from: at(15),
                to: at(25),
            },
        );
        narrow.root_only = true;
        let control = db.storage.query_runs(&scope, &narrow).await.unwrap();
        assert_eq!(control.items.len(), 1);
        assert_eq!(control.items[0].id, surviving);
        assert!(control.items[0].parent_missing && !control.items[0].is_root);
        let mut broad = narrow;
        broad.time_range = TimeRange {
            from: at(0),
            to: at(100),
        };
        broad.root_only = false;
        let ordinary = db.storage.query_runs(&scope, &broad).await.unwrap();
        assert_eq!(ordinary.items.len(), 2);
        assert!(
            ordinary
                .items
                .iter()
                .any(|row| row.id == conflicted && row.is_root)
        );
        broad.root_only = true;
        let roots = db.storage.query_runs(&scope, &broad).await.unwrap();
        if !roots
            .items
            .iter()
            .any(|row| row.id == surviving && row.parent_missing && !row.is_root)
        {
            violations.push((
                winner_in_other_project,
                roots.items.iter().map(|row| row.id).collect::<Vec<_>>(),
            ));
        }
        db.drop().await;
    }
    assert!(
        violations.is_empty(),
        "a losing root suppressed selected missing-parent listings: {violations:?}"
    );
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_sparse_end_discovers_its_trace_after_the_parented_start_window() {
    let db = TestDb::new().await;
    db.raw
        .query("SYSTEM STOP MERGES runs")
        .execute()
        .await
        .unwrap();
    let scope = scope();
    let id = RunId::new_v7();
    let trace = TraceId::new_v7();
    let old = at(0);
    let latest = at(10);
    let identity = identity(scope, trace, id, old);
    db.storage
        .write(WriteBatch::of_events(
            scope,
            vec![event(
                identity,
                EventKind::Start,
                1,
                old,
                RunFields {
                    parent_run_id: Some(RunId::new_v7()),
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
                identity,
                EventKind::End,
                2,
                latest,
                RunFields {
                    end_time: Some(latest),
                    ..RunFields::default()
                },
            )],
        ))
        .await
        .unwrap();
    let sparse: u64 = db
        .raw
        .query("SELECT count() FROM runs WHERE has_parent = 0 AND toUnixTimestamp64Micro(last_received_at) = ?")
        .bind(latest.as_micros())
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(
        sparse, 1,
        "the end-only partial aggregate is still separate"
    );
    let mut query = ChangedRunsQuery::new(project(), old, 2);
    query.until = Some(latest);
    let rows = db.storage.settled_orphans(&scope, &query).await.unwrap();
    assert_eq!(
        rows.len(),
        1,
        "a sparse change must discover its whole trace"
    );
    assert_eq!(rows[0].run.id, id);
    assert_eq!(rows[0].run.end_time, Some(latest));
    assert!(rows[0].run.parent_missing);
    assert!(!rows[0].run.is_root);
    assert_eq!(rows[0].position.last_received_at, latest);
    query.after = Some(rows[0].position);
    assert!(
        db.storage
            .settled_orphans(&scope, &query)
            .await
            .unwrap()
            .is_empty()
    );
    db.raw
        .query("SYSTEM START MERGES runs")
        .execute()
        .await
        .unwrap();
    db.drop().await;
}
// Root-only pages mix actual roots and missing-parent rows. The listed
// identity, rather than another start's selected parent flag, chooses usage.
struct RootUsageFixture {
    db: TestDb,
    scope: WorkspaceScope,
    query: RunQuery,
    root: RunId,
    other: RunId,
    orphan: RunId,
    trace: TraceId,
    missing: RunId,
}

async fn root_usage_fixture() -> RootUsageFixture {
    use orrery_core::run::RunType;
    use orrery_core::usage::Usd;

    let db = TestDb::new().await;
    let scope = scope();
    let (trace, other_trace, orphan_trace) =
        (TraceId::new_v7(), TraceId::new_v7(), TraceId::new_v7());
    let (root, other, orphan, missing) = (
        RunId::new_v7(),
        RunId::new_v7(),
        RunId::new_v7(),
        RunId::new_v7(),
    );
    let node = |trace, id, parent, start, received, total: Option<u64>| {
        let mut rows = run(scope, trace, id, parent, at(start), at(received));
        for row in &mut rows {
            row.fields.run_type = Some(RunType::new(if total.is_some() { "llm" } else { "chain" }));
            if let Some(total) = total {
                row.fields.tokens.prompt_tokens = Some(total * 6 / 10);
                row.fields.tokens.completion_tokens = Some(total * 4 / 10);
                row.fields.tokens.total_tokens = Some(total);
                let units = i64::try_from(total).unwrap();
                row.fields.cost.prompt_cost = Some(Usd::from_nanos(units * 600));
                row.fields.cost.completion_cost = Some(Usd::from_nanos(units * 400));
                row.fields.cost.total_cost = Some(Usd::from_nanos(units * 1_000));
            }
        }
        rows
    };
    let events = [
        node(trace, root, None, 10, 0, None),
        // A distinct start is a separate physical identity. Its later receive
        // time selects this parented identity for usage, outside the page.
        node(trace, root, Some(missing), 200, 1, None),
        node(trace, RunId::new_v7(), Some(root), 20, 0, Some(10)),
        node(
            trace,
            RunId::new_v7(),
            Some(RunId::new_v7()),
            210,
            0,
            Some(90),
        ),
        node(other_trace, other, None, 30, 0, None),
        node(other_trace, RunId::new_v7(), Some(other), 40, 0, Some(50)),
        node(orphan_trace, orphan, Some(RunId::new_v7()), 50, 0, None),
        node(orphan_trace, RunId::new_v7(), Some(orphan), 60, 0, Some(30)),
        node(
            orphan_trace,
            RunId::new_v7(),
            Some(RunId::new_v7()),
            210,
            0,
            Some(70),
        ),
    ]
    .concat();
    db.storage
        .write(WriteBatch::of_events(scope, events))
        .await
        .unwrap();
    let mut query = RunQuery::new(
        vec![project()],
        TimeRange {
            from: at(0),
            to: at(100),
        },
    );
    query.root_only = true;
    RootUsageFixture {
        db,
        scope,
        query,
        root,
        other,
        orphan,
        trace,
        missing,
    }
}

async fn check_root_usage_premises(fixture: &RootUsageFixture) {
    use orrery_core::usage::Usd;

    let selected = fixture
        .db
        .storage
        .get_run(&fixture.scope, fixture.root, Some(fixture.trace))
        .await
        .unwrap()
        .unwrap()
        .summary;
    assert_eq!(selected.start_time, at(200));
    assert_eq!(selected.parent_run_id, Some(fixture.missing));
    assert!(!selected.is_root);
    assert_eq!(selected.tokens.total_tokens, Some(10));
    let page = fixture
        .db
        .storage
        .query_runs(&fixture.scope, &fixture.query)
        .await
        .unwrap();
    assert_eq!(page.items.len(), 3);
    for (id, total, is_root) in [
        (fixture.root, 100_u64, true),
        (fixture.other, 50, true),
        (fixture.orphan, 30, false),
    ] {
        let listed = page.items.iter().find(|row| row.id == id).unwrap();
        assert_eq!(listed.is_root, is_root);
        assert_eq!(listed.parent_missing, !is_root);
        assert_eq!(listed.tokens.total_tokens, Some(total));
        assert_eq!(
            listed.cost.total_cost,
            Some(Usd::from_nanos(i64::try_from(total).unwrap() * 1_000))
        );
    }
    let listed_root = page
        .items
        .iter()
        .find(|row| row.id == fixture.root)
        .unwrap();
    assert_eq!(listed_root.start_time, at(10));
    assert!(listed_root.parent_run_id.is_none());
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn root_usage_filters_follow_listed_identity_rollups() {
    use orrery_core::filter::{CompareOp, FilterValue, RunField, RunFilter};

    let fixture = root_usage_fixture().await;
    check_root_usage_premises(&fixture).await;
    let mut violations = Vec::new();
    for (field, high, low) in [
        (RunField::PromptTokens, 45.0, 24.0),
        (RunField::CompletionTokens, 30.0, 16.0),
        (RunField::TotalTokens, 75.0, 40.0),
        (RunField::PromptCost, 0.000_045, 0.000_024),
        (RunField::CompletionCost, 0.000_030, 0.000_016),
        (RunField::TotalCost, 0.000_075, 0.000_040),
    ] {
        for (op, bound, wanted) in [
            (CompareOp::Gt, high, fixture.root),
            (CompareOp::Lt, low, fixture.orphan),
        ] {
            let mut query = fixture.query.clone();
            query.filter = Some(RunFilter::Compare {
                op,
                field,
                value: FilterValue::Number(bound),
            });
            let page = fixture
                .db
                .storage
                .query_runs(&fixture.scope, &query)
                .await
                .unwrap();
            let ids: Vec<_> = page.items.iter().map(|row| row.id).collect();
            if ids != vec![wanted] {
                violations.push(format!("{field:?}/{op:?}: {ids:?}"));
            }
        }
    }
    fixture.db.drop().await;
    assert!(
        violations.is_empty(),
        "listed-root usage filtering diverged: {violations:?}"
    );
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn root_usage_pagination_matches_returned_values() {
    use orrery_core::query::{SortDirection, SortField};

    let fixture = root_usage_fixture().await;
    check_root_usage_premises(&fixture).await;
    let mut violations = Vec::new();
    for field in [SortField::TotalTokens, SortField::TotalCost] {
        for direction in [SortDirection::Asc, SortDirection::Desc] {
            let mut query = fixture.query.clone();
            query.sort.field = field;
            query.sort.direction = direction;
            query.limit = 1;
            let mut seen = Vec::new();
            let mut values = Vec::new();
            for _ in 0..4 {
                let page = fixture
                    .db
                    .storage
                    .query_runs(&fixture.scope, &query)
                    .await
                    .unwrap();
                seen.extend(page.items.iter().map(|row| row.id));
                values.extend(page.items.iter().map(|row| {
                    (
                        row.tokens.total_tokens,
                        row.cost.total_cost.map(orrery_core::usage::Usd::as_nanos),
                    )
                }));
                if let Some(cursor) = page.next_cursor {
                    query.cursor = Some(cursor);
                } else {
                    break;
                }
            }
            let mut expected = vec![fixture.orphan, fixture.other, fixture.root];
            let mut expected_values = vec![
                (Some(30), Some(30_000)),
                (Some(50), Some(50_000)),
                (Some(100), Some(100_000)),
            ];
            if direction == SortDirection::Desc {
                expected.reverse();
                expected_values.reverse();
            }
            if seen != expected || values != expected_values {
                violations.push(format!("{field:?}/{direction:?}: {seen:?}/{values:?}"));
            }
        }
    }
    fixture.db.drop().await;
    assert!(
        violations.is_empty(),
        "listed-root usage pagination diverged: {violations:?}"
    );
}
