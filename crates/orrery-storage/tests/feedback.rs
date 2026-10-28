//! Feedback writes and reads against the real ClickHouse from
//! `deploy/docker-compose.yml` (`just test-integration`).

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]
// Scenario tests read best as one block.
#![allow(clippy::too_many_lines)]

mod common;

use std::collections::BTreeMap;

use common::{TestDb, at, event, identity, project, root, scope};
use orrery_core::feedback::{
    FeedbackQuery, FeedbackSourceType, FeedbackTarget, FeedbackUpdate, KeyStats, NewFeedback, Score,
};
use orrery_core::ids::{FeedbackId, ProjectId, RunId, TraceId, WorkspaceId, WorkspaceScope};
use orrery_core::patch::Patch;
use orrery_core::run::{EventKind, RunFields};
use orrery_storage::{Storage, StorageError, WriteBatch};
use serde_json::json;
use uuid::Uuid;

fn on_run(run: RunId, trace: TraceId, key: &str) -> NewFeedback {
    let mut new = NewFeedback::new(FeedbackId::new_v7(), key);
    new.run_id = Some(run);
    new.trace_id = Some(trace);
    new
}

async fn store_run(db: &TestDb, scope: WorkspaceScope, trace: TraceId, run: RunId) {
    let start = event(
        identity(scope, trace, run, at(0)),
        EventKind::Start,
        1,
        at(0),
        RunFields::default(),
    );
    db.storage
        .write(WriteBatch::of_events(scope, vec![start]))
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn feedback_round_trips_and_resolves_its_project_through_the_run() {
    let db = TestDb::new().await;
    let scope = scope();
    let (trace, run) = root();
    // Feedback can arrive before its run.
    let mut new = on_run(run, trace, "correctness");
    new.score = Some(Score::Bool(true));
    new.value = Some(json!({"label": "right", "probabilities": [0.9, 0.1]}));
    new.comment = Some("looks right".into());
    new.correction = Some(json!("fixed"));
    new.source_type = FeedbackSourceType::Model;
    new.source_run_id = Some(RunId::new_v7());
    new.source_metadata = Some(json!({"queue_id": "q1"}));
    new.feedback_config = Some(json!({"type": "continuous", "min": 0, "max": 1}));
    new.extra = Some(json!({"error": false}));
    let created = db
        .storage
        .create_feedback(&scope, vec![new.clone()])
        .await
        .unwrap();
    assert_eq!(created.len(), 1);
    assert_eq!(created[0].project_id, None);
    assert_eq!(created[0].target, FeedbackTarget::Run);

    let read = db
        .storage
        .get_feedback(&scope, new.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(read, created[0]);
    assert_eq!(read.score, Some(Score::Bool(true)));
    assert_eq!(read.value, new.value);

    // Once the run is stored, the project is resolved through it.
    store_run(&db, scope, trace, run).await;
    let read = db
        .storage
        .get_feedback(&scope, new.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(read.project_id, Some(project()));
    let listed = db
        .storage
        .list_feedback(
            &scope,
            &FeedbackQuery {
                project_id: Some(project()),
                ..FeedbackQuery::for_runs(Vec::new())
            },
        )
        .await
        .unwrap();
    assert_eq!(listed.items.len(), 1);

    // Later feedback on a stored run gets its project at write time.
    let created = db
        .storage
        .create_feedback(&scope, vec![on_run(run, trace, "helpfulness")])
        .await
        .unwrap();
    assert_eq!(created[0].project_id, Some(project()));

    // Other workspaces see nothing.
    let other = WorkspaceScope::new(WorkspaceId::new_v7());
    assert!(
        db.storage
            .get_feedback(&other, new.id)
            .await
            .unwrap()
            .is_none()
    );
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn creates_are_idempotent_and_updates_and_deletes_replace_by_id() {
    let db = TestDb::new().await;
    let scope = scope();
    let (trace, run) = root();
    let mut new = on_run(run, trace, "quality");
    new.score = Some(Score::Number(0.25));
    new.comment = Some("first".into());
    let first = db
        .storage
        .create_feedback(&scope, vec![new.clone()])
        .await
        .unwrap()
        .remove(0);

    // Re-sending the id rewrites the content but keeps target and creation.
    let mut again = new.clone();
    again.run_id = Some(RunId::new_v7());
    again.score = Some(Score::Number(0.5));
    let second = db
        .storage
        .create_feedback(&scope, vec![again])
        .await
        .unwrap()
        .remove(0);
    assert_eq!(second.run_id, Some(run));
    assert_eq!(second.created_at, first.created_at);
    assert!(second.version > first.version);
    let page = db
        .storage
        .list_feedback(&scope, &FeedbackQuery::for_runs(vec![run]))
        .await
        .unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].score, Some(Score::Number(0.5)));

    let patch: FeedbackUpdate =
        serde_json::from_value(json!({"score": true, "comment": null})).unwrap();
    assert_eq!(patch.value, Patch::Unchanged);
    let updated = db
        .storage
        .update_feedback(&scope, new.id, &patch)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(updated.score, Some(Score::Bool(true)));
    assert_eq!(updated.comment, None);
    assert_eq!(updated.created_at, first.created_at);
    assert!(updated.modified_at >= first.modified_at);
    let read = db
        .storage
        .get_feedback(&scope, new.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(read, updated);

    assert!(db.storage.delete_feedback(&scope, new.id).await.unwrap());
    assert!(
        db.storage
            .get_feedback(&scope, new.id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(!db.storage.delete_feedback(&scope, new.id).await.unwrap());
    assert!(
        db.storage
            .update_feedback(&scope, new.id, &patch)
            .await
            .unwrap()
            .is_none()
    );
    let page = db
        .storage
        .list_feedback(&scope, &FeedbackQuery::for_runs(vec![run]))
        .await
        .unwrap();
    assert!(page.items.is_empty());

    // Invalid entries are refused as a whole.
    let invalid = NewFeedback::new(FeedbackId::new_v7(), "no target");
    let err = db
        .storage
        .create_feedback(&scope, vec![invalid])
        .await
        .unwrap_err();
    assert!(matches!(err, StorageError::Invalid(_)), "{err:?}");
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn lists_filter_and_page_newest_first() {
    let db = TestDb::new().await;
    let scope = scope();
    let (trace, run) = root();
    let (other_trace, other_run) = root();
    let mut entries = Vec::new();
    for i in 0..7 {
        let mut entry = on_run(run, trace, if i % 2 == 0 { "even" } else { "odd" });
        entry.source_type = if i < 3 {
            FeedbackSourceType::App
        } else {
            FeedbackSourceType::Api
        };
        entries.push(entry);
    }
    let mut thread = NewFeedback::new(FeedbackId::new_v7(), "thread-score");
    thread.project_id = Some(project());
    thread.thread_id = Some("conversation-1".into());
    let mut project_level = NewFeedback::new(FeedbackId::new_v7(), "summary");
    project_level.project_id = Some(project());
    entries.push(thread.clone());
    entries.push(project_level);
    entries.push(on_run(other_run, other_trace, "elsewhere"));
    // One create per entry, so creation times increase.
    for entry in entries {
        db.storage
            .create_feedback(&scope, vec![entry])
            .await
            .unwrap();
    }

    let mut query = FeedbackQuery::for_runs(vec![run]);
    query.limit = 3;
    let mut seen = Vec::new();
    loop {
        let page = db.storage.list_feedback(&scope, &query).await.unwrap();
        seen.extend(page.items.iter().map(|f| (f.created_at, f.id)));
        match page.next_cursor {
            Some(cursor) => query.cursor = Some(cursor),
            None => break,
        }
    }
    assert_eq!(seen.len(), 7);
    let mut sorted = seen.clone();
    sorted.sort_by(|a, b| b.cmp(a));
    assert_eq!(seen, sorted, "newest first, without duplicates");

    let count = |query: FeedbackQuery| {
        let storage = db.storage.clone();
        async move {
            storage
                .list_feedback(&scope, &query)
                .await
                .unwrap()
                .items
                .len()
        }
    };
    let base = FeedbackQuery::for_runs(Vec::new());
    assert_eq!(
        count(FeedbackQuery {
            trace_id: Some(trace),
            ..base.clone()
        })
        .await,
        7
    );
    assert_eq!(
        count(FeedbackQuery {
            run_ids: vec![run],
            keys: vec!["even".into()],
            ..base.clone()
        })
        .await,
        4
    );
    assert_eq!(
        count(FeedbackQuery {
            run_ids: vec![run],
            source_types: vec![FeedbackSourceType::App],
            ..base.clone()
        })
        .await,
        3
    );
    assert_eq!(
        count(FeedbackQuery {
            project_id: Some(project()),
            thread_id: Some("conversation-1".into()),
            ..base.clone()
        })
        .await,
        1
    );
    // The project's feedback: thread and project feedback (runs are not
    // stored here, so run feedback has no known project).
    assert_eq!(
        count(FeedbackQuery {
            project_id: Some(project()),
            ..base.clone()
        })
        .await,
        2
    );
    assert_eq!(
        count(FeedbackQuery {
            project_id: Some(ProjectId::new_v7()),
            ..base.clone()
        })
        .await,
        0
    );

    let bad_cursor = FeedbackQuery {
        cursor: Some("runs1.e30".into()),
        ..FeedbackQuery::for_runs(vec![run])
    };
    assert!(matches!(
        db.storage.list_feedback(&scope, &bad_cursor).await,
        Err(StorageError::InvalidCursor)
    ));
    assert!(matches!(
        db.storage.list_feedback(&scope, &base).await,
        Err(StorageError::Invalid(_))
    ));
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn stats_aggregate_per_run_and_key() {
    let db = TestDb::new().await;
    let scope = scope();
    let (trace, run) = root();
    let (_, quiet_run) = root();
    let entry = |score: Option<Score>,
                 value: Option<serde_json::Value>,
                 comment: Option<&str>,
                 error: bool| {
        let mut new = on_run(run, trace, "quality");
        new.score = score;
        new.value = value;
        new.comment = comment.map(str::to_owned);
        new.is_error = error;
        new
    };
    let entries = vec![
        entry(
            Some(Score::Bool(true)),
            Some(json!("good")),
            Some("nice"),
            false,
        ),
        entry(Some(Score::Number(0.0)), Some(json!("bad")), None, false),
        entry(None, Some(json!("good")), Some(""), true),
        entry(Some(Score::Number(0.5)), None, None, false),
    ];
    db.storage.create_feedback(&scope, entries).await.unwrap();
    let stats = db
        .storage
        .feedback_stats(&scope, &[run, quiet_run])
        .await
        .unwrap();
    assert_eq!(stats.len(), 1);
    assert_eq!(
        stats[&run]["quality"],
        KeyStats {
            n: 4,
            avg: Some(0.5),
            values: BTreeMap::from([("bad".into(), 1), ("good".into(), 2)]),
            errors: 1,
            comments: 1,
        }
    );
    let detail = db.storage.get_run(&scope, run, None).await.unwrap();
    assert!(detail.is_none(), "the run itself is not stored");
    let _ = Uuid::nil();
    db.drop().await;
}
