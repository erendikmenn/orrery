//! Blob store.
//!
//! Large payloads, attachments and the append-only archive of every raw
//! ingested request live in a blob store (`docs/architecture.md` sections
//! 6.5 and 6.6, `docs/contracts/data-model.md` section 8), never in the
//! trace engine. [`BlobStore`] runs on `object_store`: the local filesystem
//! in local mode, S3 (or an S3-compatible service) in deployments.
//!
//! Every key starts with its kind and the workspace id ([`keys`]), and
//! every read that a client can trigger is checked against the caller's
//! workspace.

pub mod archive;
mod attachment;
mod error;
#[cfg(feature = "fuzzing")]
pub mod fuzzing;
mod http;
pub mod keys;
pub mod orphans;
mod payload;
pub mod signed_url;
mod store;
mod tombstone;

pub use archive::{
    ArchiveConfig, ArchiveEnvelope, ArchiveProtocol, ArchiveRecord, ArchiveWriter, ArchivedRecord,
};
pub use attachment::{
    ATTACHMENT_BUFFER_BYTES, AttachmentWriter, BlobStream, ExampleAttachmentTarget, collect,
};
pub use error::BlobError;
pub use payload::MAX_FETCH_BYTES;
pub use signed_url::{SignedAttachment, UrlSigner};
pub use store::BlobStore;
pub use tombstone::{ErasureMarker, Tombstone, TombstoneKind};
