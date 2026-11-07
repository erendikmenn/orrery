//! F-13: blob pointers and offloaded payloads: other versions are refused,
//! nothing decompresses past the pointer's size, and the hash is verified.

use std::str::FromStr as _;

use arbitrary::Unstructured;
use bytes::Bytes;
use orrery_blob::fuzzing::put;
use orrery_blob::{BlobError, BlobStore};
use orrery_core::ids::{EventId, ProjectId, RunId, TraceId, WorkspaceId, WorkspaceScope};
use orrery_core::run::{BlobPointer, OFFLOAD_THRESHOLD_BYTES, PayloadField, RunIdentity};
use orrery_core::time::Timestamp;

use crate::alloc::{mark, peak_since};

fn pointer_text(text: &str) {
    let Ok(pointer) = BlobPointer::from_str(text) else {
        return;
    };
    assert!(text.starts_with("orrery-blob:v1:"), "{text:?}");
    assert_eq!(pointer.to_string(), text.replacen(&size_text(text), &pointer.size_bytes().to_string(), 1));
    assert_eq!(BlobPointer::from_str(&pointer.to_string()).as_ref(), Ok(&pointer));
    let key = pointer.key();
    assert!(!key.is_empty() && !key.starts_with('/'));
    assert!(key.split('/').all(|s| !s.is_empty() && s != "." && s != ".."));
    assert!(!key.contains([':', '\\']));
    assert_eq!(pointer.blake3_hex().len(), 64);
    // A pointer as a stored JSON string reads back the same.
    let json = serde_json::to_string(&pointer).unwrap();
    assert_eq!(serde_json::from_str::<BlobPointer>(&json).unwrap(), pointer);
}

/// The size field as written (leading zeros included).
fn size_text(text: &str) -> String {
    text.split(':').nth(2).unwrap_or_default().to_owned()
}

fn identity(workspace: WorkspaceId) -> RunIdentity {
    let id = uuid::Uuid::from_u128(1);
    RunIdentity {
        workspace_id: workspace,
        project_id: ProjectId::from_uuid(id),
        trace_id: TraceId::from_uuid(id),
        run_id: RunId::from_uuid(id),
        start_time: Timestamp::from_micros(1_700_000_000_000_000),
    }
}

async fn payload(data: &[u8]) -> Option<()> {
    let mut u = Unstructured::new(data);
    let tweak: u8 = u.arbitrary().ok()?;
    let text = String::from_utf8_lossy(u.take_rest()).into_owned();
    if text.is_empty() {
        return None;
    }
    let long = text.repeat(OFFLOAD_THRESHOLD_BYTES / text.len() + 1);
    let store = BlobStore::in_memory();
    let workspace = WorkspaceId::from_uuid(uuid::Uuid::from_u128(2));
    let scope = WorkspaceScope::new(workspace);
    let stored = store
        .store_run_payload(
            &identity(workspace),
            EventId::from_uuid(uuid::Uuid::from_u128(3)),
            PayloadField::Inputs,
            long.clone(),
        )
        .await
        .unwrap();
    let pointer = stored.pointer.expect("offloaded");
    assert!(long.starts_with(&stored.text));
    assert_eq!(store.fetch_payload(&scope, &pointer).await.unwrap(), long);

    // Another workspace's reader.
    let foreign = WorkspaceScope::new(WorkspaceId::from_uuid(uuid::Uuid::from_u128(4)));
    assert!(matches!(
        store.fetch_payload(&foreign, &pointer).await,
        Err(BlobError::ForeignKey)
    ));

    // A pointer that disagrees with the blob on its size or hash.
    let size = pointer.size_bytes();
    let wrong_size = if tweak.is_multiple_of(2) {
        size - 1 - u64::from(tweak)
    } else {
        size + 1 + u64::from(tweak)
    };
    let shorter = BlobPointer::new(wrong_size, pointer.blake3_hex(), pointer.key()).unwrap();
    let start = mark();
    let outcome = store.fetch_payload(&scope, &shorter).await;
    let built = peak_since(start);
    assert!(matches!(outcome, Err(BlobError::Corrupt(_))), "{outcome:?}");
    // The read stops at the pointer's size: the blob and one buffer.
    assert!(built as u64 <= wrong_size * 3 + 1024 * 1024, "built {built}");
    let mut hash = pointer.blake3_hex().to_owned();
    let flipped = if hash.as_bytes()[0] == b'0' { "1" } else { "0" };
    hash.replace_range(..1, flipped);
    let other_hash = BlobPointer::new(size, hash, pointer.key()).unwrap();
    assert!(matches!(
        store.fetch_payload(&scope, &other_hash).await,
        Err(BlobError::Corrupt(_))
    ));

    // Bytes that are not this blob, under the pointer's key.
    put(&store, pointer.key(), Bytes::copy_from_slice(data)).await.unwrap();
    match store.fetch_payload(&scope, &pointer).await {
        Ok(text) => assert_eq!(text, long),
        Err(err) => assert!(matches!(err, BlobError::Corrupt(_)), "{err:?}"),
    }
    Some(())
}

pub fn run(data: &[u8]) {
    pointer_text(&String::from_utf8_lossy(data));
    crate::block_on(payload(data));
}
