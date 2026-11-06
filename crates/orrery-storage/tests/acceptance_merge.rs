//! B-2 stale-event controls with literal expectations against ClickHouse.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

mod common;

use std::collections::BTreeMap;

use common::{TestDb, at, event, identity, root, scope};
use orrery_core::ids::{EventId, RunId, WorkspaceScope};
use orrery_core::run::{
    BlobPointer, EventKind, Payload, RunDetail, RunEvent, RunFields, RunStatus,
};
use orrery_storage::{Storage as _, WriteBatch};

async fn write(db: &TestDb, scope: WorkspaceScope, event: RunEvent) -> RunDetail {
    let id = event.identity.run_id;
    db.storage
        .write(WriteBatch::of_events(scope, vec![event]))
        .await
        .unwrap();
    db.storage.get_run(&scope, id, None).await.unwrap().unwrap()
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_stale_and_null_fields_cannot_undo_end_or_empty_values() {
    let db = TestDb::new().await;
    let scope = scope();
    let (trace, run) = root();
    let id = identity(scope, trace, run, at(0));
    let ended = event(
        id,
        EventKind::End,
        1,
        at(5),
        RunFields {
            name: Some("end wins".into()),
            end_time: Some(at(5)),
            outputs: Some(Payload::inline(r#"{"answer":2}"#)),
            tags: Some(vec!["old".into()]),
            metadata: Some(BTreeMap::from([("old".into(), "value".into())])),
            ..RunFields::default()
        },
    );
    let visible = write(&db, scope, ended).await;
    assert_eq!(visible.summary.status, RunStatus::Success);
    assert!(!visible.has_start);
    let after_start = write(
        &db,
        scope,
        event(
            id,
            EventKind::Start,
            100,
            at(6),
            RunFields {
                name: Some("late start must lose".into()),
                inputs: Some(Payload::inline(r#"{"question":1}"#)),
                ..RunFields::default()
            },
        ),
    )
    .await;
    assert!(after_start.has_start);
    assert_eq!(after_start.summary.name.as_deref(), Some("end wins"));
    assert_eq!(after_start.summary.status, RunStatus::Success);
    assert_eq!(after_start.outputs.unwrap().text, r#"{"answer":2}"#);
    assert_eq!(after_start.inputs.unwrap().text, r#"{"question":1}"#);
    let cleared = write(
        &db,
        scope,
        event(
            id,
            EventKind::Update,
            2,
            at(10),
            RunFields {
                name: Some(String::new()),
                tags: Some(vec![]),
                metadata: Some(BTreeMap::new()),
                ..RunFields::default()
            },
        ),
    )
    .await;
    assert_eq!(cleared.summary.name.as_deref(), Some(""));
    assert!(cleared.summary.tags.is_empty());
    assert!(cleared.summary.metadata.is_empty());
    let nulls = write(
        &db,
        scope,
        event(id, EventKind::Update, 3, at(11), RunFields::default()),
    )
    .await;
    assert_eq!(nulls.summary.name.as_deref(), Some(""));
    assert!(nulls.summary.tags.is_empty());
    assert_eq!(nulls.summary.end_time, Some(at(5)));
    assert_eq!(nulls.outputs.unwrap().text, r#"{"answer":2}"#);
    // A stale event loses where newer values exist, but wins an older
    // field independently; it must not be discarded as a whole event.
    let mut stale = event(
        id,
        EventKind::Update,
        u64::MAX,
        at(12),
        RunFields {
            name: Some("stale".into()),
            tags: Some(vec!["stale".into()]),
            metadata: Some(BTreeMap::from([("stale".into(), "value".into())])),
            inputs: Some(Payload::inline(r#"{"question":4}"#)),
            outputs: Some(Payload::inline(r#"{"answer":4}"#)),
            ..RunFields::default()
        },
    );
    stale.event_time = at(4);
    let final_run = write(&db, scope, stale).await;
    assert_eq!(final_run.summary.name.as_deref(), Some(""));
    assert!(final_run.summary.tags.is_empty());
    assert!(final_run.summary.metadata.is_empty());
    assert_eq!(final_run.inputs.unwrap().text, r#"{"question":4}"#);
    assert_eq!(final_run.outputs.unwrap().text, r#"{"answer":2}"#);
    assert_eq!(final_run.summary.end_time, Some(at(5)));
    assert_eq!(final_run.summary.status, RunStatus::Success);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_late_end_corrections_cannot_clear_completion_or_parent() {
    let db = TestDb::new().await;
    let scope = scope();
    let (trace, _) = root();
    let id = identity(scope, trace, RunId::new_v7(), at(0));
    let parent = RunId::new_v7();
    let open = write(
        &db,
        scope,
        event(
            id,
            EventKind::Start,
            1,
            at(0),
            RunFields {
                parent_run_id: Some(parent),
                name: Some("child".into()),
                ..RunFields::default()
            },
        ),
    )
    .await;
    assert_eq!(open.summary.status, RunStatus::Pending);
    assert!(!open.summary.is_root);
    for (sequence, end_time, expected) in [(2, at(5), at(5)), (3, at(7), at(7)), (4, at(6), at(7))]
    {
        let read = write(
            &db,
            scope,
            event(
                id,
                EventKind::End,
                sequence,
                at(10),
                RunFields {
                    end_time: Some(end_time),
                    ..RunFields::default()
                },
            ),
        )
        .await;
        assert_eq!(read.summary.end_time, Some(expected));
        assert_eq!(read.summary.status, RunStatus::Success);
        assert_eq!(read.summary.parent_run_id, Some(parent));
        assert!(!read.summary.is_root);
    }
    let corrected = write(
        &db,
        scope,
        event(
            id,
            EventKind::Update,
            5,
            at(15),
            RunFields {
                outputs: Some(Payload::inline(r#"{"late":true}"#)),
                ..RunFields::default()
            },
        ),
    )
    .await;
    assert_eq!(corrected.outputs.unwrap().text, r#"{"late":true}"#);
    assert_eq!(corrected.summary.end_time, Some(at(7)));
    assert_eq!(corrected.summary.status, RunStatus::Success);
    assert_eq!(corrected.summary.parent_run_id, Some(parent));
    assert!(!corrected.summary.is_root);
    let failed = write(
        &db,
        scope,
        event(
            id,
            EventKind::Update,
            6,
            at(16),
            RunFields {
                error: Some(Payload::inline(r#""failure""#)),
                ..RunFields::default()
            },
        ),
    )
    .await;
    assert_eq!(failed.summary.status, RunStatus::Error);
    let null_error = write(
        &db,
        scope,
        event(id, EventKind::Update, 7, at(17), RunFields::default()),
    )
    .await;
    assert_eq!(null_error.summary.status, RunStatus::Error);
    assert_eq!(null_error.error.unwrap().text, r#""failure""#);
    assert_eq!(null_error.summary.end_time, Some(at(7)));
    assert_eq!(null_error.summary.parent_run_id, Some(parent));
    assert!(!null_error.summary.is_root);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_merge_ties_and_old_blob_pointers_cannot_override_newer_values() {
    let db = TestDb::new().await;
    let scope = scope();
    let (trace, run) = root();
    let id = identity(scope, trace, run, at(0));
    let blob = Payload::offloaded(
        "old preview",
        BlobPointer::new(
            70_000,
            "a".repeat(64),
            format!("payloads/{}/old.json.zst", scope.workspace_id()),
        )
        .unwrap(),
    );
    let first = write(
        &db,
        scope,
        event(
            id,
            EventKind::Start,
            1,
            at(0),
            RunFields {
                inputs: Some(blob.clone()),
                ..RunFields::default()
            },
        ),
    )
    .await;
    assert!(first.inputs.unwrap().pointer.is_some());
    for (phase, sequence, label, expected) in [
        (EventKind::End, 2, "end", "end"),
        (EventKind::Update, 999, "update must lose", "end"),
        (EventKind::Start, 1000, "start must lose", "end"),
    ] {
        let mut candidate = event(
            id,
            phase,
            sequence,
            at(5),
            RunFields {
                name: Some(label.into()),
                inputs: Some(Payload::inline(r#"{"new":true}"#)),
                ..RunFields::default()
            },
        );
        candidate.event_time = at(5);
        let read = write(&db, scope, candidate).await;
        assert_eq!(read.summary.name.as_deref(), Some(expected));
        assert_eq!(read.inputs.as_ref().unwrap().text, r#"{"new":true}"#);
        assert_eq!(read.inputs.unwrap().pointer, None);
    }
    let mut higher_id = event(
        id,
        EventKind::End,
        2,
        at(6),
        RunFields {
            name: Some("greater id".into()),
            ..RunFields::default()
        },
    );
    higher_id.event_time = at(5);
    higher_id.event_id = EventId::from_bytes([255; 16]);
    let read = write(&db, scope, higher_id.clone()).await;
    assert_eq!(read.summary.name.as_deref(), Some("greater id"));
    let mut lower_id = higher_id;
    lower_id.event_id = EventId::from_bytes([0; 16]);
    lower_id.fields.name = Some("lower id must lose".into());
    lower_id.fields.inputs = Some(blob);
    // Equal merge key except event ID: replaying a lower ID cannot restore
    // its stale pointer or replace a higher ID's independently set name.
    let read = write(&db, scope, lower_id).await;
    assert_eq!(read.summary.name.as_deref(), Some("greater id"));
    // The old pointer loses to the original end at equal seq and time.
    assert_eq!(read.inputs.as_ref().unwrap().text, r#"{"new":true}"#);
    assert_eq!(read.inputs.unwrap().pointer, None);
    let mut later_time = event(
        id,
        EventKind::Start,
        0,
        at(7),
        RunFields {
            name: Some("later time".into()),
            ..RunFields::default()
        },
    );
    later_time.event_time = at(6);
    assert_eq!(
        write(&db, scope, later_time).await.summary.name.as_deref(),
        Some("later time")
    );
    db.drop().await;
}
