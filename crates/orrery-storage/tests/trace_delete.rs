//! Trace deletion against the real ClickHouse from
//! `deploy/docker-compose.yml` (`just test-integration`).

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

mod common;

use common::{TestDb, scope};
use orrery_core::feedback::NewFeedback;
use orrery_core::ids::{FeedbackId, RunId, TraceId};
use orrery_storage::Storage;

/// More run ids than fit in the 128 KiB a ClickHouse form field may hold
/// (the 3,300th is about where a single list stops being accepted).
const RUNS: usize = 4_000;

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_run_list_over_the_form_field_limit_is_read_and_deleted() {
    let db = TestDb::new().await;
    let scope = scope();
    let runs: Vec<RunId> = (0..RUNS).map(|_| RunId::new_v7()).collect();
    let trace = TraceId::new_v7();
    // Feedback on the first and the last run, so a chunk loop that loses
    // an end fails here.
    let judges = [RunId::new_v7(), RunId::new_v7()];
    let mut entries = Vec::new();
    for (run, judge) in [runs[0], runs[RUNS - 1]].into_iter().zip(judges) {
        let mut entry = NewFeedback::new(FeedbackId::new_v7(), "correctness");
        entry.run_id = Some(run);
        entry.trace_id = Some(trace);
        entry.source_run_id = Some(judge);
        entries.push(entry);
    }
    let created = db.storage.create_feedback(&scope, entries).await.unwrap();

    let mut sources = db
        .storage
        .feedback_source_runs(&scope, &runs)
        .await
        .unwrap();
    sources.sort();
    let mut expected = judges.to_vec();
    expected.sort();
    assert_eq!(sources, expected);

    db.storage
        .delete_traces(&scope, &[trace], &runs)
        .await
        .unwrap();
    for row in created {
        assert_eq!(db.storage.get_feedback(&scope, row.id).await.unwrap(), None);
    }
    assert_eq!(
        db.storage
            .feedback_source_runs(&scope, &runs)
            .await
            .unwrap(),
        Vec::new()
    );
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn feedback_is_deleted_by_its_trace_when_its_run_was_never_stored() {
    let db = TestDb::new().await;
    let scope = scope();
    let trace = TraceId::new_v7();
    let mut entry = NewFeedback::new(FeedbackId::new_v7(), "correctness");
    entry.run_id = Some(RunId::new_v7());
    entry.trace_id = Some(trace);
    let created = db
        .storage
        .create_feedback(&scope, vec![entry])
        .await
        .unwrap();
    db.storage
        .delete_traces(&scope, &[trace], &[])
        .await
        .unwrap();
    assert_eq!(
        db.storage
            .get_feedback(&scope, created[0].id)
            .await
            .unwrap(),
        None
    );
}
