//! Single feedback changes against real ClickHouse and Postgres and a
//! file blob store: checked, archived, stored and replayed
//! (`docs/contracts/langsmith-compat.md` section 6,
//! `docs/contracts/data-model.md` sections 8.4 and 10).

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]
// The scenario reads best as one block.
#![allow(clippy::too_many_lines)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use orrery_blob::ArchiveProtocol;
use orrery_core::feedback::{FeedbackUpdate, NewFeedback, Score};
use orrery_core::feedback_config::FeedbackConfig;
use orrery_core::ids::{FeedbackId, ProjectId, RunId};
use orrery_core::time::Timestamp;
use orrery_ingest::feedback::{FeedbackError, FeedbackRequest, FeedbackWriter, StartWindow};
use orrery_ingest::{Ingest, IngestConfig, IngestStores};
use orrery_storage::Storage as _;
use orrery_storage::testing::TestClickHouse;
use serde_json::json;

use crate::common::Harness;

fn writer(h: &Harness) -> FeedbackWriter {
    FeedbackWriter::new(
        Arc::new(h.ch.storage.clone()),
        h.pg.meta.clone(),
        Arc::clone(&h.archive),
        StartWindow {
            max_age: Duration::from_secs(400 * 86_400),
            max_ahead: Duration::from_secs(86_400),
        },
    )
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn single_changes_are_checked_archived_stored_and_replayed() {
    let h = Harness::new().await;
    let writer = writer(&h);
    let scope = h.scope;
    let project =
        h.pg.meta
            .projects()
            .get_or_create(&scope, "judged")
            .await
            .unwrap()
            .id;
    let request = |path: &'static str| FeedbackRequest {
        scope,
        path,
        content_type: Some("application/json"),
        content_encoding: None,
    };
    let body = |value: serde_json::Value| Bytes::from(value.to_string());

    // LangSmith's POST /feedback on a run not stored yet: filed under the
    // project and start time it names.
    let (run, start) = (RunId::new_v7(), Timestamp::now());
    let first = FeedbackId::new_v7();
    let created = writer
        .create_langsmith(
            request("/langsmith/feedback"),
            body(json!({
                "id": first.to_string(), "run_id": run.to_string(), "key": "correctness",
                "score": 0.25, "session_id": project.to_string(),
                "start_time": start.to_rfc3339(), "comment": "first",
                "feedback_source": {"type": "model", "metadata": {"__run": {"run_id": RunId::new_v7().to_string()}}},
            })),
        )
        .await
        .unwrap();
    assert_eq!(created.project_id, Some(project));
    assert_eq!(created.run_start_time, Some(start));
    // Re-sending the id is idempotent.
    let again = writer
        .create_langsmith(
            request("/langsmith/feedback"),
            body(json!({"id": first.to_string(), "run_id": run.to_string(),
                        "key": "correctness", "score": 0.5})),
        )
        .await
        .unwrap();
    assert_eq!(again.created_at, created.created_at);
    assert!(again.version > created.version);

    // Project-level feedback of a session that does not exist.
    let err = writer
        .create_langsmith(
            request("/langsmith/feedback"),
            body(
                json!({"id": FeedbackId::new_v7().to_string(), "key": "summary",
                        "session_id": ProjectId::new_v7().to_string(), "score": 1}),
            ),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, FeedbackError::UnknownProject), "{err:?}");
    // A key with a config: feedback must fit it.
    let scale =
        FeedbackConfig::from_json(&json!({"type": "continuous", "min": 0, "max": 1})).unwrap();
    h.pg.meta
        .feedback_configs()
        .put(&scope, "correctness", &scale, false)
        .await
        .unwrap();
    let err = writer
        .create_langsmith(
            request("/langsmith/feedback"),
            body(
                json!({"id": FeedbackId::new_v7().to_string(), "run_id": run.to_string(),
                        "key": "correctness", "score": 3}),
            ),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&err, FeedbackError::Unfit(e) if e.field == "score"),
        "{err:?}"
    );
    let err = writer
        .create_langsmith(
            FeedbackRequest {
                content_encoding: Some("gzip"),
                ..request("/langsmith/feedback")
            },
            Bytes::from_static(b"\x1f\x8b"),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&err, FeedbackError::Invalid(e) if e.field == "Content-Encoding"),
        "{err:?}"
    );

    // Feedback stored before its key's config can still be annotated.
    let before = FeedbackId::new_v7();
    writer
        .create_langsmith(
            request("/langsmith/feedback"),
            body(json!({"id": before.to_string(), "run_id": run.to_string(),
                        "key": "grade", "score": 7})),
        )
        .await
        .unwrap();
    h.pg.meta
        .feedback_configs()
        .put(&scope, "grade", &scale, false)
        .await
        .unwrap();
    let note: FeedbackUpdate = serde_json::from_value(json!({"comment": "kept"})).unwrap();
    let noted = writer.update(&scope, before, note).await.unwrap();
    assert_eq!(noted.score, Some(Score::Number(7.0)));
    let rescored: FeedbackUpdate = serde_json::from_value(json!({"score": 8})).unwrap();
    assert!(matches!(
        writer.update(&scope, before, rescored).await,
        Err(FeedbackError::Unfit(_))
    ));

    // PATCH: omitted keys unchanged; the result must still fit.
    let path = format!("/langsmith/feedback/{first}");
    let path: &'static str = Box::leak(path.into_boxed_str());
    let updated = writer
        .update_langsmith(request(path), first, body(json!({"score": 1})))
        .await
        .unwrap();
    assert_eq!(updated.score, Some(Score::Number(1.0)));
    assert_eq!(updated.comment, None, "the re-create cleared the comment");
    let err = writer
        .update_langsmith(request(path), first, body(json!({"score": 2})))
        .await
        .unwrap_err();
    assert!(matches!(err, FeedbackError::Unfit(_)), "{err:?}");
    let missing = FeedbackId::new_v7();
    assert!(matches!(
        writer
            .update_langsmith(request(path), missing, body(json!({"comment": "x"})))
            .await,
        Err(FeedbackError::NotFound)
    ));

    // orrery's API: a strict create, then a change and a delete.
    let mut summary = NewFeedback::new(FeedbackId::new_v7(), "f1");
    summary.project_id = Some(project);
    summary.score = Some(Score::Number(0.9));
    let summary = writer.create(&scope, summary).await.unwrap();
    let mut stray = NewFeedback::new(FeedbackId::new_v7(), "f1");
    stray.run_id = Some(RunId::new_v7());
    stray.project_id = Some(ProjectId::new_v7());
    assert!(matches!(
        writer.create(&scope, stray).await,
        Err(FeedbackError::UnknownProject)
    ));
    let comment: FeedbackUpdate = serde_json::from_value(json!({"comment": "fine"})).unwrap();
    let changed = writer.update(&scope, summary.id, comment).await.unwrap();
    assert_eq!(changed.comment.as_deref(), Some("fine"));
    let doomed = writer
        .create_langsmith(
            request("/langsmith/feedback"),
            body(
                json!({"id": FeedbackId::new_v7().to_string(), "run_id": run.to_string(),
                        "key": "helpfulness", "value": "yes"}),
            ),
        )
        .await
        .unwrap();
    writer.delete(&scope, doomed.id).await.unwrap();
    let gone = FeedbackId::new_v7();
    let gone_entry = writer
        .create_langsmith(
            request("/langsmith/feedback"),
            body(json!({"id": gone.to_string(), "run_id": run.to_string(), "key": "x"})),
        )
        .await
        .unwrap();
    let gone_path: &'static str = Box::leak(format!("/langsmith/feedback/{gone}").into_boxed_str());
    writer
        .delete_langsmith(request(gone_path), gone_entry.id)
        .await
        .unwrap();
    assert!(matches!(
        writer
            .delete_langsmith(request(gone_path), gone_entry.id)
            .await,
        Err(FeedbackError::NotFound)
    ));

    // Every accepted change was archived, in order; refused ones were not.
    let mut protocols = Vec::new();
    for key in h
        .blob
        .list_archive_segments(scope.workspace_id())
        .await
        .unwrap()
    {
        for record in h.blob.read_archive_segment(&key).await.unwrap() {
            protocols.push(record.envelope.protocol);
        }
    }
    protocols.sort_by_key(|p| p.as_str());
    let mut expected = vec![
        ArchiveProtocol::LangsmithFeedback,
        ArchiveProtocol::OrreryFeedback,
        ArchiveProtocol::LangsmithFeedback,
        ArchiveProtocol::LangsmithFeedback,
        ArchiveProtocol::LangsmithFeedbackUpdate,
        ArchiveProtocol::OrreryFeedback,
        ArchiveProtocol::OrreryFeedback,
        ArchiveProtocol::LangsmithFeedback,
        ArchiveProtocol::OrreryFeedback,
        ArchiveProtocol::LangsmithFeedback,
        ArchiveProtocol::LangsmithFeedbackDelete,
    ];
    let raw_feedback = expected
        .iter()
        .filter(|p| **p != ArchiveProtocol::OrreryFeedback)
        .count();
    expected.extend(std::iter::repeat_n(
        ArchiveProtocol::OrreryFeedback,
        raw_feedback,
    ));
    expected.sort_by_key(|p| p.as_str());
    assert_eq!(protocols, expected);

    // A replay into fresh tables writes the same rows.
    let fresh = TestClickHouse::create().await;
    let second = Ingest::start(
        IngestStores {
            storage: Arc::new(fresh.storage.clone()),
            meta: h.pg.meta.clone(),
            blob: h.blob.clone(),
            archive: Arc::clone(&h.archive),
        },
        IngestConfig::default(),
    );
    let report = second
        .replay_workspace(scope.workspace_id(), orrery_ingest::ReplayMode::InPlace)
        .await
        .unwrap();
    assert_eq!(report.written, 11, "{report:?}");
    assert_eq!(
        report
            .skipped
            .get("feedback is materialized in companion records"),
        Some(&7)
    );
    assert!(report.failed.is_empty(), "{report:?}");
    for id in [first, summary.id, doomed.id, gone] {
        let original = h.ch.storage.get_feedback(&scope, id).await.unwrap();
        let rebuilt = fresh.storage.get_feedback(&scope, id).await.unwrap();
        assert_eq!(rebuilt, original, "{id}");
        if let Some(original) = original {
            assert_eq!(rebuilt.unwrap().version, original.version);
        }
    }
    second.shutdown().await;
    fresh.drop().await;
    h.drop().await;
}
