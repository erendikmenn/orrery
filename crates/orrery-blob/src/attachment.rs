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

    /// A writer for attachment part `part_index` of an example revision,
    /// at `examples/{workspace}/{dataset}/{example}/{version}/attachments/{part_index}`.
    pub fn example_attachment_writer(
        &self,
        scope: &WorkspaceScope,
        dataset_id: DatasetId,
        example_id: ExampleId,
        version: u64,
        part_index: u32,
        limit: u64,
    ) -> Result<AttachmentWriter, BlobError> {
        let key = keys::example_attachment_key(scope, dataset_id, example_id, version, part_index);
        self.attachment_writer(key, limit)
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
        let mut writer = store
            .example_attachment_writer(&scope, dataset, example, 3, 0, u64::MAX)
            .unwrap();
        assert_eq!(
            writer.key(),
            keys::example_attachment_key(&scope, dataset, example, 3, 0)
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
}
