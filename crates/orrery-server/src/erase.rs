//! Workspace erasure (`docs/contracts/data-model.md` section 4.4, ADR
//! 0034). `orrery admin erase-workspace` revokes the workspace's API keys,
//! writes a marker outside the workspace's prefixes, waits for requests in
//! flight, then removes its ClickHouse rows, its blobs and its Postgres
//! rows. It is idempotent: a crash half way, or a restored deployment, is
//! finished by the reconcile from the marker.

use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use orrery_blob::{BlobStore, ErasureMarker};
use orrery_core::ids::{WorkspaceId, WorkspaceScope};
use orrery_core::time::Timestamp;
use orrery_meta::MetaStore;
use orrery_queue::{JobQueue, QueueConfig};
use orrery_storage::{ClickHouseStorage, Storage};
use serde_json::json;

use crate::config::Config;

/// Longer than the 10 s API key cache and the 60 s the deferred queue holds
/// updates, the same reasoning as a trace deletion.
const SETTLE: Duration = orrery_api::deletion::TRACE_DELETE_SETTLE;

/// `orrery admin erase-workspace`.
pub(crate) async fn erase_command(
    meta: &MetaStore,
    config: &Config,
    workspace: WorkspaceId,
) -> anyhow::Result<serde_json::Value> {
    let storage = Arc::new(
        ClickHouseStorage::new(config.clickhouse.clone()).context("invalid ClickHouse settings")?,
    ) as Arc<dyn Storage>;
    let blob = BlobStore::open(&config.blob_url)
        .await
        .context("cannot open the blob store")?;
    let removed = erase_workspace(meta, &storage, &blob, workspace, SETTLE).await?;
    Ok(json!({ "workspace_id": workspace, "blobs_removed": removed, "erased": true }))
}

/// Erases `workspace`: revokes keys, writes the marker, waits `settle`,
/// then removes rows, blobs and Postgres data. Returns the blobs removed.
pub async fn erase_workspace(
    meta: &MetaStore,
    storage: &Arc<dyn Storage>,
    blob: &BlobStore,
    workspace: WorkspaceId,
    settle: Duration,
) -> anyhow::Result<u64> {
    #[allow(clippy::disallowed_methods)] // The erasure names its workspace.
    let scope = WorkspaceScope::new(workspace);
    let queue = JobQueue::new(meta.pool().clone(), QueueConfig::default());
    refuse_requests(meta, &queue, &scope).await?;
    blob.put_erasure_marker(&ErasureMarker {
        workspace_id: workspace,
        erased_at: Timestamp::now(),
    })
    .await
    .context("cannot write the erasure marker")?;
    tokio::time::sleep(settle).await;
    // Anything minted or enqueued while the first refusal was settling
    // (a key created through a cached key, a job added before it ended).
    refuse_requests(meta, &queue, &scope).await?;
    storage
        .erase_workspace(&scope)
        .await
        .context("cannot remove the workspace's trace rows")?;
    let removed = blob
        .delete_workspace_blobs(workspace)
        .await
        .context("cannot remove the workspace's blobs")?;
    meta.workspaces()
        .erase(workspace)
        .await
        .context("cannot remove the workspace's Postgres rows")?;
    tracing::warn!(%workspace, blobs_removed = removed, "workspace erased");
    Ok(removed)
}

/// Revokes the workspace's API keys and ends its job leases: the two ways a
/// request acts in a workspace outside local mode.
async fn refuse_requests(
    meta: &MetaStore,
    queue: &JobQueue,
    scope: &WorkspaceScope,
) -> anyhow::Result<()> {
    meta.api_keys()
        .revoke_all(scope)
        .await
        .context("cannot refuse the workspace's requests")?;
    queue
        .cancel_workspace_jobs(scope)
        .await
        .context("cannot end the workspace's job leases")?;
    Ok(())
}

/// Removes what a late writer or a restored store left of an erased
/// workspace, whose Postgres row is already gone.
pub(crate) async fn erase_leftovers(
    storage: &Arc<dyn Storage>,
    blob: &BlobStore,
    workspace: WorkspaceId,
) -> anyhow::Result<()> {
    #[allow(clippy::disallowed_methods)] // The marker names its workspace.
    let scope = WorkspaceScope::new(workspace);
    storage
        .erase_workspace(&scope)
        .await
        .context("cannot remove the erased workspace's trace rows")?;
    blob.delete_workspace_blobs(workspace)
        .await
        .context("cannot remove the erased workspace's blobs")?;
    Ok(())
}
