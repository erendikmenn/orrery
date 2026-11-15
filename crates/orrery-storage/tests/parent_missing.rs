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
