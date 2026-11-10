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
use orrery_core::filter::{CompareOp, RunFilter, ScalarValue, ValueCondition};
use orrery_core::ids::{FeedbackId, ProjectId, RunId, TraceId, WorkspaceId, WorkspaceScope};
use orrery_core::patch::Patch;
use orrery_core::query::{RunQuery, TimeRange};
use orrery_core::run::{EventKind, RunFields};
use orrery_core::time::Timestamp;
use orrery_storage::{RunLocation, Storage, StorageError, WriteBatch};
use serde_json::json;
use uuid::Uuid;

fn on_run(run: RunId, trace: TraceId, key: &str) -> NewFeedback {
    let mut new = NewFeedback::new(FeedbackId::new_v7(), key);
    new.run_id = Some(run);
    new.trace_id = Some(trace);
    new
}

async fn store_run(db: &TestDb, scope: WorkspaceScope, trace: TraceId, run: RunId) {
    store_run_at(db, scope, trace, run, at(0)).await;
}

async fn store_run_at(
    db: &TestDb,
    scope: WorkspaceScope,
    trace: TraceId,
    run: RunId,
    start: Timestamp,
) {
    let start = event(
        identity(scope, trace, run, start),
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
    // Without a target, the workspace's feedback (LangSmith's lists).
    assert_eq!(count(base.clone()).await, 10);
    assert_eq!(
        count(FeedbackQuery {
            offset: 8,
            ..base.clone()
        })
        .await,
        2
    );
    assert!(matches!(
        db.storage
            .list_feedback(
                &scope,
                &FeedbackQuery {
                    offset: 1,
                    cursor: Some("fb1.e30".into()),
                    ..base.clone()
                }
            )
            .await,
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
    let located = |run: RunId| RunLocation {
        project_id: project(),
        start_time: at(0),
        run_id: run,
    };
    let stats = db
        .storage
        .feedback_stats(&scope, &[located(run), located(quiet_run)])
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

/// Labels are the stored text, so one number in three spellings is three
/// labels. Only the value filter compares numbers by value.
#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn labels_are_stored_text_and_the_value_filter_compares_numbers() {
    let db = TestDb::new().await;
    let scope = scope();
    let (trace, run) = root();
    store_run_at(&db, scope, trace, run, at(10)).await;
    let entries = ["1e-6", "1e-06", "0.000001"]
        .into_iter()
        .map(|token| {
            let mut new = on_run(run, trace, "v");
            new.value = Some(orrery_core::json::parse(token).unwrap());
            new
        })
        .collect();
    db.storage.create_feedback(&scope, entries).await.unwrap();
    let location = RunLocation {
        project_id: project(),
        start_time: at(10),
        run_id: run,
    };
    let stats = db
        .storage
        .feedback_stats(&scope, &[location])
        .await
        .unwrap();
    assert_eq!(
        stats[&run]["v"].values,
        BTreeMap::from([
            ("0.000001".into(), 1),
            ("1e-06".into(), 1),
            ("1e-6".into(), 1)
        ])
    );
    let filtered = |number: f64| {
        let mut query = RunQuery::new(
            vec![project()],
            TimeRange {
                from: at(0),
                to: at(3_600),
            },
        );
        query.filter = Some(RunFilter::Feedback {
            key: "v".to_owned(),
            score: None,
            value: Some(ValueCondition::new(CompareOp::Eq, ScalarValue::Number(number)).unwrap()),
        });
        query
    };
    let page = db
        .storage
        .query_runs(&scope, &filtered(1e-6))
        .await
        .unwrap();
    assert_eq!(page.items.iter().map(|r| r.id).collect::<Vec<_>>(), [run]);
    let page = db
        .storage
        .query_runs(&scope, &filtered(2e-6))
        .await
        .unwrap();
    assert!(page.items.is_empty());
    db.drop().await;
}

/// Where a feedback row is filed: its stored project and run start time.
async fn filing(db: &TestDb, id: FeedbackId) -> (Uuid, i64) {
    #[derive(clickhouse::Row, serde::Deserialize)]
    struct Filing {
        #[serde(with = "clickhouse::serde::uuid")]
        project_id: Uuid,
        run_start_time: i64,
    }
    let row = db
        .raw
        .query(
            "SELECT project_id, toUnixTimestamp64Micro(run_start_time) AS run_start_time \
             FROM feedback_v2 FINAL WHERE id = ?",
        )
        .bind(id.to_string())
        .fetch_one::<Filing>()
        .await
        .unwrap();
    (row.project_id, row.run_start_time)
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn feedback_is_filed_under_its_run_and_found_filed_or_not() {
    let db = TestDb::new().await;
    let scope = scope();
    let elsewhere = ProjectId::new_v7();
    let key = "verdict";
    let stored_run = root();
    store_run_at(&db, scope, stored_run.0, stored_run.1, at(10)).await;
    let (hinted, unhinted, project_only) = (root(), root(), root());

    // A stored run files its feedback under its identity, whatever the
    // entry names.
    let mut on_stored = on_run(stored_run.1, stored_run.0, key);
    on_stored.project_id = Some(elsewhere);
    on_stored.run_start_time = Some(at(999));
    // A run not stored yet: the project and start time the entry names.
    let mut on_hinted = on_run(hinted.1, hinted.0, key);
    on_hinted.project_id = Some(elsewhere);
    on_hinted.run_start_time = Some(at(20));
    // Neither: unfiled, or filed under the project at no known time.
    let on_unhinted = on_run(unhinted.1, unhinted.0, key);
    let mut on_project_only = on_run(project_only.1, project_only.0, key);
    on_project_only.project_id = Some(project());
    let mut summary = NewFeedback::new(FeedbackId::new_v7(), "summary");
    summary.project_id = Some(project());
    summary.run_start_time = Some(at(5));
    let entries = vec![
        on_stored.clone(),
        on_hinted.clone(),
        on_unhinted.clone(),
        on_project_only.clone(),
        summary.clone(),
    ];
    let created = db.storage.create_feedback(&scope, entries).await.unwrap();
    assert_eq!(created[0].project_id, Some(project()));
    assert_eq!(created[0].run_start_time, Some(at(10)));
    let micros = |t: Timestamp| t.as_micros();
    assert_eq!(
        filing(&db, on_stored.id).await,
        (project().as_uuid(), micros(at(10)))
    );
    assert_eq!(
        filing(&db, on_hinted.id).await,
        (elsewhere.as_uuid(), micros(at(20)))
    );
    assert_eq!(filing(&db, on_unhinted.id).await, (Uuid::nil(), 0));
    assert_eq!(
        filing(&db, on_project_only.id).await,
        (project().as_uuid(), 0)
    );
    assert_eq!(
        filing(&db, summary.id).await,
        (project().as_uuid(), 0),
        "project feedback is filed at no time"
    );

    // The runs arrive; their unfiled feedback is found through them.
    store_run_at(&db, scope, unhinted.0, unhinted.1, at(30)).await;
    store_run_at(&db, scope, project_only.0, project_only.1, at(40)).await;
    // Re-sending keeps the filing (the sort key), reads resolve it.
    let again = db
        .storage
        .create_feedback(&scope, vec![on_unhinted.clone()])
        .await
        .unwrap();
    assert_eq!(again[0].project_id, None);
    assert_eq!(filing(&db, on_unhinted.id).await, (Uuid::nil(), 0));
    let read = db
        .storage
        .get_feedback(&scope, on_unhinted.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(read.project_id, Some(project()));

    let location = |run: RunId, start: Timestamp| RunLocation {
        project_id: project(),
        start_time: start,
        run_id: run,
    };
    let stats = db
        .storage
        .feedback_stats(
            &scope,
            &[
                location(stored_run.1, at(10)),
                location(unhinted.1, at(30)),
                location(project_only.1, at(40)),
            ],
        )
        .await
        .unwrap();
    assert_eq!(stats.len(), 3);
    assert!(stats.values().all(|s| s[key].n == 1));

    let mut query = RunQuery::new(
        vec![project()],
        TimeRange {
            from: at(0),
            to: at(3_600),
        },
    );
    query.filter = Some(RunFilter::Feedback {
        key: key.to_owned(),
        score: None,
        value: None,
    });
    let page = db.storage.query_runs(&scope, &query).await.unwrap();
    let mut found: Vec<RunId> = page.items.iter().map(|r| r.id).collect();
    found.sort_unstable();
    let mut expected = vec![stored_run.1, unhinted.1, project_only.1];
    expected.sort_unstable();
    assert_eq!(found, expected);
    for run in &page.items {
        assert_eq!(run.feedback_stats.as_ref().unwrap()[key].n, 1);
    }

    // A project's feedback: filed under it, and resolved through its runs.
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
    let mut ids: Vec<FeedbackId> = listed.items.iter().map(|f| f.id).collect();
    ids.sort_unstable();
    let mut expected = vec![on_stored.id, on_unhinted.id, on_project_only.id, summary.id];
    expected.sort_unstable();
    assert_eq!(ids, expected);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn project_stats_count_the_feedback_of_its_runs_and_of_itself() {
    let db = TestDb::new().await;
    let scope = scope();
    let (a, b, c) = (root(), root(), root());
    store_run_at(&db, scope, a.0, a.1, at(10)).await;
    store_run_at(&db, scope, b.0, b.1, at(100)).await;
    let scored = |run: (TraceId, RunId), score: f64| {
        let mut entry = on_run(run.1, run.0, "q");
        entry.score = Some(Score::Number(score));
        entry
    };
    // c is not stored yet: its feedback is unfiled.
    let mut elsewhere = scored(root(), 1.0);
    elsewhere.project_id = Some(ProjectId::new_v7());
    elsewhere.run_start_time = Some(at(10));
    let mut summary = NewFeedback::new(FeedbackId::new_v7(), "summary");
    summary.project_id = Some(project());
    summary.score = Some(Score::Number(0.75));
    let mut thread = NewFeedback::new(FeedbackId::new_v7(), "q");
    thread.project_id = Some(project());
    thread.thread_id = Some("t".into());
    thread.score = Some(Score::Number(1.0));
    db.storage
        .create_feedback(
            &scope,
            vec![
                scored(a, 1.0),
                scored(b, 0.0),
                scored(c, 0.5),
                elsewhere,
                summary,
                thread,
            ],
        )
        .await
        .unwrap();
    store_run_at(&db, scope, c.0, c.1, at(50)).await;

    let all = db
        .storage
        .project_feedback_stats(&scope, project(), None)
        .await
        .unwrap();
    assert_eq!(all.runs["q"].n, 3);
    assert_eq!(all.runs["q"].avg, Some(0.5));
    assert_eq!(all.project.len(), 1);
    assert_eq!(all.project["summary"].avg, Some(0.75));

    let early = TimeRange {
        from: at(0),
        to: at(60),
    };
    let ranged = db
        .storage
        .project_feedback_stats(&scope, project(), Some(&early))
        .await
        .unwrap();
    assert_eq!(ranged.runs["q"].n, 2, "a and c started in the range");
    assert_eq!(ranged.runs["q"].avg, Some(0.75));
    assert_eq!(ranged.project, all.project);

    let empty = db
        .storage
        .project_feedback_stats(&scope, ProjectId::new_v7(), None)
        .await
        .unwrap();
    assert!(empty.runs.is_empty() && empty.project.is_empty());
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn stats_stay_small_whatever_the_values_hold() {
    use orrery_core::feedback::{MAX_LABEL_BYTES, MAX_STATS_KEYS, MAX_STATS_VALUES};
    let db = TestDb::new().await;
    let scope = scope();
    let (trace, run) = root();
    store_run(&db, scope, trace, run).await;
    let mut entries = Vec::new();
    // Free text (an LLM judge's rationale), every value unique and long:
    // counted, never a label.
    for i in 0..30 {
        let mut entry = on_run(run, trace, "reasoning");
        entry.value = Some(json!(format!("{i} {}", "x".repeat(10_000))));
        entries.push(entry);
    }
    // Many distinct short values: the most frequent are labelled.
    for i in 0..MAX_STATS_VALUES + 10 {
        for _ in 0..=(i % 3) {
            let mut entry = on_run(run, trace, "label");
            entry.value = Some(json!(format!("v{i:02}")));
            entries.push(entry);
        }
    }
    // A value just short enough, and one just too long.
    let mut short = on_run(run, trace, "edge");
    short.value = Some(json!("s".repeat(MAX_LABEL_BYTES - 2)));
    let mut long = on_run(run, trace, "edge");
    long.value = Some(json!("l".repeat(MAX_LABEL_BYTES - 1)));
    entries.extend([short, long]);
    // More keys than the stats hold.
    for key in 0..MAX_STATS_KEYS {
        entries.push(on_run(run, trace, &format!("k{key:03}")));
    }
    db.storage.create_feedback(&scope, entries).await.unwrap();

    let located = RunLocation {
        project_id: project(),
        start_time: at(0),
        run_id: run,
    };
    let per_run = db.storage.feedback_stats(&scope, &[located]).await.unwrap();
    let project_stats = db
        .storage
        .project_feedback_stats(&scope, project(), None)
        .await
        .unwrap();
    for stats in [&per_run[&run], &project_stats.runs] {
        assert_eq!(stats.len(), MAX_STATS_KEYS);
        assert_eq!(stats["reasoning"].n, 30);
        assert!(stats["reasoning"].values.is_empty());
        let labels = &stats["label"];
        assert_eq!(labels.values.len(), MAX_STATS_VALUES);
        // Values counted three times win over those counted once.
        assert_eq!(labels.values.get("v02"), Some(&3));
        assert_eq!(labels.values.get("v00"), None);
        assert_eq!(stats["edge"].n, 2);
        assert_eq!(stats["edge"].values.len(), 1);
        // The keys with the fewest entries (one each) are left out last
        // by name.
        assert!(stats.contains_key("k000") && !stats.contains_key("k099"));
    }
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_runs_stats_count_its_feedback_however_it_was_filed() {
    // Feedback sent before its run, naming another project or a start
    // time a day and more off: filed there, still the run's feedback.
    let db = TestDb::new().await;
    let scope = scope();
    let (trace, run) = root();
    let mut elsewhere = on_run(run, trace, "wrong_project");
    elsewhere.project_id = Some(ProjectId::new_v7());
    elsewhere.run_start_time = Some(at(0));
    let mut late = on_run(run, trace, "wrong_time");
    late.project_id = Some(project());
    late.run_start_time = Some(at(30 * 3600));
    let unfiled = on_run(run, trace, "unfiled");
    db.storage
        .create_feedback(&scope, vec![elsewhere, late, unfiled])
        .await
        .unwrap();
    store_run(&db, scope, trace, run).await;
    let located = RunLocation {
        project_id: project(),
        start_time: at(0),
        run_id: run,
    };
    let stats = db.storage.feedback_stats(&scope, &[located]).await.unwrap();
    let keys: Vec<&String> = stats[&run].keys().collect();
    assert_eq!(keys, ["unfiled", "wrong_project", "wrong_time"]);
    let listed = db
        .storage
        .list_feedback(
            &scope,
            &FeedbackQuery {
                limit: 10,
                ..FeedbackQuery::for_runs(vec![run])
            },
        )
        .await
        .unwrap();
    assert_eq!(listed.items.len(), 3);
    db.drop().await;
}
