//! C2 first filing survives tombstones and chooses the run-detail identity.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod common;
use common::{TestDb, at, event, identity, scope};
use orrery_core::{
    feedback::{Feedback, FeedbackQuery, FeedbackUpdate, NewFeedback, Score},
    ids::{FeedbackId, ProjectId, RunId, TraceId, WorkspaceId, WorkspaceScope},
    patch::Patch,
    run::{EventKind, RunFields},
};
use orrery_storage::{FeedbackWrite, RunLocation, Storage as _, WriteBatch};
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

/// An id as an older binary left it: a tombstone at an earlier filing (the
/// feedback came before its run) and a live row at a later one.
async fn two_filings(db: &TestDb, scope: WorkspaceScope, run: RunId) -> (FeedbackId, ProjectId) {
    let id = FeedbackId::new_v7();
    let project = ProjectId::from_uuid(Uuid::from_u128(7));
    let mut entry = NewFeedback::new(id, "quality");
    entry.run_id = Some(run);
    let mut nil = entry.clone().into_feedback(at(10), 1).unwrap();
    nil.project_id = None;
    nil.run_start_time = None;
    let mut recreated = entry.into_feedback(at(20), 3).unwrap();
    recreated.project_id = Some(project);
    recreated.run_start_time = Some(at(5));
    recreated.score = Some(Score::Number(0.25));
    let mut tombstone = nil.clone();
    tombstone.version = 2;
    let mut batch = WriteBatch::new(scope);
    batch.feedback = vec![
        FeedbackWrite {
            feedback: nil,
            deleted: false,
        },
        FeedbackWrite {
            feedback: tombstone,
            deleted: true,
        },
        FeedbackWrite {
            feedback: recreated,
            deleted: false,
        },
    ];
    db.storage.write(batch).await.unwrap();
    (id, project)
}

async fn live_rows(db: &TestDb, scope: WorkspaceScope, run: RunId) -> Vec<Feedback> {
    db.storage
        .list_feedback(&scope, &FeedbackQuery::for_runs(vec![run]))
        .await
        .unwrap()
        .items
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_live_row_at_a_later_filing_takes_the_writes_after_an_upgrade() {
    let db = TestDb::new().await;
    let scope = scope();
    let run = RunId::new_v7();
    let (id, project) = two_filings(&db, scope, run).await;
    assert_eq!(live_rows(&db, scope, run).await.len(), 1);

    // PATCH follows the live row, and a create of the same id must too.
    let update = FeedbackUpdate {
        score: Patch::Set(Score::Number(0.75)),
        ..FeedbackUpdate::default()
    };
    db.storage
        .update_feedback(&scope, id, &update)
        .await
        .unwrap();
    let mut again = NewFeedback::new(id, "quality");
    again.run_id = Some(run);
    again.score = Some(Score::Number(0.9));
    let created = db
        .storage
        .create_feedback(&scope, vec![again.clone()])
        .await
        .unwrap()
        .remove(0);
    assert_eq!(created.project_id, Some(project));
    assert_eq!(created.created_at, at(20));

    let rows = live_rows(&db, scope, run).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].score, Some(Score::Number(0.9)));
    let stats = db
        .storage
        .feedback_stats(
            &scope,
            &[RunLocation {
                run_id: run,
                project_id: project,
                start_time: at(5),
            }],
        )
        .await
        .unwrap();
    assert_eq!(stats[&run]["quality"].n, 1);

    // After a delete nothing is live, and a later create goes back to the
    // first retained filing, like any id that has only tombstones.
    assert!(db.storage.delete_feedback(&scope, id).await.unwrap());
    assert!(live_rows(&db, scope, run).await.is_empty());
    let revived = db
        .storage
        .create_feedback(&scope, vec![again])
        .await
        .unwrap()
        .remove(0);
    assert_eq!(revived.created_at, at(10));
    assert_eq!(live_rows(&db, scope, run).await.len(), 1);
    db.drop().await;
}
