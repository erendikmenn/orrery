//! F-13: blob pointers and offloaded payloads: other versions are refused,
//! nothing decompresses past the pointer's size, and the hash is verified.

use std::str::FromStr as _;
use std::sync::OnceLock;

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

/// How much the bomb frame decompresses to: far past any pointer, and past
/// every allowance below, so a read that does not stop at the pointer fails.
const BOMB_BYTES: usize = 8 * 1024 * 1024;

/// What decoding holds besides the pointer's text: the decoder's buffers.
const DECODE_SLACK: usize = 1024 * 1024;

/// The frame of the bomb: compressed once per process, it is only read here.
fn bomb() -> &'static [u8] {
    static BOMB: OnceLock<Vec<u8>> = OnceLock::new();
    BOMB.get_or_init(|| zstd::bulk::compress(&vec![0; BOMB_BYTES], 3).unwrap())
}

/// A blob that expands past the pointer's size is refused without building
/// more than the pointer names.
async fn expands_past_pointer(
    store: &BlobStore,
    scope: &WorkspaceScope,
    key: &str,
    hash: &str,
    frame: Bytes,
    size: u64,
) {
    let pointer = BlobPointer::new(size, hash, key).unwrap();
    put(store, key, frame).await.unwrap();
    let start = mark();
    let outcome = store.fetch_payload(scope, &pointer).await;
    let built = peak_since(start);
    // A frame larger than a blob of this pointer can be is refused unread.
    assert!(
        matches!(outcome, Err(BlobError::Corrupt(_) | BlobError::TooLarge { .. })),
        "{outcome:?}"
    );
    assert!(built as u64 <= size * 3 + DECODE_SLACK as u64, "built {built} for a pointer of {size} bytes");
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

    // Bytes that are not this blob, under the pointer's key: whatever they
    // decode to stops at the pointer's size.
    put(&store, pointer.key(), Bytes::copy_from_slice(data)).await.unwrap();
    let start = mark();
    let outcome = store.fetch_payload(&scope, &pointer).await;
    let built = peak_since(start);
    assert!(built as u64 <= size * 3 + DECODE_SLACK as u64, "built {built} for {size} bytes");
    match outcome {
        Ok(text) => assert_eq!(text, long),
        Err(err) => assert!(matches!(err, BlobError::Corrupt(_)), "{err:?}"),
    }

    // A frame that decompresses past its pointer's size, built from the input
    // so the fuzzer sees decode, and a bomb much larger than any allowance.
    let hash = pointer.blake3_hex();
    let longer = long.repeat(8);
    let frame = Bytes::from(zstd::bulk::compress(longer.as_bytes(), 3).unwrap());
    expands_past_pointer(&store, &scope, pointer.key(), hash, frame, size).await;
    let small = 1 + u64::from(tweak);
    let frame = Bytes::from_static(bomb());
    expands_past_pointer(&store, &scope, pointer.key(), hash, frame, small).await;
    Some(())
}

pub fn run(data: &[u8]) {
    pointer_text(&String::from_utf8_lossy(data));
    crate::block_on(payload(data));
}
