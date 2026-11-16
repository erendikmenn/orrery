//! The group-commit writer.
//!
//! Callers hand a [`WriteBatch`] to the writer and wait until it is stored.
//! The writer collects the batches of concurrent callers and inserts them
//! together, one `INSERT` per table, when the collected rows reach
//! `max_batch_rows` or `max_batch_bytes`, or `flush_interval` after the
//! first of them arrived, whichever comes first. A caller's write returns
//! only after every insert containing its rows succeeded, so an
//! acknowledged write is durable and visible.
//!
//! Memory is bounded: queued and in-flight writes hold permits of a byte
//! budget (`buffer_bytes`). When the budget is exhausted, [`write`] waits
//! (backpressure) and [`try_write`] fails with
//! [`StorageError::Overloaded`]. At most `max_concurrent_inserts` inserts
//! run at once. [`shutdown`] stops accepting writes and flushes everything
//! queued.
//!
//! An insert block spanning many month partitions is split, so no insert
//! exceeds ClickHouse's `max_partitions_per_insert_block`. A failed insert
//! is retried with backoff when the error is transient; if a group still
//! fails, each write of the group is retried alone, so one bad write cannot
//! fail the writes it was grouped with. Retried inserts can store an event
//! twice, which merges idempotently (only `event_count` grows).
//!
//! [`write`]: EventWriter::write
//! [`try_write`]: EventWriter::try_write
//! [`shutdown`]: EventWriter::shutdown

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use clickhouse::Client;
use orrery_core::metrics::{OutcomeLabels, gauge_value, metrics};
use orrery_core::run::{Payload, RunEvent, RunFields};
use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore, mpsc, oneshot};
use tokio::task::JoinSet;

use crate::ch::classify;
use crate::ch::rows::{AttachmentRow, EventRow, FeedbackRow, month_partition};
use crate::error::StorageError;
use crate::storage::WriteBatch;

/// The most month partitions one insert may span (ClickHouse refuses more
/// than `max_partitions_per_insert_block`, 100 by default).
const MAX_PARTITIONS_PER_INSERT: usize = 64;
/// Byte budget accounting unit.
const PERMIT_BYTES: usize = 1_024;

/// Tuning of the group-commit writer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WriterConfig {
    /// Flush when the collected rows reach this count.
    pub max_batch_rows: usize,
    /// Flush when the collected writes reach this many bytes (estimated).
    pub max_batch_bytes: usize,
    /// Flush at the latest this long after the first collected write.
    pub flush_interval: Duration,
    /// Bytes of queued and in-flight writes before callers wait.
    pub buffer_bytes: usize,
    /// Inserts running at once.
    pub max_concurrent_inserts: usize,
    /// Time limit of one insert (sending and server processing).
    pub insert_timeout: Duration,
    /// Retries of an insert that failed with a transient error.
    pub insert_retries: u32,
    /// Time limit of a write across its attempts: an unanswering
    /// ClickHouse fails a write after this long, well within the SDKs'
    /// request timeouts, instead of after every attempt's timeout.
    pub write_deadline: Duration,
}

impl Default for WriterConfig {
    fn default() -> Self {
        Self {
            max_batch_rows: 100_000,
            max_batch_bytes: 8 * 1024 * 1024,
            flush_interval: Duration::from_millis(250),
            buffer_bytes: 256 * 1024 * 1024,
            max_concurrent_inserts: 8,
            insert_timeout: Duration::from_secs(20),
            insert_retries: 2,
            write_deadline: Duration::from_secs(30),
        }
    }
}

/// One caller's write waiting to be stored.
struct Pending {
    batch: WriteBatch,
    rows: usize,
    bytes: usize,
    _permit: OwnedSemaphorePermit,
    _buffered: Buffered,
    done: oneshot::Sender<Result<(), StorageError>>,
}

/// Bytes counted in `orrery_writer_buffered_bytes` while a write is queued
/// or in flight.
struct Buffered(i64);

impl Buffered {
    fn new(bytes: usize) -> Self {
        let bytes = gauge_value(bytes);
        metrics().writer_buffered_bytes.inc_by(bytes);
        Self(bytes)
    }
}

impl Drop for Buffered {
    fn drop(&mut self) {
        metrics().writer_buffered_bytes.dec_by(self.0);
    }
}

/// The writer handle shared by every caller.
pub(crate) struct EventWriter {
    sender: std::sync::Mutex<Option<mpsc::Sender<Pending>>>,
    budget: Arc<Semaphore>,
    budget_permits: u32,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Writes that could not be stored, since the writer started.
    failed: Arc<AtomicUsize>,
}

impl std::fmt::Debug for EventWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventWriter")
            .field("budget_permits", &self.budget_permits)
            .finish_non_exhaustive()
    }
}

impl EventWriter {
    /// Starts the writer's collector task on the current Tokio runtime.
    pub(crate) fn start(client: Client, config: WriterConfig) -> Self {
        let budget_permits =
            u32::try_from(config.buffer_bytes.div_ceil(PERMIT_BYTES).max(1)).unwrap_or(u32::MAX);
        // The channel only carries handles; memory is bounded by the budget.
        let (sender, receiver) = mpsc::channel(16_384);
        let failed = Arc::new(AtomicUsize::new(0));
        let task = tokio::spawn(collect(client, config, receiver, Arc::clone(&failed)));
        Self {
            sender: std::sync::Mutex::new(Some(sender)),
            budget: Arc::new(Semaphore::new(budget_permits as usize)),
            budget_permits,
            task: Mutex::new(Some(task)),
            failed,
        }
    }

    fn permits_for(&self, bytes: usize) -> Result<u32, StorageError> {
        let permits = u32::try_from(bytes.div_ceil(PERMIT_BYTES).max(1)).unwrap_or(u32::MAX);
        if permits > self.budget_permits {
            return Err(StorageError::TooLarge {
                limit: self.budget_permits as usize * PERMIT_BYTES,
            });
        }
        Ok(permits)
    }

    fn sender(&self) -> Result<mpsc::Sender<Pending>, StorageError> {
        self.sender
            .lock()
            .map_err(|_| StorageError::ShuttingDown)?
            .clone()
            .ok_or(StorageError::ShuttingDown)
    }

    #[cfg(feature = "testing")]
    pub(super) async fn hold_budget(&self) -> Result<OwnedSemaphorePermit, StorageError> {
        Arc::clone(&self.budget)
            .acquire_many_owned(self.budget_permits)
            .await
            .map_err(|_| StorageError::ShuttingDown)
    }

    /// Stores `batch`, waiting for buffer space if needed.
    pub(crate) async fn write(&self, batch: WriteBatch) -> Result<(), StorageError> {
        if batch.is_empty() {
            return Ok(());
        }
        batch.check_scope()?;
        let bytes = estimated_bytes(&batch);
        let permits = self.permits_for(bytes)?;
        let sender = self.sender()?;
        let permit = Arc::clone(&self.budget)
            .acquire_many_owned(permits)
            .await
            .map_err(|_| StorageError::ShuttingDown)?;
        Self::submit(sender, batch, bytes, permit).await
    }

    /// Stores `batch`, or fails with [`StorageError::Overloaded`] at once
    /// when the buffer is full.
    pub(crate) async fn try_write(&self, batch: WriteBatch) -> Result<(), StorageError> {
        if batch.is_empty() {
            return Ok(());
        }
        batch.check_scope()?;
        let bytes = estimated_bytes(&batch);
        let permits = self.permits_for(bytes)?;
        let sender = self.sender()?;
        let permit = Arc::clone(&self.budget)
            .try_acquire_many_owned(permits)
            .map_err(|err| match err {
                tokio::sync::TryAcquireError::Closed => StorageError::ShuttingDown,
                tokio::sync::TryAcquireError::NoPermits => StorageError::Overloaded,
            })?;
        Self::submit(sender, batch, bytes, permit).await
    }

    async fn submit(
        sender: mpsc::Sender<Pending>,
        batch: WriteBatch,
        bytes: usize,
        permit: OwnedSemaphorePermit,
    ) -> Result<(), StorageError> {
        let (done, result) = oneshot::channel();
        let pending = Pending {
            rows: batch.len(),
            batch,
            bytes,
            _permit: permit,
            _buffered: Buffered::new(bytes),
            done,
        };
        sender
            .send(pending)
            .await
            .map_err(|_| StorageError::ShuttingDown)?;
        // Release the sender before waiting: the collector learns about a
        // shutdown when every sender is gone.
        drop(sender);
        // The collector always answers; a dropped answer means it stopped.
        result.await.unwrap_or(Err(StorageError::ShuttingDown))
    }

    /// Stops accepting writes, stores everything queued and waits for
    /// every insert to finish (each within the write deadline). Later
    /// writes fail with [`StorageError::ShuttingDown`]. Returns how many
    /// writes failed meanwhile.
    pub(crate) async fn shutdown(&self) -> usize {
        let before = self.failed.load(Ordering::Relaxed);
        let sender = self.sender.lock().ok().and_then(|mut s| s.take());
        drop(sender);
        self.budget.close();
        orrery_core::failpoint::crash(orrery_core::failpoint::SHUTDOWN_FLUSHING_BUFFERS);
        let task = self.task.lock().await.take();
        if let Some(task) = task
            && let Err(err) = task.await
        {
            tracing::error!(%err, "the storage writer task failed");
        }
        self.failed.load(Ordering::Relaxed).saturating_sub(before)
    }
}

/// The writes collected for one insert.
struct Group {
    writes: Vec<Pending>,
    rows: usize,
    bytes: usize,
    urgent: bool,
}

impl Group {
    fn new(first: Pending) -> Self {
        Self {
            rows: first.rows,
            bytes: first.bytes,
            urgent: first.batch.urgent,
            writes: vec![first],
        }
    }

    fn add(&mut self, pending: Pending) {
        self.rows += pending.rows;
        self.bytes += pending.bytes;
        self.urgent |= pending.batch.urgent;
        self.writes.push(pending);
    }

    fn is_full(&self, config: &WriterConfig) -> bool {
        self.rows >= config.max_batch_rows || self.bytes >= config.max_batch_bytes
    }
}

/// Collects pending writes into groups and dispatches their inserts.
///
/// A group closes when it is full or `flush_interval` after its first
/// write. An urgent write (a single operation sent from the traced code)
/// closes it without waiting for the interval, but still takes every
/// write already queued, so a burst of single operations becomes a few
/// inserts instead of one each. While a closed group waits for an insert
/// slot it keeps taking queued writes, up to its limits.
async fn collect(
    client: Client,
    config: WriterConfig,
    mut receiver: mpsc::Receiver<Pending>,
    failed: Arc<AtomicUsize>,
) {
    let slots = Arc::new(Semaphore::new(config.max_concurrent_inserts.max(1)));
    let mut inserts = JoinSet::new();
    let config = Arc::new(config);
    while let Some(first) = receiver.recv().await {
        let deadline = tokio::time::Instant::now() + config.flush_interval;
        let mut group = Group::new(first);
        while !group.is_full(&config) {
            if group.urgent {
                match receiver.try_recv() {
                    Ok(pending) => group.add(pending),
                    Err(_) => break,
                }
                continue;
            }
            tokio::select! {
                biased;
                next = receiver.recv() => match next {
                    Some(pending) => group.add(pending),
                    None => break,
                },
                () = tokio::time::sleep_until(deadline) => break,
            }
        }
        // Reap finished inserts so the set does not grow.
        while inserts.try_join_next().is_some() {}
        let acquire = Arc::clone(&slots).acquire_owned();
        tokio::pin!(acquire);
        let slot = loop {
            if group.is_full(&config) {
                break (&mut acquire).await;
            }
            tokio::select! {
                biased;
                slot = &mut acquire => break slot,
                next = receiver.recv() => match next {
                    Some(pending) => group.add(pending),
                    None => break (&mut acquire).await,
                },
            }
        };
        let Ok(slot) = slot else {
            break;
        };
        let client = client.clone();
        let config = Arc::clone(&config);
        let failed = Arc::clone(&failed);
        inserts.spawn(async move {
            let _slot = slot;
            let lost = store_group(&client, &config, group.writes).await;
            failed.fetch_add(lost, Ordering::Relaxed);
        });
    }
    // The channel closed (shutdown) and every queued write was taken:
    // wait for the inserts in flight.
    while inserts.join_next().await.is_some() {}
}

/// Inserts a group and answers its callers; returns how many of its
/// writes failed.
async fn store_group(client: &Client, config: &WriterConfig, group: Vec<Pending>) -> usize {
    let started = Instant::now();
    let rows: usize = group.iter().map(|p| p.rows).sum();
    let bytes: usize = group.iter().map(|p| p.bytes).sum();
    let writes = group.len();
    let batches: Vec<&WriteBatch> = group.iter().map(|p| &p.batch).collect();
    let result = insert_with_retries(client, config, &batches).await;
    let m = metrics();
    m.writer_group_duration
        .observe(started.elapsed().as_secs_f64());
    #[allow(clippy::cast_precision_loss)]
    {
        m.writer_group_rows.observe(rows as f64);
        m.writer_group_bytes.observe(bytes as f64);
        m.writer_group_writes.observe(writes as f64);
    }
    let outcome = match &result {
        Ok(()) => "ok",
        Err(err) if writes > 1 && !err.is_retryable() => "split",
        Err(err) => err.kind(),
    };
    m.writer_groups
        .get_or_create(&OutcomeLabels { outcome })
        .inc();
    match result {
        Ok(()) => {
            tracing::debug!(
                writes,
                rows,
                bytes,
                elapsed_ms = started.elapsed().as_millis(),
                "storage group committed"
            );
            for pending in group {
                let _ = pending.done.send(Ok(()));
            }
            0
        }
        Err(err) if writes > 1 && !err.is_retryable() => {
            tracing::warn!(writes, rows, error = %err, "group insert failed; retrying each write alone");
            let mut lost = 0;
            for pending in group {
                let alone = insert_with_retries(client, config, &[&pending.batch]).await;
                if let Err(err) = &alone {
                    tracing::error!(rows = pending.rows, error = %err, "write failed");
                    lost += 1;
                }
                let _ = pending.done.send(alone);
            }
            lost
        }
        Err(err) => {
            tracing::error!(writes, rows, error = %err, "group insert failed");
            for pending in group {
                let _ = pending.done.send(Err(clone_error(&err)));
            }
            writes
        }
    }
}

fn clone_error(err: &StorageError) -> StorageError {
    match err {
        StorageError::Unavailable {
            summary,
            diagnostic,
        } => StorageError::Unavailable {
            summary: summary.clone(),
            diagnostic: diagnostic.clone(),
        },
        StorageError::Backend {
            summary,
            diagnostic,
        } => StorageError::Backend {
            summary: summary.clone(),
            diagnostic: diagnostic.clone(),
        },
        StorageError::Corrupt(message) => StorageError::Corrupt(message.clone()),
        StorageError::Invalid(err) => StorageError::Invalid(err.clone()),
        StorageError::InvalidCursor => StorageError::InvalidCursor,
        StorageError::CursorVersionUnsupported => StorageError::CursorVersionUnsupported,
        StorageError::Overloaded => StorageError::Overloaded,
        StorageError::TooLarge { limit } => StorageError::TooLarge { limit: *limit },
        StorageError::ShuttingDown => StorageError::ShuttingDown,
    }
}

pub(crate) async fn insert_with_retries(
    client: &Client,
    config: &WriterConfig,
    batches: &[&WriteBatch],
) -> Result<(), StorageError> {
    let deadline = tokio::time::Instant::now() + config.write_deadline;
    let mut attempt = 0;
    loop {
        let attempted = tokio::time::timeout_at(deadline, insert_batches(client, config, batches))
            .await
            .unwrap_or_else(|_| Err(deadline_passed(config)));
        match attempted {
            Ok(()) => return Ok(()),
            Err(err) if err.is_retryable() && attempt < config.insert_retries => {
                attempt += 1;
                let backoff = Duration::from_millis(100 * 2_u64.pow(attempt));
                if tokio::time::Instant::now() + backoff >= deadline {
                    return Err(err);
                }
                tracing::warn!(attempt, error = %err, "insert failed; retrying");
                metrics().writer_insert_retries.inc();
                tokio::time::sleep(backoff).await;
            }
            Err(err) => return Err(err),
        }
    }
}

/// The error of a write whose deadline passed.
fn deadline_passed(config: &WriterConfig) -> StorageError {
    StorageError::Unavailable {
        summary: "ClickHouse did not store the write in time".to_owned(),
        diagnostic: format!(
            "no answer within the write deadline of {:?}",
            config.write_deadline
        ),
    }
}

/// Inserts the rows of `batches`: events, then feedback, then attachments,
/// each split so that no insert spans too many month partitions.
async fn insert_batches(
    client: &Client,
    config: &WriterConfig,
    batches: &[&WriteBatch],
) -> Result<(), StorageError> {
    let events: Vec<&RunEvent> = batches.iter().flat_map(|b| b.events.iter()).collect();
    for chunk in by_partition(events, |e| month_partition(e.identity.start_time)) {
        let mut insert = client
            .insert::<EventRow<'_>>("run_events")
            .await
            .map_err(|e| classify(&e))?
            .with_timeouts(Some(config.insert_timeout), Some(config.insert_timeout));
        for event in chunk {
            insert
                .write(&EventRow::from(event))
                .await
                .map_err(|e| classify(&e))?;
        }
        insert.end().await.map_err(|e| classify(&e))?;
    }

    let feedback: Vec<FeedbackRow> = batches
        .iter()
        .flat_map(|b| {
            let workspace = b.scope.workspace_id();
            b.feedback
                .iter()
                .map(move |w| FeedbackRow::new(workspace, &w.feedback, w.deleted))
        })
        .collect();
    for chunk in by_partition(feedback.iter().collect(), |row| row.partition()) {
        let mut insert = client
            .insert::<FeedbackRow>(super::feedback::TABLE)
            .await
            .map_err(|e| classify(&e))?
            .with_timeouts(Some(config.insert_timeout), Some(config.insert_timeout));
        for row in chunk {
            insert.write(row).await.map_err(|e| classify(&e))?;
        }
        insert.end().await.map_err(|e| classify(&e))?;
    }

    let attachments = batches.iter().flat_map(|b| b.attachments.iter()).collect();
    for chunk in by_partition(attachments, |a| month_partition(a.identity.start_time)) {
        let mut insert = client
            .insert::<AttachmentRow<'_>>("run_attachments")
            .await
            .map_err(|e| classify(&e))?
            .with_timeouts(Some(config.insert_timeout), Some(config.insert_timeout));
        for attachment in chunk {
            insert
                .write(&AttachmentRow::from(attachment))
                .await
                .map_err(|e| classify(&e))?;
        }
        insert.end().await.map_err(|e| classify(&e))?;
    }
    Ok(())
}

/// Splits rows into chunks spanning at most [`MAX_PARTITIONS_PER_INSERT`]
/// partitions each (a single chunk in the common case).
fn by_partition<T>(rows: Vec<T>, partition: impl Fn(&T) -> u32) -> Vec<Vec<T>> {
    if rows.is_empty() {
        return Vec::new();
    }
    let mut groups: BTreeMap<u32, Vec<T>> = BTreeMap::new();
    for row in rows {
        groups.entry(partition(&row)).or_default().push(row);
    }
    let mut chunks = Vec::new();
    let mut current = Vec::new();
    let mut partitions = 0;
    for (_, rows) in groups {
        if partitions == MAX_PARTITIONS_PER_INSERT {
            chunks.push(std::mem::take(&mut current));
            partitions = 0;
        }
        current.extend(rows);
        partitions += 1;
    }
    chunks.push(current);
    chunks
}

/// An estimate of the memory a write holds while queued.
fn estimated_bytes(batch: &WriteBatch) -> usize {
    const FEEDBACK_FIXED: usize = 512;
    let json = |v: &Option<serde_json::Value>| v.as_ref().map_or(0, |v| v.to_string().len());
    let events: usize = batch.events.iter().map(estimated_event_bytes).sum();
    let feedback: usize = batch
        .feedback
        .iter()
        .map(|w| {
            let f = &w.feedback;
            FEEDBACK_FIXED
                + f.key.len()
                + f.comment.as_ref().map_or(0, String::len)
                + json(&f.value)
                + json(&f.correction)
                + json(&f.extra)
                + json(&f.source_metadata)
                + json(&f.feedback_config)
        })
        .sum();
    let attachments: usize = batch
        .attachments
        .iter()
        .map(|a| 256 + a.attachment.name.len() + a.attachment.blob_key.len())
        .sum();
    events + feedback + attachments
}

/// An estimate of the memory an event holds while queued.
fn estimated_event_bytes(event: &RunEvent) -> usize {
    const FIXED: usize = 256;
    let f: &RunFields = &event.fields;
    let text = |s: &Option<String>| s.as_ref().map_or(0, String::len);
    let payload = |p: &Option<Payload>| {
        p.as_ref().map_or(0, |p| {
            p.text.len() + p.pointer.as_ref().map_or(0, |r| r.key().len() + 100)
        })
    };
    FIXED
        + text(&f.name)
        + f.run_type.as_ref().map_or(0, |t| t.as_str().len())
        + text(&f.dotted_order)
        + text(&f.thread_id)
        + text(&f.model)
        + text(&f.provider)
        + f.tags
            .as_ref()
            .map_or(0, |t| t.iter().map(|s| s.len() + 24).sum())
        + f.metadata
            .as_ref()
            .map_or(0, |m| m.iter().map(|(k, v)| k.len() + v.len() + 48).sum())
        + payload(&f.inputs)
        + payload(&f.outputs)
        + payload(&f.error)
        + payload(&f.events)
        + payload(&f.extra)
        + payload(&f.serialized)
        + text(&f.usage_details)
        + text(&f.attributes)
        + text(&f.links)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_are_split_by_partition() {
        let rows: Vec<u32> = (0..200).collect();
        assert_eq!(by_partition(rows.clone(), |_| 1).len(), 1);
        let chunks = by_partition(rows, |r| *r);
        assert_eq!(chunks.len(), 4);
        assert!(chunks.iter().all(|c| c.len() <= MAX_PARTITIONS_PER_INSERT));
        assert_eq!(chunks.iter().map(Vec::len).sum::<usize>(), 200);
        assert!(by_partition(Vec::<u32>::new(), |r| *r).is_empty());
    }

    #[test]
    fn defaults_follow_the_architecture() {
        let config = WriterConfig::default();
        assert_eq!(config.flush_interval, Duration::from_millis(250));
        assert_eq!(config.max_batch_bytes, 8 * 1024 * 1024);
        // A write gives up well within the SDKs' request timeouts.
        assert!(config.write_deadline <= Duration::from_secs(30));
        assert!(config.insert_timeout < config.write_deadline);
    }

    fn event(scope: orrery_core::ids::WorkspaceScope) -> RunEvent {
        use orrery_core::ids::{EventId, ProjectId, RequestId, RunId, TraceId};
        use orrery_core::run::{EventKind, EventSource, RunIdentity};
        let now = orrery_core::time::Timestamp::now();
        let run = RunId::new_v7();
        let request_id = RequestId::new_v7();
        RunEvent {
            identity: RunIdentity {
                workspace_id: scope.workspace_id(),
                project_id: ProjectId::new_v7(),
                trace_id: TraceId::from_uuid(run.as_uuid()),
                run_id: run,
                start_time: now,
            },
            event_id: EventId::derive(request_id, 0),
            seq: 1,
            kind: EventKind::Start,
            event_time: now,
            received_at: now,
            source: EventSource::Langsmith,
            request_id,
            fields: RunFields::default(),
        }
    }

    #[tokio::test]
    async fn a_write_to_an_unanswering_server_fails_by_its_deadline() {
        #[allow(clippy::disallowed_methods)]
        let scope = orrery_core::ids::WorkspaceScope::new(orrery_core::ids::WorkspaceId::new_v7());
        // A server that accepts connections and never answers.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let held = tokio::spawn(async move {
            let mut sockets = Vec::new();
            while let Ok((socket, _)) = listener.accept().await {
                sockets.push(socket);
            }
        });
        let client = Client::default().with_url(format!("http://{addr}"));
        let config = WriterConfig {
            write_deadline: Duration::from_millis(300),
            ..WriterConfig::default()
        };
        let batch = WriteBatch::of_events(scope, vec![event(scope)]);
        let started = std::time::Instant::now();
        let result = insert_with_retries(&client, &config, &[&batch]).await;
        assert!(
            matches!(result, Err(StorageError::Unavailable { .. })),
            "{result:?}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        held.abort();
    }
}
