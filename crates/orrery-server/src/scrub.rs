//! The offline archive scrub (`docs/contracts/data-model.md` section 4.4,
//! ADR 0034).
//!
//! Once a day, for each workspace with archive segments, past the delay
//! `ORRERY_ARCHIVE_SCRUB_AFTER_DAYS`, a record's redacted values are
//! removed from its archived bytes, and at the same pass the bytes of
//! tombstoned traces whatever their age, through the hours their tombstones
//! list. A rewritten segment replaces the old one in one put; a record that
//! fails the gate stays as it was and is counted in
//! `orrery_archive_scrub_failed_total`.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::time::Duration;

use anyhow::Context as _;
use orrery_blob::{ArchiveRecord, BlobStore, TombstoneKind};
use orrery_core::ids::{WorkspaceId, WorkspaceScope};
use orrery_core::metrics::metrics;
use orrery_core::time::Timestamp;
use orrery_ingest::body::BodyLimits;
use orrery_ingest::{Scrubbed, Scrubber, Tombstoned};
use orrery_meta::MetaStore;

/// The microseconds of an hour.
const HOUR_MICROS: i64 = 3_600_000_000;

/// How often the scrub runs.
pub(crate) const SCRUB_INTERVAL: Duration = Duration::from_secs(24 * 3_600);

/// What a pass did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScrubReport {
    /// Records rewritten.
    pub rewritten: usize,
    /// Records removed whole.
    pub removed: usize,
    /// Records that failed the gate and stayed.
    pub failed: usize,
    /// Segments visited.
    pub segments: usize,
}

/// The unix hour a segment key names, `archive/v1/{ws}/{y}/{m}/{d}/{h}/...`.
fn segment_hour(key: &str) -> Option<i64> {
    let mut parts = key.split('/').skip(3);
    let (y, m, d, h) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    let at = Timestamp::parse(&format!("{y}-{m}-{d}T{h}:00:00Z")).ok()?;
    Some(at.as_micros().div_euclid(HOUR_MICROS))
}

/// Whether a record's redacted values are due to go.
fn keys_are_due(record: &ArchiveRecord, cutoff: Timestamp) -> bool {
    !record.envelope.scrubbed
        && !record.envelope.redacted_keys.is_empty()
        && record.envelope.received_at <= cutoff
}

/// Processes one segment: replaces it when anything changed.
async fn scrub_segment(
    blob: &BlobStore,
    scrubber: &Scrubber,
    key: &str,
    cutoff: Timestamp,
    tombstoned: &Tombstoned,
    report: &mut ScrubReport,
) -> anyhow::Result<()> {
    let records = blob
        .read_archive_segment(key)
        .await
        .with_context(|| format!("cannot read the segment {key}"))?;
    report.segments += 1;
    let mut kept = Vec::with_capacity(records.len());
    let mut changed = false;
    for record in records {
        let scrub_keys = keys_are_due(&record, cutoff);
        let outcome = crate::scrub::scrub_record(scrubber, &record, scrub_keys, tombstoned).await;
        match outcome {
            Ok(Scrubbed::Unchanged) => kept.push(record),
            Ok(Scrubbed::Replaced(replaced)) => {
                report.rewritten += 1;
                metrics().archive_scrubbed.inc();
                changed = true;
                kept.push(*replaced);
            }
            Ok(Scrubbed::Removed) => {
                report.removed += 1;
                metrics().archive_scrubbed.inc();
                changed = true;
            }
            Err(err) => {
                report.failed += 1;
                metrics().archive_scrub_failed.inc();
                tracing::warn!(error = %err, segment = key, "an archived record was not scrubbed");
                kept.push(record);
            }
        }
    }
    if changed {
        blob.replace_archive_segment(key, &kept)
            .await
            .with_context(|| format!("cannot replace the segment {key}"))?;
    }
    Ok(())
}

/// The scrub of one record, whatever its protocol.
pub(crate) async fn scrub_record(
    scrubber: &Scrubber,
    record: &ArchiveRecord,
    scrub_keys: bool,
    tombstoned: &Tombstoned,
) -> Result<Scrubbed, orrery_ingest::ScrubError> {
    scrubber.scrub_record(record, scrub_keys, tombstoned).await
}

/// Scrubs one workspace's archive.
pub(crate) async fn scrub_workspace(
    meta: &MetaStore,
    blob: &BlobStore,
    scrubber: &Scrubber,
    workspace: WorkspaceId,
    cutoff: Timestamp,
    report: &mut ScrubReport,
) -> anyhow::Result<()> {
    #[allow(clippy::disallowed_methods)] // The archive names its workspace.
    let scope = WorkspaceScope::new(workspace);
    let progress = meta.archive_scrub();
    let done: HashSet<String> = progress
        .done_tombstones(&scope)
        .await?
        .into_iter()
        .collect();
    let entries = blob.list_tombstone_entries(workspace).await?;
    let mut tombstoned = Tombstoned::default();
    let mut tombstone_hours: BTreeSet<i64> = BTreeSet::new();
    let mut pending: Vec<String> = Vec::new();
    for (key, tombstone) in &entries {
        if tombstone.kind == TombstoneKind::Traces {
            tombstoned
                .traces
                .extend(tombstone.trace_ids.iter().copied());
            tombstoned.runs.extend(tombstone.run_ids.iter().copied());
            if !done.contains(key) {
                tombstone_hours.extend(tombstone.hours.iter().copied());
                if !tombstone.hours.is_empty() {
                    pending.push(key.clone());
                }
            }
        }
    }
    let cursor = progress.cursor(&scope).await?.unwrap_or(i64::MIN);
    let cutoff_hour = cutoff.as_micros().div_euclid(HOUR_MICROS);
    let mut by_hour: BTreeMap<i64, Vec<String>> = BTreeMap::new();
    for key in blob.list_archive_segments(workspace).await? {
        if let Some(hour) = segment_hour(&key) {
            by_hour.entry(hour).or_default().push(key);
        }
    }
    for (hour, keys) in by_hour {
        // A whole hour is due once it has ended before the cutoff.
        let due_by_age = hour > cursor && hour < cutoff_hour;
        if !due_by_age && !tombstone_hours.contains(&hour) {
            continue;
        }
        for key in keys {
            scrub_segment(blob, scrubber, &key, cutoff, &tombstoned, report).await?;
        }
        if due_by_age {
            progress.advance_cursor(&scope, hour).await?;
        }
    }
    for key in pending {
        progress.finish_tombstone(&scope, &key).await?;
    }
    Ok(())
}

/// One daily pass over every workspace's archive.
pub async fn scrub_archive(
    meta: &MetaStore,
    blob: &BlobStore,
    after: Duration,
) -> anyhow::Result<ScrubReport> {
    let scrubber = Scrubber::new(BodyLimits::default(), 2 * 1024 * 1024 * 1024);
    let micros = i64::try_from(after.as_micros()).unwrap_or(i64::MAX);
    let cutoff = Timestamp::now().saturating_add_micros(-micros);
    let mut report = ScrubReport::default();
    for workspace in blob.list_archive_workspaces().await? {
        if meta.workspaces().find(workspace).await?.is_none() {
            continue;
        }
        scrub_workspace(meta, blob, &scrubber, workspace, cutoff, &mut report).await?;
    }
    Ok(report)
}
