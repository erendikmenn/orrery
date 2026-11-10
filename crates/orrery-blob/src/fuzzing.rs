//! What the fuzz targets of `fuzz/` reach besides the public API: the
//! archive segment codec and raw blob writes (feature `fuzzing`, enabled
//! by that workspace only).

use bytes::Bytes;
use orrery_core::ids::WorkspaceId;

use crate::archive::{ArchiveRecord, segment};
use crate::error::BlobError;
use crate::store::BlobStore;

/// Encodes records (envelope JSON and body) as one archive segment.
pub fn encode_segment(records: &[(Vec<u8>, Bytes)], level: i32) -> Result<Vec<u8>, BlobError> {
    segment::encode(records, level)
}

/// Decodes an archive segment of `workspace`.
pub fn decode_segment(
    compressed: &[u8],
    workspace: WorkspaceId,
) -> Result<Vec<ArchiveRecord>, BlobError> {
    segment::decode(compressed, workspace)
}

/// Writes `bytes` under `key`, as a blob of any kind.
pub async fn put(store: &BlobStore, key: &str, bytes: Bytes) -> Result<(), BlobError> {
    store.put(key, bytes).await
}
