//! B-2 local blob corruption and per-segment failure isolation.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use orrery_blob::archive::node_id;
use orrery_blob::{
    ArchiveConfig, ArchiveEnvelope, ArchiveProtocol, ArchiveRecord, ArchiveWriter, BlobError,
    BlobStore,
};
use orrery_core::ids::{
    EventId, ProjectId, RequestId, RunId, TraceId, WorkspaceId, WorkspaceScope,
};
use orrery_core::run::{PayloadField, RunIdentity};
use orrery_core::time::Timestamp;

fn time(text: &str) -> Timestamp {
    Timestamp::parse(text).unwrap()
}

fn record(workspace: WorkspaceId, received_at: Timestamp, body: Bytes) -> ArchiveRecord {
    ArchiveRecord {
        envelope: ArchiveEnvelope {
            request_id: RequestId::new_v7(),
            received_at,
            workspace_id: workspace,
            protocol: ArchiveProtocol::LangsmithBatch,
            path: "/runs/batch".into(),
            content_type: Some("application/json".into()),
            content_encoding: None,
            project_hint: None,
            seq_base: 1,
            seq_count: 1,
            mapping_rules: 1,
            rejected_feedback: vec![],
            feedback_materialized: false,
            redacted_keys: Vec::new(),
            scrubbed_ops: Vec::new(),
            scrubbed: false,
        },
        body,
    }
}

fn config() -> ArchiveConfig {
    ArchiveConfig {
        node: "acceptance".into(),
        max_group_records: 1,
        flush_interval: Duration::from_millis(5),
        ..ArchiveConfig::default()
    }
}

#[test]
fn acceptance_archive_node_names_cannot_escape_key_components() {
    for input in [
        "",
        "../UPPER/with spaces",
        "İ😊",
        &"A".repeat(64),
        &"a".repeat(63),
    ] {
        let node = node_id(Some(input));
        assert!((1..=63).contains(&node.len()));
        assert!(
            node.bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        );
        assert!(!node.contains('/'));
    }
    assert_eq!(node_id(Some(&"a".repeat(63))), "a".repeat(63));
    assert_eq!(node_id(Some(&"a".repeat(64))), "a".repeat(63));
}

#[tokio::test]
async fn acceptance_payload_read_verifies_valid_data_and_refuses_swapped_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let store = BlobStore::open(&url::Url::from_directory_path(dir.path()).unwrap())
        .await
        .unwrap();
    let workspace = WorkspaceId::new_v7();
    let scope = WorkspaceScope::new(workspace);
    let id = RunIdentity {
        workspace_id: workspace,
        project_id: ProjectId::new_v7(),
        trace_id: TraceId::new_v7(),
        run_id: RunId::new_v7(),
        start_time: time("2026-01-01T00:30:00+01:00"),
    };
    let text = serde_json::to_string(&"é".repeat(40_000)).unwrap();
    let payload = store
        .store_run_payload(&id, EventId::new_v7(), PayloadField::Inputs, text.clone())
        .await
        .unwrap();
    let pointer = payload.pointer.unwrap();
    assert!(pointer.key().contains("/2025/12/31/"));
    assert!(!pointer.key().contains("/2026/01/01/"));
    assert_eq!(store.fetch_payload(&scope, &pointer).await.unwrap(), text);
    assert_eq!(pointer.size_bytes(), u64::try_from(text.len()).unwrap());
    assert_eq!(
        pointer.blake3_hex(),
        blake3::hash(text.as_bytes()).to_hex().as_str()
    );
    let original = std::fs::read(dir.path().join(pointer.key())).unwrap();
    // Valid zstd of the same byte length is still the wrong value.
    let replacement = serde_json::to_string(&"à".repeat(40_000)).unwrap();
    assert_eq!(replacement.len(), text.len());
    std::fs::write(
        dir.path().join(pointer.key()),
        zstd::encode_all(replacement.as_bytes(), 3).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        store.fetch_payload(&scope, &pointer).await,
        Err(BlobError::Corrupt(_))
    ));
    std::fs::write(dir.path().join(pointer.key()), original).unwrap();
    assert_eq!(store.fetch_payload(&scope, &pointer).await.unwrap(), text);
}

#[tokio::test]
async fn acceptance_failed_archive_hour_does_not_fail_other_hours_or_workspaces() {
    let dir = tempfile::tempdir().unwrap();
    let store = BlobStore::open(&url::Url::from_directory_path(dir.path()).unwrap())
        .await
        .unwrap();
    let a = WorkspaceId::new_v7();
    let b = WorkspaceId::new_v7();
    let day = dir.path().join(format!("archive/v1/{a}/2026/10/27"));
    std::fs::create_dir_all(&day).unwrap();
    // A file in place of this hour's directory makes only its puts fail.
    std::fs::write(day.join("10"), b"blocked hour").unwrap();
    let writer = ArchiveWriter::start(store.clone(), config());
    let bad = record(
        a,
        time("2026-10-27T10:00:00Z"),
        Bytes::from_static(b"bad-hour"),
    );
    let other_hour = record(
        a,
        time("2026-10-27T11:00:00Z"),
        Bytes::from_static(b"good-hour"),
    );
    let other_workspace = record(
        b,
        time("2026-10-27T10:00:00Z"),
        Bytes::from_static(b"good-workspace"),
    );
    let (failed, hour, workspace) = tokio::join!(
        writer.append(bad),
        writer.append(other_hour.clone()),
        writer.append(other_workspace.clone())
    );
    assert!(matches!(failed, Err(BlobError::Unavailable { .. })));
    let hour = hour.unwrap();
    let workspace = workspace.unwrap();
    assert_eq!(
        store.read_archive_segment(&hour.segment_key).await.unwrap(),
        [other_hour]
    );
    assert_eq!(
        store
            .read_archive_segment(&workspace.segment_key)
            .await
            .unwrap(),
        [other_workspace]
    );
    assert_eq!(
        store.list_archive_segments(a).await.unwrap(),
        [hour.segment_key.to_string()]
    );
    assert_eq!(
        store.list_archive_segments(b).await.unwrap(),
        [workspace.segment_key.to_string()]
    );
    assert_eq!(std::fs::read(day.join("10")).unwrap(), b"blocked hour");
    assert_eq!(writer.shutdown().await, 0);
}

#[tokio::test]
async fn acceptance_archive_retries_are_new_complete_segments_without_overwrite() {
    let dir = tempfile::tempdir().unwrap();
    let store = BlobStore::open(&url::Url::from_directory_path(dir.path()).unwrap())
        .await
        .unwrap();
    let writer = Arc::new(ArchiveWriter::start(store.clone(), config()));
    let workspace = WorkspaceId::new_v7();
    let body = Bytes::from(vec![17; 256 * 1024]);
    let original = record(workspace, time("2026-10-27T10:00:00Z"), body);
    let first = writer.append(original.clone()).await.unwrap();
    let original_bytes = std::fs::read(dir.path().join(first.segment_key.as_ref())).unwrap();
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..12 {
        let writer = Arc::clone(&writer);
        let retry = original.clone();
        tasks.spawn(async move { writer.append(retry).await.unwrap() });
    }
    let mut observed = BTreeSet::new();
    // Read each key while the writes run: listed final names must always decode.
    loop {
        for key in store.list_archive_segments(workspace).await.unwrap() {
            assert_eq!(
                store.read_archive_segment(&key).await.unwrap(),
                std::slice::from_ref(&original)
            );
            observed.insert(key);
        }
        if tasks.is_empty() {
            break;
        }
        if let Some(result) = tasks.join_next().await {
            let archived = result.unwrap();
            assert_ne!(archived.segment_key, first.segment_key);
        }
    }
    let keys = store.list_archive_segments(workspace).await.unwrap();
    assert_eq!(keys.len(), 13);
    assert_eq!(keys.iter().collect::<BTreeSet<_>>().len(), 13);
    assert_eq!(observed.len(), 13);
    assert_eq!(
        std::fs::read(dir.path().join(first.segment_key.as_ref())).unwrap(),
        original_bytes
    );
    for key in keys {
        let filename = key.rsplit('/').next().unwrap();
        let uuid = uuid::Uuid::parse_str(
            filename
                .strip_prefix("acceptance-")
                .unwrap()
                .strip_suffix(".seg.zst")
                .unwrap(),
        )
        .unwrap();
        assert_eq!(uuid.get_version_num(), 7);
    }
    assert_eq!(writer.shutdown().await, 0);
}
