//! The raw event archive (`docs/contracts/data-model.md` section 8.4).
//!
//! Every accepted ingest request, and every other write that reaches the
//! trace store, is archived append-only before it is acknowledged, so the
//! trace store can be rebuilt (or another engine loaded) by replaying the
//! archive. [`ArchiveWriter`] writes it in group-committed segments;
//! [`BlobStore::list_archive_segments`] and
//! [`BlobStore::read_archive_segment`] read it back for replay.

pub(crate) mod segment;
mod writer;

use futures_util::TryStreamExt as _;
use object_store::path::Path;
use orrery_core::ids::WorkspaceId;

pub use segment::{
    ArchiveEnvelope, ArchiveProtocol, ArchiveRecord, ENVELOPE_VERSION, MAX_ENVELOPE_BYTES,
    MAX_RECORD_BODY_BYTES,
};
pub use writer::{ArchiveConfig, ArchiveWriter, ArchivedRecord, MAX_NODE_ID_LEN, node_id};

use crate::error::BlobError;
use crate::keys;
use bytes::Bytes;

use crate::store::BlobStore;

/// The largest compressed segment that [`BlobStore::read_archive_segment`]
/// reads.
pub const MAX_SEGMENT_READ_BYTES: u64 = 2 * 1024 * 1024 * 1024;

impl BlobStore {
    /// The keys of every archive segment of `workspace`, in key order:
    /// by receive hour, then node and segment id (time-ordered within a
    /// node).
    pub async fn list_archive_segments(
        &self,
        workspace: WorkspaceId,
    ) -> Result<Vec<String>, BlobError> {
        let prefix = Path::from(format!(
            "{}/{}/{workspace}",
            keys::ARCHIVE,
            keys::ARCHIVE_VERSION
        ));
        let mut segments: Vec<String> = self
            .backend()
            .list(Some(&prefix))
            .map_ok(|meta| meta.location.to_string())
            .try_collect()
            .await
            .map_err(|err| BlobError::store("archive list", err))?;
        segments.retain(|key| key.ends_with(".seg.zst"));
        segments.sort_unstable();
        Ok(segments)
    }

    /// The workspaces that have archive segments, in id order.
    pub async fn list_archive_workspaces(&self) -> Result<Vec<WorkspaceId>, BlobError> {
        let prefix = Path::from(format!("{}/{}", keys::ARCHIVE, keys::ARCHIVE_VERSION));
        let listing = self
            .backend()
            .list_with_delimiter(Some(&prefix))
            .await
            .map_err(|err| BlobError::store("archive list", err))?;
        let mut workspaces: Vec<WorkspaceId> = listing
            .common_prefixes
            .iter()
            .filter_map(|path| path.filename()?.parse().ok())
            .collect();
        workspaces.sort_unstable();
        Ok(workspaces)
    }

    /// Replaces the archive segment `key` with `records` (one atomic put),
    /// or removes it when none remain: only the archive scrub rewrites a
    /// segment (ADR 0034).
    pub async fn replace_archive_segment(
        &self,
        key: &str,
        records: &[ArchiveRecord],
    ) -> Result<(), BlobError> {
        if records.is_empty() {
            return self.delete(key).await;
        }
        let encoded: Vec<(Vec<u8>, Bytes)> = records
            .iter()
            .map(|record| Ok((record.envelope.to_json()?, record.body.clone())))
            .collect::<Result<_, BlobError>>()?;
        let bytes = tokio::task::spawn_blocking(move || segment::encode(&encoded, 3))
            .await
            .map_err(|_| BlobError::Internal("a blocking task failed"))??;
        self.put(key, Bytes::from(bytes)).await
    }

    /// The records of the archive segment `key`, in the order they were
    /// written. Every record must belong to the workspace the key names.
    pub async fn read_archive_segment(&self, key: &str) -> Result<Vec<ArchiveRecord>, BlobError> {
        let workspace = keys::workspace_of(key)
            .filter(|_| key.starts_with(keys::ARCHIVE))
            .ok_or(BlobError::ForeignKey)?;
        let compressed = self.get(key, MAX_SEGMENT_READ_BYTES).await?;
        tokio::task::spawn_blocking(move || segment::decode(&compressed, workspace))
            .await
            .map_err(|_| BlobError::Internal("a blocking task failed"))?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_archive_keys_are_read_as_segments() {
        let store = BlobStore::in_memory();
        let workspace = WorkspaceId::new_v7();
        for key in [
            format!("payloads/{workspace}/2026/10/27/r/e/inputs.json.zst"),
            "archive/v1/not-a-workspace/x.seg.zst".to_owned(),
        ] {
            assert!(matches!(
                store.read_archive_segment(&key).await,
                Err(BlobError::ForeignKey)
            ));
        }
        assert!(
            store
                .list_archive_segments(workspace)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(store.list_archive_workspaces().await.unwrap().is_empty());
    }

    #[test]
    fn the_segment_read_limit_is_2_gib() {
        assert_eq!(MAX_SEGMENT_READ_BYTES, 2_147_483_648);
    }
}
