//! The largest single allocation while a segment is written. Only this
//! test binary replaces the allocator.
#![allow(unsafe_code, clippy::unwrap_used)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use bytes::Bytes;
use orrery_blob::{
    ArchiveConfig, ArchiveEnvelope, ArchiveProtocol, ArchiveRecord, ArchiveWriter, BlobStore,
};
use orrery_core::ids::{RequestId, WorkspaceId};
use orrery_core::time::Timestamp;

static MEASURE: AtomicBool = AtomicBool::new(false);
static LARGEST: AtomicUsize = AtomicUsize::new(0);
struct LargestAllocation;

// SAFETY: every call is delegated to System with the same layout; only the
// size is recorded.
unsafe impl GlobalAlloc for LargestAllocation {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if MEASURE.load(Ordering::Relaxed) {
            LARGEST.fetch_max(layout.size(), Ordering::Relaxed);
        }
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if MEASURE.load(Ordering::Relaxed) {
            LARGEST.fetch_max(new_size, Ordering::Relaxed);
        }
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}
#[global_allocator]
static ALLOCATOR: LargestAllocation = LargestAllocation;

#[tokio::test]
async fn a_segment_takes_memory_in_proportion_to_its_record() {
    const BODY: usize = 8 << 20;
    let writer = ArchiveWriter::start(
        BlobStore::in_memory(),
        ArchiveConfig {
            flush_interval: Duration::from_millis(1),
            ..ArchiveConfig::default()
        },
    );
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
        body: Bytes::from((0..=250_u8).cycle().take(BODY).collect::<Vec<_>>()),
    };
    MEASURE.store(true, Ordering::Relaxed);
    writer.append(record).await.unwrap();
    MEASURE.store(false, Ordering::Relaxed);
    writer.shutdown().await;
    let largest = LARGEST.load(Ordering::Relaxed);
    // The compressor's own buffers and the segment are each a fraction of
    // the body; a buffer sized by a product of the record's lengths is not.
    assert!(largest < 2 * BODY, "largest allocation {largest} bytes");
}
