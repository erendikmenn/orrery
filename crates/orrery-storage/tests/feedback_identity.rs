//! C2 first filing survives tombstones and chooses the run-detail identity.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod common;
use common::{TestDb, at, event, identity, scope};
use orrery_core::{
    feedback::NewFeedback,
    ids::{FeedbackId, ProjectId, RunId, TraceId, WorkspaceId, WorkspaceScope},
    run::{EventKind, RunFields},
};
use orrery_storage::{Storage as _, WriteBatch};
use uuid::Uuid;

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn first_filing_uses_the_selected_identity_and_survives_compacted_tombstones() {
    let db = TestDb::new().await;
    let scope = scope();
    let run = RunId::new_v7();
    let trace = TraceId::new_v7();
    let mut winner = identity(scope, trace, run, at(10));
    winner.project_id = ProjectId::from_uuid(Uuid::from_u128(1));
    let mut loser = winner;
    loser.project_id = ProjectId::from_uuid(Uuid::from_u128(2));
    loser.start_time = at(0);
    for id in [loser, winner] {
        db.storage
            .write(WriteBatch::of_events(
                scope,
                vec![event(
                    id,
                    EventKind::Start,
                    1,
                    at(100),
                    RunFields::default(),
                )],
            ))
            .await
            .unwrap();
    }
    let id = FeedbackId::new_v7();
    let mut entry = NewFeedback::new(id, "quality");
    entry.run_id = Some(run);
    entry.project_id = Some(loser.project_id);
    entry.run_start_time = Some(loser.start_time);
    entry.trace_id = Some(TraceId::new_v7());
    let first = db
        .storage
        .create_feedback(&scope, vec![entry.clone()])
        .await
        .unwrap()
        .remove(0);
    assert_eq!(first.project_id, Some(winner.project_id));
    assert_eq!(first.run_start_time, Some(winner.start_time));
    assert_eq!(first.trace_id, Some(trace));
    assert_eq!(
        db.storage
            .get_run(&scope, run, None)
            .await
            .unwrap()
            .unwrap()
            .summary
            .project_id,
        winner.project_id
    );
    db.storage.delete_feedback(&scope, id).await.unwrap();
    db.raw
        .query_raw("OPTIMIZE TABLE feedback_v2 FINAL")
        .execute()
        .await
        .unwrap();
    assert!(db.storage.get_feedback(&scope, id).await.unwrap().is_none());
    entry.run_id = Some(RunId::new_v7());
    let recreated = db
        .storage
        .create_feedback(&scope, vec![entry])
        .await
        .unwrap()
        .remove(0);
    assert_eq!(recreated.created_at, first.created_at);
    assert_eq!(recreated.run_id, first.run_id);
    assert_eq!(recreated.project_id, first.project_id);
    assert_eq!(recreated.run_start_time, first.run_start_time);
    assert_eq!(recreated.trace_id, first.trace_id);
    let other = WorkspaceScope::new(WorkspaceId::new_v7());
    let mut foreign = NewFeedback::new(id, "quality");
    foreign.run_id = Some(run);
    let separate = db
        .storage
        .create_feedback(&other, vec![foreign])
        .await
        .unwrap()
        .remove(0);
    assert_eq!(separate.project_id, None);
    assert_eq!(separate.run_start_time, None);
    assert_eq!(separate.trace_id, None);
    assert_eq!(
        db.storage
            .get_feedback(&scope, id)
            .await
            .unwrap()
            .unwrap()
            .project_id,
        first.project_id
    );
    db.drop().await;
}
