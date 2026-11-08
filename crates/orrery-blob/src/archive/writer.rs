//! The archive's group-commit writer (`docs/architecture.md` section 6.6).
//!
//! Every ingested request is archived before it is acknowledged. Writing
//! one object per request would cost one blob store request each, so the
//! writer collects the records of concurrent callers and writes them
//! together: a group is flushed when it reaches `max_group_bytes` or
//! `max_group_records`, or `flush_interval` after its first record. A
//! group becomes one segment per workspace and receive hour (the key
//! layout of data model 8.3), written in parallel. A caller's
//! [`ArchiveWriter::append`] returns only after the segment holding its
//! record is durably stored, so an acknowledged request is in the archive.
//! An urgent record ([`ArchiveWriter::append_urgent`], an interactive
//! single-operation request) closes its group at once instead of waiting
//! for the interval, with every record already queued; a closed group
//! waiting for a write slot keeps taking queued records, so a burst of
//! single operations becomes a few segments, not one each.
//!
//! **Durability.** A segment is written once, under a fresh `UUIDv7` key,
//! with one atomic put (a staged file renamed into place and fsynced on
//! the local filesystem, a single PUT on S3), so it is never partially
//! visible and never overwritten. If the process crashes, the records of
//! groups not yet written were not acknowledged, and their clients retry
//! them. [`ArchiveWriter::shutdown`] stops accepting records and writes
//! every queued one before it returns.
//!
//! **Bounded memory.** Queued and in-flight records hold permits of a byte
//! budget (`buffer_bytes`). When it is exhausted, [`ArchiveWriter::append`]
//! waits (backpressure) and [`ArchiveWriter::try_append`] fails at once
//! with [`BlobError::Overloaded`]. At most `max_concurrent_puts` segment
//! writes run at once. A put that fails fails only the records of that
//! segment; `object_store` already retried it if the failure was transient.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use bytes::Bytes;
use orrery_core::ids::WorkspaceId;
use orrery_core::metrics::{OutcomeLabels, gauge_value, metrics};
use orrery_core::time::Timestamp;
use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore, mpsc, oneshot};
use tokio::task::JoinSet;
use uuid::Uuid;

use crate::archive::segment::{self, ArchiveRecord};
use crate::error::BlobError;
use crate::keys;
use crate::store::BlobStore;

/// Byte budget accounting unit.
const PERMIT_BYTES: usize = 1_024;
/// Bytes counted per record on top of its envelope and body (lengths and
/// bookkeeping).
const RECORD_OVERHEAD: usize = 64;
/// The longest node id in segment keys.
pub const MAX_NODE_ID_LEN: usize = 63;

/// Tuning of the archive writer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchiveConfig {
    /// The node id in segment keys (`[a-z0-9-]`, at most 63 characters;
    /// see [`node_id`]).
    pub node: String,
    /// Flush at the latest this long after a group's first record.
    pub flush_interval: Duration,
    /// Flush when a group's records reach this many bytes.
    pub max_group_bytes: usize,
    /// Flush when a group reaches this many records.
    pub max_group_records: usize,
    /// Bytes of queued and in-flight records before callers wait.
    pub buffer_bytes: usize,
    /// Segment writes running at once.
    pub max_concurrent_puts: usize,
    /// The zstd level of segments.
    pub compression_level: i32,
}

impl Default for ArchiveConfig {
    fn default() -> Self {
        Self {
            node: node_id(None),
            flush_interval: Duration::from_millis(250),
            max_group_bytes: 8 * 1024 * 1024,
            max_group_records: 10_000,
            buffer_bytes: 256 * 1024 * 1024,
            max_concurrent_puts: 8,
            compression_level: 3,
        }
    }
}

/// A node id for segment keys: `name` (a host or pod name) lowercased,
/// with every character outside `[a-z0-9-]` replaced by `-`, cut to 63
/// characters; or `orrery-` and 8 random hex digits when `name` is absent
/// or has nothing usable.
pub fn node_id(name: Option<&str>) -> String {
    let sanitized: String = name
        .unwrap_or_default()
        .chars()
        .map(|c| {
            let c = c.to_ascii_lowercase();
            if c.is_ascii_lowercase() || c.is_ascii_digit() {
                c
            } else {
                '-'
            }
        })
        .take(MAX_NODE_ID_LEN)
        .collect();
    let sanitized = sanitized.trim_matches('-');
    if sanitized.is_empty() {
        let random = Uuid::new_v4().simple().to_string();
        format!("orrery-{}", random.get(..8).unwrap_or("00000000"))
    } else {
        sanitized.to_owned()
    }
}

/// Where a record was archived.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchivedRecord {
    /// The segment's key.
    pub segment_key: Arc<str>,
    /// The record's position in the segment.
    pub index: u32,
}

/// One caller's record waiting to be written.
struct Pending {
    envelope: Vec<u8>,
    body: Bytes,
    workspace_id: WorkspaceId,
    received_at: Timestamp,
    bytes: usize,
    urgent: bool,
    _permit: OwnedSemaphorePermit,
    _buffered: Buffered,
    done: oneshot::Sender<Result<ArchivedRecord, BlobError>>,
}

/// Bytes counted in `orrery_archive_buffered_bytes` while a record is
/// queued or being written.
struct Buffered(i64);

impl Buffered {
    fn new(bytes: usize) -> Self {
        let bytes = gauge_value(bytes);
        metrics().archive_buffered_bytes.inc_by(bytes);
        Self(bytes)
    }
}

impl Drop for Buffered {
    fn drop(&mut self) {
        metrics().archive_buffered_bytes.dec_by(self.0);
    }
}

/// The raw event archive writer. Share one per process.
pub struct ArchiveWriter {
    sender: std::sync::Mutex<Option<mpsc::Sender<Pending>>>,
    budget: Arc<Semaphore>,
    budget_permits: u32,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Records that could not be written, since the writer started.
    failed: Arc<AtomicUsize>,
}

impl std::fmt::Debug for ArchiveWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ArchiveWriter")
            .field("budget_permits", &self.budget_permits)
            .finish_non_exhaustive()
    }
}

impl ArchiveWriter {
    /// Starts the writer's collector task on the current Tokio runtime.
    pub fn start(store: BlobStore, config: ArchiveConfig) -> Self {
        let budget_permits =
            u32::try_from(config.buffer_bytes.div_ceil(PERMIT_BYTES).max(1)).unwrap_or(u32::MAX);
        // The channel only carries handles; memory is bounded by the budget.
        let (sender, receiver) = mpsc::channel(16_384);
        let failed = Arc::new(AtomicUsize::new(0));
        let task = tokio::spawn(collect(store, config, receiver, Arc::clone(&failed)));
        Self {
            sender: std::sync::Mutex::new(Some(sender)),
            budget: Arc::new(Semaphore::new(budget_permits as usize)),
            budget_permits,
            task: Mutex::new(Some(task)),
            failed,
        }
    }

    /// Archives `record`, waiting for buffer space if needed, and returns
    /// once it is durably stored.
    pub async fn append(&self, record: ArchiveRecord) -> Result<ArchivedRecord, BlobError> {
        self.append_with(record, false).await
    }

    /// Archives `record` like [`append`](Self::append), and writes its
    /// group at once instead of waiting for more records to group with:
    /// for interactive requests that carry one operation.
    pub async fn append_urgent(&self, record: ArchiveRecord) -> Result<ArchivedRecord, BlobError> {
        self.append_with(record, true).await
    }

    async fn append_with(
        &self,
        record: ArchiveRecord,
        urgent: bool,
    ) -> Result<ArchivedRecord, BlobError> {
        let (envelope, bytes, permits) = self.prepare(&record)?;
        let sender = self.sender()?;
        let permit = Arc::clone(&self.budget)
            .acquire_many_owned(permits)
            .await
            .map_err(|_| BlobError::ShuttingDown)?;
        Self::submit(sender, record, envelope, bytes, urgent, permit).await
    }

    /// Archives `record` like [`append`](Self::append), but fails with
    /// [`BlobError::Overloaded`] at once when the buffer is full.
    pub async fn try_append(&self, record: ArchiveRecord) -> Result<ArchivedRecord, BlobError> {
        let (envelope, bytes, permits) = self.prepare(&record)?;
        let sender = self.sender()?;
        let permit = Arc::clone(&self.budget)
            .try_acquire_many_owned(permits)
            .map_err(|err| match err {
                tokio::sync::TryAcquireError::Closed => BlobError::ShuttingDown,
                tokio::sync::TryAcquireError::NoPermits => BlobError::Overloaded,
            })?;
        Self::submit(sender, record, envelope, bytes, false, permit).await
    }

    fn prepare(&self, record: &ArchiveRecord) -> Result<(Vec<u8>, usize, u32), BlobError> {
        let envelope = record.envelope.to_json()?;
        let bytes = envelope.len() + record.body.len() + RECORD_OVERHEAD;
        let limit = self.budget_permits as usize * PERMIT_BYTES;
        let permits = u32::try_from(bytes.div_ceil(PERMIT_BYTES)).unwrap_or(u32::MAX);
        if permits > self.budget_permits {
            return Err(BlobError::TooLarge {
                limit: u64::try_from(limit).unwrap_or(u64::MAX),
            });
        }
        Ok((envelope, bytes, permits))
    }

    fn sender(&self) -> Result<mpsc::Sender<Pending>, BlobError> {
        self.sender
            .lock()
            .map_err(|_| BlobError::ShuttingDown)?
            .clone()
            .ok_or(BlobError::ShuttingDown)
    }

    async fn submit(
        sender: mpsc::Sender<Pending>,
        record: ArchiveRecord,
        envelope: Vec<u8>,
        bytes: usize,
        urgent: bool,
        permit: OwnedSemaphorePermit,
    ) -> Result<ArchivedRecord, BlobError> {
        let (done, result) = oneshot::channel();
        let pending = Pending {
            envelope,
            workspace_id: record.envelope.workspace_id,
            received_at: record.envelope.received_at,
            body: record.body,
            bytes,
            urgent,
            _permit: permit,
            _buffered: Buffered::new(bytes),
            done,
        };
        sender
            .send(pending)
            .await
            .map_err(|_| BlobError::ShuttingDown)?;
        // Release the sender before waiting: the collector learns about a
        // shutdown when every sender is gone.
        drop(sender);
        // The collector always answers; a dropped answer means it stopped.
        result.await.unwrap_or(Err(BlobError::ShuttingDown))
    }

    /// Stops accepting records, writes everything queued and waits for
    /// every write to finish. Later appends fail with
    /// [`BlobError::ShuttingDown`]. Returns how many records could not be
    /// written meanwhile.
    pub async fn shutdown(&self) -> usize {
        let before = self.failed.load(Ordering::Relaxed);
        let sender = self.sender.lock().ok().and_then(|mut s| s.take());
        drop(sender);
        self.budget.close();
        let task = self.task.lock().await.take();
        if let Some(task) = task
            && let Err(err) = task.await
        {
            tracing::error!(%err, "the archive writer task failed");
        }
        self.failed.load(Ordering::Relaxed).saturating_sub(before)
    }
}

/// Collects pending records into groups and dispatches their segments.
async fn collect(
    store: BlobStore,
    config: ArchiveConfig,
    mut receiver: mpsc::Receiver<Pending>,
    failed: Arc<AtomicUsize>,
) {
    let slots = Arc::new(Semaphore::new(config.max_concurrent_puts.max(1)));
    let mut writes = JoinSet::new();
    let config = Arc::new(config);
    while let Some(first) = receiver.recv().await {
        let deadline = tokio::time::Instant::now() + config.flush_interval;
        let mut bytes = first.bytes;
        let mut urgent = first.urgent;
        let mut group = vec![first];
        let full = |bytes: usize, records: usize| {
            bytes >= config.max_group_bytes || records >= config.max_group_records
        };
        while !full(bytes, group.len()) {
            // An urgent record closes the group without waiting for the
            // interval, but takes every record already queued.
            let next = if urgent {
                match receiver.try_recv() {
                    Ok(pending) => Some(pending),
                    Err(_) => break,
                }
            } else {
                tokio::select! {
                    biased;
                    next = receiver.recv() => match next {
                        Some(pending) => Some(pending),
                        None => break,
                    },
                    () = tokio::time::sleep_until(deadline) => break,
                }
            };
            if let Some(pending) = next {
                bytes += pending.bytes;
                urgent |= pending.urgent;
                group.push(pending);
            }
        }
        // Reap finished writes so the set does not grow.
        while writes.try_join_next().is_some() {}
        // While the group waits for its first write slot, it keeps taking
        // queued records, up to its limits.
        let acquire = Arc::clone(&slots).acquire_owned();
        tokio::pin!(acquire);
        let first_slot = loop {
            if full(bytes, group.len()) {
                break (&mut acquire).await;
            }
            tokio::select! {
                biased;
                slot = &mut acquire => break slot,
                next = receiver.recv() => match next {
                    Some(pending) => {
                        bytes += pending.bytes;
                        group.push(pending);
                    }
                    None => break (&mut acquire).await,
                },
            }
        };
        let mut first_slot = Some(first_slot);
        for segment in split(group) {
            // The semaphore is never closed, so this always succeeds.
            let slot = match first_slot.take() {
                Some(slot) => slot,
                None => Arc::clone(&slots).acquire_owned().await,
            };
            let Ok(slot) = slot else {
                failed.fetch_add(segment.records.len(), Ordering::Relaxed);
                fail(segment, &BlobError::ShuttingDown);
                continue;
            };
            let store = store.clone();
            let config = Arc::clone(&config);
            let failed = Arc::clone(&failed);
            writes.spawn(async move {
                let _slot = slot;
                let lost = write_segment(&store, &config, segment).await;
                failed.fetch_add(lost, Ordering::Relaxed);
            });
        }
    }
    // The channel closed (shutdown) and every queued record was taken:
    // wait for the writes in flight.
    while writes.join_next().await.is_some() {}
}

/// The records of one segment: one workspace, one receive hour.
struct Segment {
    workspace_id: WorkspaceId,
    first_received_at: Timestamp,
    records: Vec<Pending>,
}

const MICROS_PER_HOUR: i64 = 3_600_000_000;

/// Splits a group by workspace and receive hour, keeping arrival order
/// within each segment.
fn split(group: Vec<Pending>) -> Vec<Segment> {
    let mut segments: BTreeMap<(WorkspaceId, i64), Segment> = BTreeMap::new();
    for pending in group {
        let hour = pending.received_at.as_micros().div_euclid(MICROS_PER_HOUR);
        segments
            .entry((pending.workspace_id, hour))
            .or_insert_with(|| Segment {
                workspace_id: pending.workspace_id,
                first_received_at: pending.received_at,
                records: Vec::new(),
            })
            .records
            .push(pending);
    }
    segments.into_values().collect()
}

fn fail(segment: Segment, err: &BlobError) {
    for pending in segment.records {
        let _ = pending.done.send(Err(clone_error(err)));
    }
}

/// Encodes and writes one segment, then answers its callers; returns how
/// many of its records could not be written.
async fn write_segment(store: &BlobStore, config: &ArchiveConfig, segment: Segment) -> usize {
    let started = Instant::now();
    let key = keys::archive_segment_key(
        segment.workspace_id,
        segment.first_received_at,
        &config.node,
        Uuid::now_v7(),
    );
    let parts: Vec<(Vec<u8>, Bytes)> = segment
        .records
        .iter()
        .map(|p| (p.envelope.clone(), p.body.clone()))
        .collect();
    let raw_bytes: usize = segment.records.iter().map(|p| p.bytes).sum();
    let level = config.compression_level;
    let encoded = tokio::task::spawn_blocking(move || segment::encode(&parts, level))
        .await
        .unwrap_or(Err(BlobError::Internal("a blocking task failed")));
    let result = match encoded {
        Ok(bytes) => {
            let compressed = bytes.len();
            store
                .put(&key, Bytes::from(bytes))
                .await
                .map(|()| compressed)
        }
        Err(err) => Err(err),
    };
    let m = metrics();
    m.archive_segment_duration
        .observe(started.elapsed().as_secs_f64());
    #[allow(clippy::cast_precision_loss)]
    m.archive_group_records
        .observe(segment.records.len() as f64);
    let outcome = match &result {
        Ok(compressed) => {
            #[allow(clippy::cast_precision_loss)]
            m.archive_segment_bytes.observe(*compressed as f64);
            "ok"
        }
        Err(err) => err.kind(),
    };
    m.archive_segments
        .get_or_create(&OutcomeLabels { outcome })
        .inc();
    match result {
        Ok(compressed) => {
            tracing::debug!(
                workspace = %segment.workspace_id,
                records = segment.records.len(),
                raw_bytes,
                compressed_bytes = compressed,
                elapsed_ms = started.elapsed().as_millis(),
                "archive segment written"
            );
            let key: Arc<str> = Arc::from(key);
            for (index, pending) in segment.records.into_iter().enumerate() {
                let _ = pending.done.send(Ok(ArchivedRecord {
                    segment_key: Arc::clone(&key),
                    index: u32::try_from(index).unwrap_or(u32::MAX),
                }));
            }
            0
        }
        Err(err) => {
            let records = segment.records.len();
            tracing::error!(
                workspace = %segment.workspace_id,
                records,
                error = %err,
                "archive segment write failed"
            );
            fail(segment, &err);
            records
        }
    }
}

fn clone_error(err: &BlobError) -> BlobError {
    match err {
        BlobError::InvalidUrl(message) => BlobError::InvalidUrl(message),
        BlobError::NotFound => BlobError::NotFound,
        BlobError::ForeignKey => BlobError::ForeignKey,
        BlobError::Corrupt(message) => BlobError::Corrupt(message),
        BlobError::TooLarge { limit } => BlobError::TooLarge { limit: *limit },
        BlobError::Overloaded => BlobError::Overloaded,
        BlobError::ShuttingDown => BlobError::ShuttingDown,
        BlobError::Unavailable {
            summary,
            diagnostic,
        } => BlobError::Unavailable {
            summary,
            diagnostic: diagnostic.clone(),
        },
        BlobError::Internal(message) => BlobError::Internal(message),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeSet, HashMap};

    use orrery_core::ids::RequestId;

    use super::*;
    use crate::archive::segment::{ArchiveEnvelope, ArchiveProtocol};

    fn record(workspace: WorkspaceId, received_at: Timestamp, body: &[u8]) -> ArchiveRecord {
        ArchiveRecord {
            envelope: ArchiveEnvelope {
                request_id: RequestId::new_v7(),
                received_at,
                workspace_id: workspace,
                protocol: ArchiveProtocol::LangsmithBatch,
                path: "/langsmith/runs/batch".to_owned(),
                content_type: Some("application/json".to_owned()),
                content_encoding: None,
                project_hint: None,
                seq_base: 1,
                seq_count: 1,
                mapping_rules: 1,
                rejected_feedback: Vec::new(),
                feedback_materialized: false,
            },
            body: Bytes::copy_from_slice(body),
        }
    }

    fn config(node: &str) -> ArchiveConfig {
        ArchiveConfig {
            node: node.to_owned(),
            flush_interval: Duration::from_millis(20),
            ..ArchiveConfig::default()
        }
    }

    #[test]
    fn node_ids_are_safe_key_segments() {
        assert_eq!(node_id(Some("Orrery-Ingest-7f9c")), "orrery-ingest-7f9c");
        assert_eq!(node_id(Some("pod.ns.svc_1")), "pod-ns-svc-1");
        assert_eq!(node_id(Some(&"a".repeat(100))).len(), MAX_NODE_ID_LEN);
        for generated in [node_id(None), node_id(Some("---")), node_id(Some(""))] {
            assert!(generated.starts_with("orrery-"), "{generated}");
            assert_eq!(generated.len(), 15);
        }
        assert_ne!(node_id(None), node_id(None));
    }

    #[tokio::test]
    async fn concurrent_records_are_grouped_by_workspace_and_hour() {
        let store = BlobStore::in_memory();
        let writer = Arc::new(ArchiveWriter::start(store.clone(), config("node-a")));
        let a = WorkspaceId::new_v7();
        let b = WorkspaceId::new_v7();
        let hour = Timestamp::parse("2026-10-27T17:59:59Z").unwrap();
        let next_hour = Timestamp::parse("2026-10-27T18:00:00Z").unwrap();

        let mut tasks = Vec::new();
        for i in 0..60_u32 {
            let writer = Arc::clone(&writer);
            let (workspace, at) = match i % 3 {
                0 => (a, hour),
                1 => (b, hour),
                _ => (a, next_hour),
            };
            let record = record(workspace, at, format!("body {i}").as_bytes());
            tasks.push(tokio::spawn(async move {
                let archived = writer.append(record.clone()).await.unwrap();
                (record, archived)
            }));
        }
        let mut by_segment: HashMap<Arc<str>, Vec<(u32, ArchiveRecord)>> = HashMap::new();
        for task in tasks {
            let (record, archived) = task.await.unwrap();
            by_segment
                .entry(archived.segment_key)
                .or_default()
                .push((archived.index, record));
        }
        // Each segment holds one workspace and hour, and its records at the
        // positions the writer reported.
        let mut seen = BTreeSet::new();
        for (key, mut records) in by_segment {
            let workspace = keys::workspace_of(&key).unwrap();
            let read = store.read_archive_segment(&key).await.unwrap();
            records.sort_by_key(|(index, _)| *index);
            assert_eq!(read.len(), records.len());
            for ((index, expected), actual) in records.iter().zip(&read) {
                assert_eq!(expected, actual, "{key} #{index}");
                assert_eq!(actual.envelope.workspace_id, workspace);
                seen.insert(actual.envelope.request_id);
            }
            let hours: BTreeSet<_> = read
                .iter()
                .map(|r| r.envelope.received_at.as_micros() / MICROS_PER_HOUR)
                .collect();
            assert_eq!(hours.len(), 1, "{key}");
            assert!(key.contains("/node-a-"), "{key}");
        }
        assert_eq!(seen.len(), 60);
        let listed = store.list_archive_segments(a).await.unwrap();
        assert!(listed.iter().all(|key| keys::workspace_of(key) == Some(a)));
        assert!(listed.iter().any(|key| key.contains("/2026/10/27/17/")));
        assert!(listed.iter().any(|key| key.contains("/2026/10/27/18/")));
        writer.shutdown().await;
    }

    #[tokio::test]
    async fn urgent_records_close_their_group_at_once() {
        let store = BlobStore::in_memory();
        let writer = ArchiveWriter::start(
            store.clone(),
            ArchiveConfig {
                // Far beyond the test's run time: only urgency triggers.
                flush_interval: Duration::from_secs(3_600),
                ..config("n")
            },
        );
        let workspace = WorkspaceId::new_v7();
        let archived = tokio::time::timeout(
            Duration::from_secs(10),
            writer.append_urgent(record(workspace, Timestamp::now(), b"single")),
        )
        .await
        .expect("an urgent record is written without waiting for the interval")
        .unwrap();
        let read = store
            .read_archive_segment(&archived.segment_key)
            .await
            .unwrap();
        assert_eq!(&read[0].body[..], b"single");
        writer.shutdown().await;
    }

    #[tokio::test]
    async fn a_burst_of_urgent_records_shares_segments() {
        let store = BlobStore::in_memory();
        let writer = Arc::new(ArchiveWriter::start(
            store.clone(),
            ArchiveConfig {
                flush_interval: Duration::from_secs(3_600),
                max_concurrent_puts: 1,
                ..config("n")
            },
        ));
        let workspace = WorkspaceId::new_v7();
        let tasks: Vec<_> = (0..100)
            .map(|_| {
                let writer = Arc::clone(&writer);
                let record = record(workspace, Timestamp::now(), b"single");
                tokio::spawn(async move { writer.append_urgent(record).await.unwrap() })
            })
            .collect();
        let mut keys = BTreeSet::new();
        for task in tasks {
            keys.insert(task.await.unwrap().segment_key);
        }
        // Each urgent record closed its group at once, but took the
        // records queued behind it: not one segment per record.
        assert!(keys.len() <= 10, "{} segments for 100 records", keys.len());
        writer.shutdown().await;
    }

    #[tokio::test]
    async fn groups_are_flushed_at_their_size_limit() {
        let store = BlobStore::in_memory();
        let writer = Arc::new(ArchiveWriter::start(
            store.clone(),
            ArchiveConfig {
                // Far beyond the test's run time: only size triggers.
                flush_interval: Duration::from_secs(3_600),
                max_group_records: 4,
                ..config("n")
            },
        ));
        let workspace = WorkspaceId::new_v7();
        let tasks: Vec<_> = (0..8)
            .map(|_| {
                let writer = Arc::clone(&writer);
                let record = record(workspace, Timestamp::now(), b"x");
                tokio::spawn(async move { writer.append(record).await.unwrap() })
            })
            .collect();
        let mut keys = BTreeSet::new();
        for task in tasks {
            keys.insert(task.await.unwrap().segment_key);
        }
        assert_eq!(keys.len(), 2);
        writer.shutdown().await;
    }

    #[tokio::test]
    async fn a_full_buffer_pushes_back_and_shutdown_flushes() {
        let store = BlobStore::in_memory();
        let writer = Arc::new(ArchiveWriter::start(
            store.clone(),
            ArchiveConfig {
                flush_interval: Duration::from_secs(3_600),
                buffer_bytes: 4 * PERMIT_BYTES,
                ..config("n")
            },
        ));
        let workspace = WorkspaceId::new_v7();
        let big = vec![b'x'; 3 * PERMIT_BYTES];
        let first = {
            let writer = Arc::clone(&writer);
            let record = record(workspace, Timestamp::now(), &big);
            tokio::spawn(async move { writer.append(record).await })
        };
        // Let the first record take its permits.
        while writer.budget.available_permits() == 4 {
            tokio::task::yield_now().await;
        }
        let err = writer
            .try_append(record(workspace, Timestamp::now(), &big))
            .await
            .unwrap_err();
        assert!(matches!(err, BlobError::Overloaded), "{err}");
        let err = writer
            .append(record(
                workspace,
                Timestamp::now(),
                &vec![b'x'; 5 * PERMIT_BYTES],
            ))
            .await
            .unwrap_err();
        assert!(matches!(err, BlobError::TooLarge { .. }), "{err}");

        // Shutdown writes the queued record, then refuses new ones.
        writer.shutdown().await;
        let archived = first.await.unwrap().unwrap();
        let read = store
            .read_archive_segment(&archived.segment_key)
            .await
            .unwrap();
        assert_eq!(read.len(), 1);
        assert_eq!(read[0].body.len(), big.len());
        let err = writer
            .append(record(workspace, Timestamp::now(), b"late"))
            .await
            .unwrap_err();
        assert!(matches!(err, BlobError::ShuttingDown), "{err}");
    }

    #[tokio::test]
    async fn segments_on_disk_are_listed_and_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let store = BlobStore::open(&url::Url::from_directory_path(dir.path()).unwrap())
            .await
            .unwrap();
        let writer = ArchiveWriter::start(store.clone(), config("disk"));
        let workspace = WorkspaceId::new_v7();
        let first = record(workspace, Timestamp::now(), b"one");
        let archived = writer.append(first.clone()).await.unwrap();
        let second = record(workspace, Timestamp::now(), b"two");
        writer.append(second.clone()).await.unwrap();
        writer.shutdown().await;

        assert!(dir.path().join(&*archived.segment_key).is_file());
        let segments = store.list_archive_segments(workspace).await.unwrap();
        assert!(segments.contains(&archived.segment_key.to_string()));
        let mut read = Vec::new();
        for key in &segments {
            read.extend(store.read_archive_segment(key).await.unwrap());
        }
        assert_eq!(read, [first, second]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn records_are_not_acknowledged_when_their_segment_cannot_be_written() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let store = BlobStore::open(&url::Url::from_directory_path(dir.path()).unwrap())
            .await
            .unwrap();
        let writer = ArchiveWriter::start(store, config("n"));
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
        let result = writer
            .append(record(WorkspaceId::new_v7(), Timestamp::now(), b"lost"))
            .await;
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let err = result.unwrap_err();
        assert!(matches!(err, BlobError::Unavailable { .. }), "{err}");
        // Failures before the shutdown are not its own.
        assert_eq!(writer.shutdown().await, 0);

        // Records whose segment fails while shutdown flushes them are
        // reported by it.
        let writer = Arc::new(ArchiveWriter::start(
            BlobStore::open(&url::Url::from_directory_path(dir.path()).unwrap())
                .await
                .unwrap(),
            ArchiveConfig {
                flush_interval: Duration::from_secs(3_600),
                ..config("n")
            },
        ));
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
        let pending: Vec<_> = (0..3)
            .map(|_| {
                let writer = Arc::clone(&writer);
                let record = record(WorkspaceId::new_v7(), Timestamp::now(), b"lost");
                tokio::spawn(async move { writer.append(record).await })
            })
            .collect();
        tokio::time::sleep(Duration::from_millis(50)).await;
        let lost = writer.shutdown().await;
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(lost, 3);
        for task in pending {
            assert!(task.await.unwrap().is_err());
        }
    }

    #[tokio::test]
    async fn a_writer_debugs_as_its_budget() {
        let writer = ArchiveWriter::start(
            BlobStore::in_memory(),
            ArchiveConfig {
                buffer_bytes: 10 * PERMIT_BYTES + 1,
                ..config("node-debug")
            },
        );
        assert_eq!(
            format!("{writer:?}"),
            "ArchiveWriter { budget_permits: 11, .. }"
        );
        writer.shutdown().await;
    }

    #[tokio::test]
    async fn a_record_takes_its_envelope_body_and_overhead_from_the_buffer() {
        let writer = ArchiveWriter::start(
            BlobStore::in_memory(),
            ArchiveConfig {
                buffer_bytes: PERMIT_BYTES,
                ..config("node-overhead")
            },
        );
        let workspace = WorkspaceId::new_v7();
        let at = Timestamp::parse("2026-10-27T17:00:00Z").unwrap();
        let envelope = record(workspace, at, b"").envelope.to_json().unwrap().len();
        // Envelope, body and the 64 bytes of overhead fill the buffer...
        let fits = record(workspace, at, &vec![b'x'; PERMIT_BYTES - 64 - envelope]);
        writer.try_append(fits).await.unwrap();
        // ...and one byte more does not fit at all.
        let over = record(workspace, at, &vec![b'x'; PERMIT_BYTES - 63 - envelope]);
        assert!(matches!(
            writer.try_append(over).await,
            Err(BlobError::TooLarge { limit }) if limit == 1_024
        ));
        writer.shutdown().await;
    }

    #[tokio::test]
    async fn a_group_closes_at_either_limit_without_its_interval() {
        let at = Timestamp::parse("2026-10-27T17:00:00Z").unwrap();
        let workspace = WorkspaceId::new_v7();
        let body = [b'x'; 1_000];
        let envelope = record(workspace, at, &body)
            .envelope
            .to_json()
            .unwrap()
            .len();
        let counted = envelope + body.len() + RECORD_OVERHEAD;
        // The record limit alone, or the byte limit alone, closes a group of
        // four records long before the interval.
        for (max_group_bytes, max_group_records) in [(usize::MAX, 4), (4 * counted, usize::MAX)] {
            let writer = Arc::new(ArchiveWriter::start(
                BlobStore::in_memory(),
                ArchiveConfig {
                    flush_interval: Duration::from_secs(3_600),
                    max_group_bytes,
                    max_group_records,
                    ..config("n")
                },
            ));
            let tasks: Vec<_> = (0..4)
                .map(|_| {
                    let writer = Arc::clone(&writer);
                    let record = record(workspace, at, &body);
                    tokio::spawn(async move { writer.append(record).await.unwrap() })
                })
                .collect();
            let mut keys = BTreeSet::new();
            for task in tasks {
                let archived = tokio::time::timeout(Duration::from_secs(10), task)
                    .await
                    .unwrap_or_else(|_| {
                        panic!("no flush at {max_group_bytes} bytes or {max_group_records} records")
                    })
                    .unwrap();
                keys.insert(archived.segment_key);
            }
            assert_eq!(keys.len(), 1);
            writer.shutdown().await;
        }
    }

    #[tokio::test]
    async fn an_urgent_record_closes_a_group_a_plain_record_opened() {
        let store = BlobStore::in_memory();
        let writer = Arc::new(ArchiveWriter::start(
            store.clone(),
            ArchiveConfig {
                // Far beyond the test's run time: only urgency triggers.
                flush_interval: Duration::from_secs(3_600),
                ..config("n")
            },
        ));
        let workspace = WorkspaceId::new_v7();
        let plain = {
            let writer = Arc::clone(&writer);
            let record = record(workspace, Timestamp::now(), b"plain");
            tokio::spawn(async move { writer.append(record).await.unwrap() })
        };
        // The plain record reaches the collector first and opens the group.
        tokio::time::sleep(Duration::from_millis(50)).await;
        let urgent = tokio::time::timeout(
            Duration::from_secs(10),
            writer.append_urgent(record(workspace, Timestamp::now(), b"urgent")),
        )
        .await
        .expect("an urgent record closes the group it joins")
        .unwrap();
        let plain = tokio::time::timeout(Duration::from_secs(10), plain)
            .await
            .expect("the plain record is written with the group")
            .unwrap();
        assert_eq!(plain.segment_key, urgent.segment_key);
        writer.shutdown().await;
    }
}
