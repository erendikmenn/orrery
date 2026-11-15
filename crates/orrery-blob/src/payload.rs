//! Payload offload (`docs/contracts/data-model.md` sections 8.1 to 8.3).
//!
//! A payload field is canonical JSON text. Up to
//! [`OFFLOAD_THRESHOLD_BYTES`] it stays inline; above, the full text is
//! written zstd-compressed under a workspace- and date-partitioned key, and
//! the event keeps a preview (the first [`OFFLOAD_PREVIEW_BYTES`], cut on a
//! character boundary) and an `orrery-blob:v1` pointer carrying the size
//! and BLAKE3 hash of the uncompressed text. Reading an offloaded value
//! back checks the workspace, the size and the hash, and never decompresses
//! more than the pointer says.

use std::io::Read as _;

use bytes::Bytes;
use orrery_core::ids::{DatasetId, EventId, ExampleId, WorkspaceScope};
use orrery_core::run::{
    BlobPointer, OFFLOAD_PREVIEW_BYTES, OFFLOAD_THRESHOLD_BYTES, Payload, PayloadField,
    RunIdentity, truncate_utf8,
};

use crate::error::BlobError;
use crate::keys::{self, ExampleField};
use crate::store::BlobStore;

/// The zstd level of offloaded payloads: fast, and JSON compresses well
/// at it.
const COMPRESSION_LEVEL: i32 = 3;

/// The largest payload that [`BlobStore::fetch_payload`] reads back, so a
/// corrupt pointer cannot make it allocate without bound.
pub const MAX_FETCH_BYTES: u64 = 256 * 1024 * 1024;

/// An offloaded payload ready to be written.
struct Encoded {
    compressed: Vec<u8>,
    pointer: BlobPointer,
    preview: String,
}

/// Hashes and compresses `text` (CPU work, run on the blocking pool).
fn encode(text: &str, key: String) -> Result<Encoded, BlobError> {
    let hash = blake3::hash(text.as_bytes());
    let compressed = zstd::bulk::compress(text.as_bytes(), COMPRESSION_LEVEL)
        .map_err(|_| BlobError::Internal("zstd compression failed"))?;
    let size = u64::try_from(text.len()).map_err(|_| BlobError::Internal("size overflow"))?;
    let pointer = BlobPointer::new(size, hash.to_hex().as_str(), key)
        .map_err(|_| BlobError::Internal("generated an invalid blob pointer"))?;
    Ok(Encoded {
        compressed,
        pointer,
        preview: truncate_utf8(text, OFFLOAD_PREVIEW_BYTES).to_owned(),
    })
}

/// Decompresses and verifies an offloaded payload against its pointer.
fn decode(compressed: &[u8], pointer: &BlobPointer) -> Result<String, BlobError> {
    let expected = pointer.size_bytes();
    let capacity = usize::try_from(expected).map_err(|_| BlobError::TooLarge {
        limit: MAX_FETCH_BYTES,
    })?;
    let mut text = Vec::with_capacity(capacity);
    let decoder =
        zstd::stream::Decoder::new(compressed).map_err(|_| BlobError::Corrupt("not zstd"))?;
    // One byte more than expected tells a longer blob from an exact one.
    decoder
        .take(expected.saturating_add(1))
        .read_to_end(&mut text)
        .map_err(|_| BlobError::Corrupt("invalid zstd stream"))?;
    if u64::try_from(text.len()).ok() != Some(expected) {
        return Err(BlobError::Corrupt("size differs from the pointer"));
    }
    if blake3::hash(&text).to_hex().as_str() != pointer.blake3_hex() {
        return Err(BlobError::Corrupt("hash differs from the pointer"));
    }
    String::from_utf8(text).map_err(|_| BlobError::Corrupt("not UTF-8"))
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, BlobError> + Send + 'static,
) -> Result<T, BlobError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| BlobError::Internal("a blocking task failed"))?
}

impl BlobStore {
    /// The stored form of a run payload field: the text itself up to the
    /// threshold, else an offloaded blob under
    /// `payloads/{workspace}/{yyyy}/{mm}/{dd}/{run}/{event}/{field}.json.zst`
    /// with a preview and a pointer. `canonical_json` must be canonical
    /// JSON text (data model 4.1).
    pub async fn store_run_payload(
        &self,
        identity: &RunIdentity,
        event_id: EventId,
        field: PayloadField,
        canonical_json: String,
    ) -> Result<Payload, BlobError> {
        if !Payload::must_offload(canonical_json.len()) {
            return Ok(Payload::inline(canonical_json));
        }
        let key = keys::payload_key(identity, event_id, field);
        self.offload(canonical_json, key).await
    }

    /// [`BlobStore::store_run_payload`] for a replay into fresh tables:
    /// offloaded under `replays/{replay}/payloads/...`, so it can never
    /// overwrite a blob the live tables point to (its key holds the event
    /// id, and its pointer the old size and hash).
    pub async fn store_replayed_run_payload(
        &self,
        replay: uuid::Uuid,
        identity: &RunIdentity,
        event_id: EventId,
        field: PayloadField,
        canonical_json: String,
    ) -> Result<Payload, BlobError> {
        if !Payload::must_offload(canonical_json.len()) {
            return Ok(Payload::inline(canonical_json));
        }
        let key = keys::replay_payload_key(replay, identity, event_id, field);
        self.offload(canonical_json, key).await
    }

    /// The stored form of an example's `inputs` or `outputs`, offloaded
    /// like run payloads under
    /// `examples/{workspace}/{dataset}/{example}/{upload}/{field}.json.zst`
    /// (`upload` is the write request's id).
    pub async fn store_example_payload(
        &self,
        scope: &WorkspaceScope,
        dataset_id: DatasetId,
        example_id: ExampleId,
        upload: uuid::Uuid,
        field: ExampleField,
        canonical_json: String,
    ) -> Result<Payload, BlobError> {
        if !Payload::must_offload(canonical_json.len()) {
            return Ok(Payload::inline(canonical_json));
        }
        let key = keys::example_payload_key(scope, dataset_id, example_id, upload, field);
        self.offload(canonical_json, key).await
    }

    async fn offload(&self, text: String, key: String) -> Result<Payload, BlobError> {
        debug_assert!(text.len() > OFFLOAD_THRESHOLD_BYTES);
        let encoded = blocking(move || encode(&text, key)).await?;
        self.put(encoded.pointer.key(), Bytes::from(encoded.compressed))
            .await?;
        Ok(Payload::offloaded(encoded.preview, encoded.pointer))
    }

    /// The full text of an offloaded payload of the workspace of `scope`.
    /// Fails with [`BlobError::ForeignKey`] for another workspace's
    /// pointer, and with [`BlobError::Corrupt`] when the blob does not
    /// match the pointer's size or hash.
    pub async fn fetch_payload(
        &self,
        scope: &WorkspaceScope,
        pointer: &BlobPointer,
    ) -> Result<String, BlobError> {
        if !keys::belongs_to(pointer.key(), scope) {
            return Err(BlobError::ForeignKey);
        }
        if pointer.size_bytes() > MAX_FETCH_BYTES {
            return Err(BlobError::TooLarge {
                limit: MAX_FETCH_BYTES,
            });
        }
        // Incompressible input grows by a few bytes per 128 KiB block.
        let limit = pointer.size_bytes() + pointer.size_bytes() / 64 + 1024;
        let text = match self.get(pointer.key(), limit).await {
            Ok(compressed) => {
                let checked = pointer.clone();
                blocking(move || decode(&compressed, &checked)).await
            }
            // This bound comes from an already accepted pointer, not a
            // request limit: a larger stored object cannot be its payload.
            Err(BlobError::TooLarge { .. }) => Err(BlobError::Corrupt(
                "compressed size exceeds the pointer's bound",
            )),
            Err(error) => return Err(error),
        };
        if let Err(BlobError::Corrupt(check)) = &text {
            // The pointer, never the bytes (K1).
            tracing::error!(
                blob_key = pointer.key(),
                recorded_bytes = pointer.size_bytes(),
                check,
                "an offloaded payload failed its integrity check"
            );
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use orrery_core::ids::{ProjectId, RunId, TraceId, WorkspaceId};
    use orrery_core::time::Timestamp;

    use super::*;

    fn identity(workspace: WorkspaceId) -> RunIdentity {
        RunIdentity {
            workspace_id: workspace,
            project_id: ProjectId::new_v7(),
            trace_id: TraceId::new_v7(),
            run_id: RunId::new_v7(),
            start_time: Timestamp::parse("2026-10-27T17:44:24.932410Z").unwrap(),
        }
    }

    /// A JSON string value of exactly `len` bytes of text, with multi-byte
    /// characters so the preview cut is tested.
    fn json_of_len(len: usize) -> String {
        let mut text = String::from("{\"t\":\"");
        while text.len() + 2 < len {
            let room = len - 2 - text.len();
            text.push(if room >= 2 && text.len() % 7 == 0 {
                'é'
            } else {
                'a'
            });
        }
        text.push_str("\"}");
        text
    }

    #[tokio::test]
    async fn small_payloads_stay_inline() {
        let store = BlobStore::in_memory();
        let id = identity(WorkspaceId::new_v7());
        let text = json_of_len(OFFLOAD_THRESHOLD_BYTES);
        assert_eq!(text.len(), OFFLOAD_THRESHOLD_BYTES);
        let payload = store
            .store_run_payload(&id, EventId::new_v7(), PayloadField::Inputs, text.clone())
            .await
            .unwrap();
        assert_eq!(payload, Payload::inline(text));
    }

    #[test]
    fn the_fetch_limit_is_256_mib() {
        assert_eq!(MAX_FETCH_BYTES, 268_435_456);
    }

    #[tokio::test]
    async fn large_payloads_are_offloaded_with_a_preview_and_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let store = BlobStore::open(&url::Url::from_directory_path(dir.path()).unwrap())
            .await
            .unwrap();
        let workspace = WorkspaceId::new_v7();
        let id = identity(workspace);
        let event = EventId::new_v7();
        let text = json_of_len(OFFLOAD_THRESHOLD_BYTES + 1);
        let payload = store
            .store_run_payload(&id, event, PayloadField::Outputs, text.clone())
            .await
            .unwrap();
        let pointer = payload.pointer.clone().unwrap();
        assert_eq!(pointer.size_bytes(), u64::try_from(text.len()).unwrap());
        assert_eq!(
            pointer.blake3_hex(),
            blake3::hash(text.as_bytes()).to_hex().as_str()
        );
        assert_eq!(
            pointer.key(),
            keys::payload_key(&id, event, PayloadField::Outputs)
        );
        assert!(payload.text.len() <= OFFLOAD_PREVIEW_BYTES);
        assert!(payload.text.len() > OFFLOAD_PREVIEW_BYTES - 4);
        assert!(text.starts_with(&payload.text));
        // Compressed on disk.
        let on_disk = std::fs::read(dir.path().join(pointer.key())).unwrap();
        assert!(on_disk.len() < text.len() / 4);

        let scope = WorkspaceScope::new(workspace);
        assert_eq!(store.fetch_payload(&scope, &pointer).await.unwrap(), text);
        // Another workspace cannot read it, even with the pointer.
        let other = WorkspaceScope::new(WorkspaceId::new_v7());
        assert!(matches!(
            store.fetch_payload(&other, &pointer).await,
            Err(BlobError::ForeignKey)
        ));
    }

    #[tokio::test]
    async fn example_payloads_use_their_own_keys() {
        let store = BlobStore::in_memory();
        let scope = WorkspaceScope::new(WorkspaceId::new_v7());
        let dataset = DatasetId::new_v7();
        let example = ExampleId::new_v7();
        let upload = uuid::Uuid::now_v7();
        let text = json_of_len(100_000);
        let payload = store
            .store_example_payload(
                &scope,
                dataset,
                example,
                upload,
                ExampleField::Inputs,
                text.clone(),
            )
            .await
            .unwrap();
        let pointer = payload.pointer.unwrap();
        assert_eq!(
            pointer.key(),
            keys::example_payload_key(&scope, dataset, example, upload, ExampleField::Inputs)
        );
        assert_eq!(store.fetch_payload(&scope, &pointer).await.unwrap(), text);
    }

    #[tokio::test]
    async fn blobs_that_differ_from_their_pointer_are_corrupt() {
        let store = BlobStore::in_memory();
        let workspace = WorkspaceId::new_v7();
        let scope = WorkspaceScope::new(workspace);
        let id = identity(workspace);
        let text = json_of_len(70_000);
        let pointer = store
            .store_run_payload(&id, EventId::new_v7(), PayloadField::Extra, text.clone())
            .await
            .unwrap()
            .pointer
            .unwrap();

        let wrong_size = BlobPointer::new(
            pointer.size_bytes() - 1,
            pointer.blake3_hex(),
            pointer.key(),
        )
        .unwrap();
        assert!(matches!(
            store.fetch_payload(&scope, &wrong_size).await,
            Err(BlobError::Corrupt(_))
        ));
        let wrong_hash =
            BlobPointer::new(pointer.size_bytes(), "0".repeat(64), pointer.key()).unwrap();
        assert!(matches!(
            store.fetch_payload(&scope, &wrong_hash).await,
            Err(BlobError::Corrupt(_))
        ));
        // A blob that is not zstd at all.
        store
            .put(pointer.key(), Bytes::from_static(b"not compressed"))
            .await
            .unwrap();
        assert!(matches!(
            store.fetch_payload(&scope, &pointer).await,
            Err(BlobError::Corrupt(_))
        ));
        // A decompression bomb: a small blob that inflates far beyond its
        // pointer is cut off at the pointer's size.
        let bomb = zstd::bulk::compress(&vec![b'a'; 5_000_000], 3).unwrap();
        store.put(pointer.key(), Bytes::from(bomb)).await.unwrap();
        assert!(matches!(
            store.fetch_payload(&scope, &pointer).await,
            Err(BlobError::Corrupt("size differs from the pointer"))
        ));
        // CWE-393 / K1 / C-S3-04: an impossible stored extent is corruption,
        // not an oversized request. Keep the pointer's read bound.
        let oversized = pointer.size_bytes() + pointer.size_bytes() / 64 + 1025;
        store
            .put(
                pointer.key(),
                Bytes::from(vec![0; usize::try_from(oversized).unwrap()]),
            )
            .await
            .unwrap();
        let error = store.fetch_payload(&scope, &pointer).await.unwrap_err();
        assert!(matches!(&error, BlobError::Corrupt(_)), "{error:?}");
        assert_eq!(
            orrery_core::error::HasErrorCode::error_code(&error).http_status(),
            502
        );
        let missing =
            BlobPointer::new(1, pointer.blake3_hex(), format!("{}x", pointer.key())).unwrap();
        assert!(matches!(
            store.fetch_payload(&scope, &missing).await,
            Err(BlobError::NotFound)
        ));
        let huge =
            BlobPointer::new(MAX_FETCH_BYTES + 1, pointer.blake3_hex(), pointer.key()).unwrap();
        assert!(matches!(
            store.fetch_payload(&scope, &huge).await,
            Err(BlobError::TooLarge { .. })
        ));
    }
}
