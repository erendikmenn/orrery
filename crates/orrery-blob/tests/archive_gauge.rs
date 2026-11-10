//! The archive's buffered-bytes gauge. Only this test binary appends, so
//! the process-wide gauge moves with this test alone.
#![allow(clippy::unwrap_used)]

use std::time::Duration;

use bytes::Bytes;
use orrery_blob::{
    ArchiveConfig, ArchiveEnvelope, ArchiveProtocol, ArchiveRecord, ArchiveWriter, BlobStore,
};
use orrery_core::ids::{RequestId, WorkspaceId};
use orrery_core::metrics::metrics;
use orrery_core::time::Timestamp;

#[tokio::test]
async fn buffered_bytes_return_to_zero_once_records_are_written() {
    let writer = ArchiveWriter::start(
        BlobStore::in_memory(),
        ArchiveConfig {
            flush_interval: Duration::from_millis(20),
            ..ArchiveConfig::default()
        },
    );
    assert_eq!(metrics().archive_buffered_bytes.get(), 0);
    for body in [vec![b'a'], vec![7_u8; 100_000]] {
        let record = ArchiveRecord {
            envelope: ArchiveEnvelope {
                request_id: RequestId::new_v7(),
                received_at: Timestamp::now(),
                workspace_id: WorkspaceId::new_v7(),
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
            body: Bytes::from(body),
        };
        writer.append(record).await.unwrap();
    }
    // Shutdown ends the collector, which drops every record it held.
    writer.shutdown().await;
    assert_eq!(metrics().archive_buffered_bytes.get(), 0);
}
