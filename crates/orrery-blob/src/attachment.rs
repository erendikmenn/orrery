//! Attachments (`docs/contracts/data-model.md` sections 8.1 and 8.3).
//!
//! Attachment bytes always live in the blob store, stored as received
//! (no compression: they are often already compressed media). They are
//! written as a stream, so an upload never has to fit in memory: up to
//! [`ATTACHMENT_BUFFER_BYTES`] is buffered and written with one request,
//! larger ones become a multipart upload of parts of that size, a few in
//! flight at once. The BLAKE3 hash and size are computed on the way.
//!
//! An upload that is dropped or aborted before [`AttachmentWriter::finish`]
//! leaves nothing readable behind: local staging files are removed and S3
//! multipart uploads are aborted (a bucket lifecycle rule should still
//! expire incomplete multipart uploads that a crash leaves behind).

use bytes::Bytes;
use futures_util::StreamExt as _;
use futures_util::stream::BoxStream;
use object_store::buffered::BufWriter;
use orrery_core::ids::{DatasetId, EventId, ExampleId, WorkspaceScope};
use orrery_core::run::{Attachment, RunIdentity};
use tokio::io::AsyncWriteExt as _;
use uuid::Uuid;

use crate::error::BlobError;
use crate::keys;
use crate::store::{BlobStore, path};

/// Bytes buffered per upload request (and the multipart part size).
pub const ATTACHMENT_BUFFER_BYTES: usize = 8 * 1024 * 1024;
/// Multipart parts in flight per upload.
const MAX_PARTS_IN_FLIGHT: usize = 4;

/// Writes one attachment. Create it with
/// [`BlobStore::run_attachment_writer`] or
/// [`BlobStore::example_attachment_writer`], [`write`](Self::write) its
/// bytes, then [`finish`](Self::finish) it (or [`abort`](Self::abort)).
pub struct AttachmentWriter {
    writer: BufWriter,
    hasher: blake3::Hasher,
    size: u64,
    limit: u64,
    key: String,
}

impl std::fmt::Debug for AttachmentWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AttachmentWriter")
            .field("key", &self.key)
            .field("size", &self.size)
            .field("limit", &self.limit)
            .finish_non_exhaustive()
    }
}

impl AttachmentWriter {
    /// The blob key the attachment is written to.
    pub fn key(&self) -> &str {
        &self.key
    }

    /// Bytes written so far.
    pub const fn size(&self) -> u64 {
        self.size
    }

    /// Appends `chunk`. Fails with [`BlobError::TooLarge`] once the
    /// attachment would exceed the writer's limit; abort the writer then.
    pub async fn write(&mut self, chunk: Bytes) -> Result<(), BlobError> {
        let len =
            u64::try_from(chunk.len()).map_err(|_| BlobError::TooLarge { limit: self.limit })?;
        let size = self.size.saturating_add(len);
        if size > self.limit {
            return Err(BlobError::TooLarge { limit: self.limit });
        }
        if chunk.is_empty() {
            return Ok(());
        }
        self.hasher.update(&chunk);
        self.writer
            .put(chunk)
            .await
            .map_err(|err| BlobError::store("attachment upload", err))?;
        self.size = size;
        Ok(())
    }

    /// Completes the upload; the attachment is durable and readable when
    /// this returns.
    pub async fn finish(
        mut self,
        name: impl Into<String>,
        content_type: impl Into<String>,
    ) -> Result<Attachment, BlobError> {
        self.writer
            .shutdown()
            .await
            .map_err(|err| BlobError::Unavailable {
                summary: "attachment upload",
                diagnostic: err.to_string(),
            })?;
        Ok(Attachment {
            name: name.into(),
            content_type: content_type.into(),
            size_bytes: self.size,
            blake3: self.hasher.finalize().to_hex().to_string(),
            blob_key: self.key,
        })
    }

    /// Abandons the upload and removes what was uploaded of it.
    pub async fn abort(mut self) {
        if let Err(err) = self.writer.abort().await {
            tracing::warn!(error = %err, "aborting an attachment upload failed");
        }
    }
}

/// Where [`BlobStore::copy_to_example_attachment`] puts a copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExampleAttachmentTarget {
    /// The example's dataset.
    pub dataset_id: DatasetId,
    /// The example.
    pub example_id: ExampleId,
    /// The write request.
    pub upload: Uuid,
    /// The attachment's position among the request's attachments.
    pub part_index: u32,
}

/// A blob being read: its size and its bytes.
pub struct BlobStream {
    /// Size in bytes.
    pub size: u64,
    /// The bytes, in order.
    pub stream: BoxStream<'static, Result<Bytes, BlobError>>,
}

impl std::fmt::Debug for BlobStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BlobStream")
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

impl BlobStore {
    /// A writer for attachment part `part_index` of a run's event, at
    /// `attachments/{workspace}/{yyyy}/{mm}/{dd}/{run}/{event}/{part_index}`,
    /// accepting at most `limit` bytes.
    pub fn run_attachment_writer(
        &self,
        identity: &RunIdentity,
        event_id: EventId,
        part_index: u32,
        limit: u64,
    ) -> Result<AttachmentWriter, BlobError> {
        self.attachment_writer(keys::attachment_key(identity, event_id, part_index), limit)
    }

    /// A writer for attachment part `part_index` of an example write
    /// request `upload`, at
    /// `examples/{workspace}/{dataset}/{example}/{upload}/attachments/{part_index}`.
    pub fn example_attachment_writer(
        &self,
        scope: &WorkspaceScope,
        dataset_id: DatasetId,
        example_id: ExampleId,
        upload: Uuid,
        part_index: u32,
        limit: u64,
    ) -> Result<AttachmentWriter, BlobError> {
        let key = keys::example_attachment_key(scope, dataset_id, example_id, upload, part_index);
        self.attachment_writer(key, limit)
    }

    /// Copies the attachment `source` (a run's or an example's, of the
    /// workspace of `scope`) to attachment part `part_index` of an example
    /// write request `upload`, inside the store (S3 copies server side).
    /// The copy keeps the name, content type, size and hash.
    pub async fn copy_to_example_attachment(
        &self,
        scope: &WorkspaceScope,
        source: &Attachment,
        target: ExampleAttachmentTarget,
    ) -> Result<Attachment, BlobError> {
        if !keys::is_attachment(&source.blob_key) || !keys::belongs_to(&source.blob_key, scope) {
            return Err(BlobError::ForeignKey);
        }
        let key = keys::example_attachment_key(
            scope,
            target.dataset_id,
            target.example_id,
            target.upload,
            target.part_index,
        );
        self.copy(&source.blob_key, &key).await?;
        Ok(Attachment {
            blob_key: key,
            ..source.clone()
        })
    }

    /// Deletes example payloads and attachments of the workspace of
    /// `scope`, such as those a write request uploaded before it failed.
    /// Keys of another kind or workspace are refused before anything is
    /// deleted; a key that is already gone is not an error.
    pub async fn delete_example_blobs(
        &self,
        scope: &WorkspaceScope,
        keys: &[String],
    ) -> Result<(), BlobError> {
        if keys.iter().any(|key| !keys::is_example_blob(key, scope)) {
            return Err(BlobError::ForeignKey);
        }
        for key in keys {
            match self.delete(key).await {
                Ok(()) | Err(BlobError::NotFound) => {}
                Err(err) => return Err(err),
            }
        }
        Ok(())
    }

    fn attachment_writer(&self, key: String, limit: u64) -> Result<AttachmentWriter, BlobError> {
        let writer =
            BufWriter::with_capacity(self.backend().clone(), path(&key)?, ATTACHMENT_BUFFER_BYTES)
                .with_max_concurrency(MAX_PARTS_IN_FLIGHT);
        Ok(AttachmentWriter {
            writer,
            hasher: blake3::Hasher::new(),
            size: 0,
            limit,
            key,
        })
    }

    /// Streams the attachment at `key` of the workspace of `scope`. Fails
    /// with [`BlobError::ForeignKey`] for a key of another workspace or a
    /// key that is not an attachment.
    pub async fn open_attachment(
        &self,
        scope: &WorkspaceScope,
        key: &str,
    ) -> Result<BlobStream, BlobError> {
        if !keys::is_attachment(key) || !keys::belongs_to(key, scope) {
            return Err(BlobError::ForeignKey);
        }
        let (size, stream) = self.get_stream(key).await?;
        Ok(BlobStream { size, stream })
    }

    /// Streams the attachment `attachment` of the workspace of `scope`,
    /// checked against what its writer recorded (K1): a blob whose size
    /// differs fails at once with [`BlobError::Corrupt`], and one whose
    /// bytes hash differently ends its stream with that error instead of
    /// its last chunk, so a reader never receives the whole of a wrong
    /// value. Both are logged with the key, never the bytes.
    pub async fn open_attachment_checked(
        &self,
        scope: &WorkspaceScope,
        attachment: &Attachment,
    ) -> Result<BlobStream, BlobError> {
        self.open_attachment_verified(
            scope,
            &attachment.blob_key,
            attachment.size_bytes,
            &attachment.blake3,
        )
        .await
    }

    /// Streams an attachment checked against trusted original size/hash
    /// metadata, including the claims of an authenticated signed URL.
    pub async fn open_attachment_verified(
        &self,
        scope: &WorkspaceScope,
        key: &str,
        size_bytes: u64,
        blake3: &str,
    ) -> Result<BlobStream, BlobError> {
        let key = key.to_owned();
        let blob = self.open_attachment(scope, &key).await?;
        if blob.size != size_bytes {
            tracing::error!(
                blob_key = %key,
                stored_bytes = blob.size,
                recorded_bytes = size_bytes,
                "an attachment failed its integrity check: its size differs"
            );
            return Err(BlobError::Corrupt("size differs from the attachment"));
        }
        Ok(BlobStream {
            size: blob.size,
            stream: verified(blob.stream, key, blake3.to_owned()),
        })
    }
}

/// `stream`, holding back its last chunk until the BLAKE3 hash of all of it
/// is known: the last chunk follows when the hash is `blake3_hex`, else
/// [`BlobError::Corrupt`] does.
fn verified(
    stream: BoxStream<'static, Result<Bytes, BlobError>>,
    key: String,
    blake3_hex: String,
) -> BoxStream<'static, Result<Bytes, BlobError>> {
    struct State {
        inner: BoxStream<'static, Result<Bytes, BlobError>>,
        held: Option<Bytes>,
        hasher: blake3::Hasher,
        key: String,
        expected: String,
        done: bool,
    }
    let state = State {
        inner: stream,
        held: None,
        hasher: blake3::Hasher::new(),
        key,
        expected: blake3_hex,
        done: false,
    };
    futures_util::stream::unfold(state, |mut state| async move {
        if state.done {
            return None;
        }
        loop {
            match state.inner.next().await {
                Some(Ok(chunk)) if chunk.is_empty() => {}
                Some(Ok(chunk)) => {
                    state.hasher.update(&chunk);
                    if let Some(previous) = state.held.replace(chunk) {
                        return Some((Ok(previous), state));
                    }
                }
                Some(Err(err)) => {
                    state.done = true;
                    return Some((Err(err), state));
                }
                None => {
                    state.done = true;
                    let hash = state.hasher.finalize().to_hex();
                    if hash.as_str() == state.expected {
                        return state.held.take().map(|last| (Ok(last), state));
                    }
                    tracing::error!(
                        blob_key = %state.key,
                        "an attachment failed its integrity check: its hash differs"
                    );
                    return Some((
                        Err(BlobError::Corrupt("hash differs from the attachment")),
                        state,
                    ));
                }
            }
        }
    })
    .boxed()
}

/// Collects a stream (tests and small blobs).
pub async fn collect(stream: BlobStream) -> Result<Vec<u8>, BlobError> {
    let mut bytes = Vec::with_capacity(usize::try_from(stream.size).unwrap_or(0));
    let mut chunks = stream.stream;
    while let Some(chunk) = chunks.next().await {
        bytes.extend_from_slice(&chunk?);
    }
    Ok(bytes)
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
            start_time: Timestamp::now(),
        }
    }

    async fn local_store() -> (tempfile::TempDir, BlobStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = BlobStore::open(&url::Url::from_directory_path(dir.path()).unwrap())
            .await
            .unwrap();
        (dir, store)
    }

    #[tokio::test]
    async fn small_attachments_round_trip() {
        let (_dir, store) = local_store().await;
        let workspace = WorkspaceId::new_v7();
        let id = identity(workspace);
        let event = EventId::new_v7();
        let mut writer = store.run_attachment_writer(&id, event, 2, 1024).unwrap();
        assert_eq!(writer.key(), keys::attachment_key(&id, event, 2));
        writer.write(Bytes::from_static(b"hello ")).await.unwrap();
        writer.write(Bytes::new()).await.unwrap();
        writer.write(Bytes::from_static(b"world")).await.unwrap();
        assert_eq!(writer.size(), 11);
        let attachment = writer.finish("greeting", "text/plain").await.unwrap();
        assert_eq!(attachment.name, "greeting");
        assert_eq!(attachment.content_type, "text/plain");
        assert_eq!(attachment.size_bytes, 11);
        assert_eq!(
            attachment.blake3,
            blake3::hash(b"hello world").to_hex().as_str()
        );

        let scope = WorkspaceScope::new(workspace);
        let read = store
            .open_attachment(&scope, &attachment.blob_key)
            .await
            .unwrap();
        assert_eq!(read.size, 11);
        assert_eq!(collect(read).await.unwrap(), b"hello world");
    }

    #[tokio::test]
    async fn large_attachments_stream_in_parts() {
        let (_dir, store) = local_store().await;
        let scope = WorkspaceScope::new(WorkspaceId::new_v7());
        let (dataset, example) = (DatasetId::new_v7(), ExampleId::new_v7());
        let upload = Uuid::now_v7();
        let mut writer = store
            .example_attachment_writer(&scope, dataset, example, upload, 0, u64::MAX)
            .unwrap();
        assert_eq!(
            writer.key(),
            keys::example_attachment_key(&scope, dataset, example, upload, 0)
        );
        let mut expected = blake3::Hasher::new();
        let chunk: Vec<u8> = (0..1_048_576_u32).map(|i| (i % 251) as u8).collect();
        let chunk = Bytes::from(chunk);
        for _ in 0..20 {
            expected.update(&chunk);
            writer.write(chunk.clone()).await.unwrap();
        }
        let attachment = writer
            .finish("big.bin", "application/octet-stream")
            .await
            .unwrap();
        assert_eq!(attachment.size_bytes, 20 * 1_048_576);
        assert_eq!(attachment.blake3, expected.finalize().to_hex().as_str());
        let read = store
            .open_attachment(&scope, &attachment.blob_key)
            .await
            .unwrap();
        let bytes = collect(read).await.unwrap();
        assert_eq!(bytes.len(), 20 * 1_048_576);
        assert_eq!(blake3::hash(&bytes).to_hex().as_str(), attachment.blake3);
    }

    #[tokio::test]
    async fn a_checked_read_refuses_another_size_and_never_ends_a_wrong_value() {
        let (dir, store) = local_store().await;
        let workspace = WorkspaceId::new_v7();
        let scope = WorkspaceScope::new(workspace);
        let mut writer = store
            .run_attachment_writer(&identity(workspace), EventId::new_v7(), 0, u64::MAX)
            .unwrap();
        let chunk = Bytes::from(vec![7_u8; 3 * 1_048_576]);
        writer.write(chunk.clone()).await.unwrap();
        let attachment = writer
            .finish("data", "application/octet-stream")
            .await
            .unwrap();
        let read = store
            .open_attachment_checked(&scope, &attachment)
            .await
            .unwrap();
        assert_eq!(collect(read).await.unwrap(), chunk);

        // The same size, one bit flipped: every chunk but the last arrives,
        // then the integrity error instead of it.
        let file = dir.path().join(&attachment.blob_key);
        let mut bytes = std::fs::read(&file).unwrap();
        bytes[1_048_576] ^= 1;
        std::fs::write(&file, &bytes).unwrap();
        let read = store
            .open_attachment_checked(&scope, &attachment)
            .await
            .unwrap();
        let mut received = 0;
        let mut chunks = read.stream;
        let mut failed = None;
        while let Some(chunk) = chunks.next().await {
            match chunk {
                Ok(chunk) => received += chunk.len(),
                Err(err) => failed = Some(err),
            }
        }
        assert!(matches!(failed, Some(BlobError::Corrupt(_))), "{failed:?}");
        assert!(received < bytes.len());

        // Another size: refused before any byte.
        std::fs::write(&file, &bytes[..10]).unwrap();
        assert!(matches!(
            store.open_attachment_checked(&scope, &attachment).await,
            Err(BlobError::Corrupt(_))
        ));
    }

    #[tokio::test]
    async fn empty_chunks_never_release_the_last_corrupt_bytes() {
        // CWE-354 / K1 / C-S3-04: an empty frame is not a withheld chunk.
        let expected = blake3::hash(b"right").to_hex().to_string();
        for chunks in [
            vec![Bytes::from_static(b"wrong"), Bytes::new()],
            vec![
                Bytes::new(),
                Bytes::from_static(b"wrong"),
                Bytes::new(),
                Bytes::new(),
            ],
            vec![
                Bytes::from_static(b"wr"),
                Bytes::from_static(b"ong"),
                Bytes::new(),
            ],
        ] {
            let input = futures_util::stream::iter(chunks.into_iter().map(Ok)).boxed();
            let mut stream = verified(input, "synthetic-attachment".to_owned(), expected.clone());
            let mut received = 0;
            let mut corrupt = false;
            while let Some(chunk) = stream.next().await {
                match chunk {
                    Ok(chunk) => received += chunk.len(),
                    Err(error) => {
                        assert!(matches!(error, BlobError::Corrupt(_)));
                        corrupt = true;
                    }
                }
            }
            assert!(corrupt);
            assert!(
                received < 5,
                "all corrupt bytes were released before the hash error"
            );
        }
        let input = futures_util::stream::iter([
            Ok(Bytes::new()),
            Ok(Bytes::from_static(b"right")),
            Ok(Bytes::new()),
        ])
        .boxed();
        let stream = verified(input, "synthetic-attachment".to_owned(), expected);
        let valid = collect(BlobStream { size: 5, stream }).await.unwrap();
        assert_eq!(valid, Bytes::from_static(b"right"));
    }

    #[tokio::test]
    async fn uploads_past_the_limit_fail_and_leave_nothing() {
        let (dir, store) = local_store().await;
        let workspace = WorkspaceId::new_v7();
        let id = identity(workspace);
        let mut writer = store
            .run_attachment_writer(&id, EventId::new_v7(), 0, 4)
            .unwrap();
        writer.write(Bytes::from_static(b"1234")).await.unwrap();
        let err = writer.write(Bytes::from_static(b"5")).await.unwrap_err();
        assert!(matches!(err, BlobError::TooLarge { limit: 4 }), "{err}");
        let key = writer.key().to_owned();
        writer.abort().await;
        assert!(!dir.path().join(&key).exists());
        assert!(matches!(
            store
                .open_attachment(&WorkspaceScope::new(workspace), &key)
                .await,
            Err(BlobError::NotFound)
        ));
    }

    #[tokio::test]
    async fn attachments_are_read_only_by_their_workspace() {
        let store = BlobStore::in_memory();
        let workspace = WorkspaceId::new_v7();
        let id = identity(workspace);
        let mut writer = store
            .run_attachment_writer(&id, EventId::new_v7(), 0, 10)
            .unwrap();
        writer.write(Bytes::from_static(b"secret")).await.unwrap();
        let attachment = writer.finish("a", "text/plain").await.unwrap();

        let other = WorkspaceScope::new(WorkspaceId::new_v7());
        assert!(matches!(
            store.open_attachment(&other, &attachment.blob_key).await,
            Err(BlobError::ForeignKey)
        ));
        // A payload key of the right workspace is not an attachment.
        let scope = WorkspaceScope::new(workspace);
        let payload_key = keys::payload_key(
            &id,
            EventId::new_v7(),
            orrery_core::run::PayloadField::Inputs,
        );
        assert!(matches!(
            store.open_attachment(&scope, &payload_key).await,
            Err(BlobError::ForeignKey)
        ));
        assert!(
            format!(
                "{:?}",
                store
                    .open_attachment(&scope, &attachment.blob_key)
                    .await
                    .unwrap()
            )
            .contains("size")
        );
    }

    #[tokio::test]
    async fn run_attachments_copy_to_examples_and_example_blobs_delete() {
        let (dir, store) = local_store().await;
        let workspace = WorkspaceId::new_v7();
        let scope = WorkspaceScope::new(workspace);
        let mut writer = store
            .run_attachment_writer(&identity(workspace), EventId::new_v7(), 0, 100)
            .unwrap();
        writer.write(Bytes::from_static(b"page")).await.unwrap();
        let source = writer.finish("doc", "application/pdf").await.unwrap();
        let target = ExampleAttachmentTarget {
            dataset_id: DatasetId::new_v7(),
            example_id: ExampleId::new_v7(),
            upload: Uuid::now_v7(),
            part_index: 4,
        };
        let copy = store
            .copy_to_example_attachment(&scope, &source, target)
            .await
            .unwrap();
        assert_eq!(
            copy.blob_key,
            keys::example_attachment_key(
                &scope,
                target.dataset_id,
                target.example_id,
                target.upload,
                4
            )
        );
        assert_eq!(
            (copy.name.as_str(), copy.size_bytes, &copy.blake3),
            ("doc", 4, &source.blake3)
        );
        let read = store.open_attachment(&scope, &copy.blob_key).await.unwrap();
        assert_eq!(collect(read).await.unwrap(), b"page");

        // Another workspace's attachment is not copied.
        let other = WorkspaceScope::new(WorkspaceId::new_v7());
        assert!(matches!(
            store
                .copy_to_example_attachment(&other, &source, target)
                .await,
            Err(BlobError::ForeignKey)
        ));

        // Only example blobs of the workspace are deleted; gone ones are
        // fine.
        assert!(matches!(
            store
                .delete_example_blobs(&scope, std::slice::from_ref(&source.blob_key))
                .await,
            Err(BlobError::ForeignKey)
        ));
        assert!(matches!(
            store
                .delete_example_blobs(&other, std::slice::from_ref(&copy.blob_key))
                .await,
            Err(BlobError::ForeignKey)
        ));
        let keys = [copy.blob_key.clone(), copy.blob_key.clone()];
        store.delete_example_blobs(&scope, &keys).await.unwrap();
        assert!(!dir.path().join(&copy.blob_key).exists());
        assert!(dir.path().join(&source.blob_key).exists());
    }
}
