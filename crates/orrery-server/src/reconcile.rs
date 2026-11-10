//! Re-applying deletions after a crash or restore (ADR 0034,
//! `docs/contracts/data-model.md` section 4.4).
//!
//! Tombstones and erasure markers live in the blob store, outside
//! Postgres and ClickHouse, so a restore of either database can bring back
//! what was deleted. This loop reads them at start and hourly: it finishes
//! or repeats erasures from their markers; rebuilds the trace fence from
//! tombstones, and schedules removal of any tombstoned trace whose rows
//! came back; and re-shreds workspace data keys created before a shred
//! tombstone, never later ones. It is idempotent.

use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use orrery_blob::{BlobStore, TombstoneKind};
use orrery_core::ids::{WorkspaceId, WorkspaceScope};
use orrery_core::time::Timestamp;
use orrery_meta::MetaStore;
use orrery_storage::{MAX_TRACE_DELETE, Storage};

use crate::erase::{erase_leftovers, erase_workspace};

/// How often the reconcile runs.
pub(crate) const RECONCILE_INTERVAL: Duration = Duration::from_secs(3_600);

/// What a reconcile did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReconcileReport {
    /// Erasures finished or repeated.
    pub erasures: usize,
    /// Tombstoned traces fenced again.
    pub traces_fenced: usize,
    /// Deletions scheduled again for rows that came back.
    pub deletions_scheduled: usize,
    /// Workspace data keys shredded again.
    pub keys_shredded: u64,
    /// Erasures or workspaces that could not be processed; the rest of the
    /// reconcile still ran.
    pub failures: usize,
}

/// Runs the reconcile once.
pub async fn reconcile(
    meta: &MetaStore,
    storage: &Arc<dyn Storage>,
    blob: &BlobStore,
) -> anyhow::Result<ReconcileReport> {
    let mut report = ReconcileReport::default();
    for marker in blob
        .list_erasure_markers()
        .await
        .context("cannot list erasure markers")?
    {
        let workspace = marker.workspace_id;
        match reconcile_erasure(meta, storage, blob, workspace).await {
            Ok(true) => report.erasures += 1,
            Ok(false) => {}
            Err(err) => {
                tracing::warn!(error = %err, %workspace, "repeating an erasure failed");
                report.failures += 1;
            }
        }
    }
    for workspace in blob
        .list_tombstone_workspaces()
        .await
        .context("cannot list tombstones")?
    {
        // A failure stays with this workspace; the loop runs again in an
        // hour and the others are not left waiting.
        let outcome = async {
            if meta.workspaces().find(workspace).await?.is_none() {
                return Ok::<(), anyhow::Error>(());
            }
            reconcile_workspace(meta, storage, blob, workspace, &mut report).await
        }
        .await;
        if let Err(err) = outcome {
            tracing::warn!(error = %err, %workspace, "reconciling a workspace failed");
            report.failures += 1;
        }
    }
    Ok(report)
}

/// Repeats the erasure of `workspace` from its marker, or, with its
/// Postgres row already gone, removes what a late writer or a restored
/// store left behind. Whether anything was done.
async fn reconcile_erasure(
    meta: &MetaStore,
    storage: &Arc<dyn Storage>,
    blob: &BlobStore,
    workspace: WorkspaceId,
) -> anyhow::Result<bool> {
    if meta.workspaces().find(workspace).await?.is_some() {
        erase_workspace(meta, storage, blob, workspace, Duration::ZERO)
            .await
            .with_context(|| format!("cannot erase workspace {workspace}"))?;
        return Ok(true);
    }
    #[allow(clippy::disallowed_methods)] // The marker names its workspace.
    let scope = WorkspaceScope::new(workspace);
    if storage.workspace_has_rows(&scope).await? || blob.workspace_has_blobs(workspace).await? {
        erase_leftovers(storage, blob, workspace).await?;
        return Ok(true);
    }
    Ok(false)
}

async fn reconcile_workspace(
    meta: &MetaStore,
    storage: &Arc<dyn Storage>,
    blob: &BlobStore,
    workspace: WorkspaceId,
    report: &mut ReconcileReport,
) -> anyhow::Result<()> {
    #[allow(clippy::disallowed_methods)] // The tombstone names its workspace.
    let scope = WorkspaceScope::new(workspace);
    let deletions = meta.trace_deletions();
    for tombstone in blob.list_tombstones(workspace).await? {
        match tombstone.kind {
            TombstoneKind::Traces => {
                deletions.fence_runs(&scope, &tombstone.run_ids).await?;
                let fenced = deletions.fenced_among(&scope, &tombstone.trace_ids).await?;
                let missing: Vec<_> = tombstone
                    .trace_ids
                    .iter()
                    .copied()
                    .filter(|trace| !fenced.contains(trace))
                    .collect();
                if !missing.is_empty() {
                    deletions
                        .fence_only(&scope, tombstone.project_id, &missing)
                        .await?;
                    report.traces_fenced += missing.len();
                }
                // A cascade can leave a tombstone over the cap of one read.
                let mut stored = Vec::new();
                for chunk in tombstone.trace_ids.chunks(MAX_TRACE_DELETE) {
                    let footprints = storage
                        .trace_footprints(&scope, chunk)
                        .await
                        .context("cannot read tombstoned traces")?;
                    stored.extend(footprints.iter().map(|f| f.trace_id));
                }
                if !stored.is_empty() {
                    deletions
                        .fence(
                            &scope,
                            tombstone.project_id,
                            &stored,
                            "reconcile",
                            Timestamp::now(),
                        )
                        .await?;
                    report.deletions_scheduled += 1;
                }
            }
            TombstoneKind::Project => {
                if let Some(project) = tombstone.project_id {
                    meta.projects().delete(&scope, project).await?;
                }
            }
            TombstoneKind::Shred => {
                if let Some(created_before) = tombstone.created_before {
                    report.keys_shredded += meta
                        .provider_credentials()
                        .shred_before(&scope, created_before)
                        .await?;
                }
            }
        }
    }
    Ok(())
}
