//! Blob store.
//!
//! Offloaded large inputs/outputs and the append-only archive of every raw
//! ingested event. Backed by `object_store`: the local filesystem today, S3
//! later.
