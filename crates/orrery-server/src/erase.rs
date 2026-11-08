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
use orrery_storage::{ClickHouseStorage, Storage};
use serde_json::json;

use crate::config::Config;

/// Longer than the 10 s API key cache and the requests in flight.
const SETTLE: Duration = Duration::from_secs(15);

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
    meta.api_keys()
        .revoke_all(&scope)
        .await
        .context("cannot refuse the workspace's requests")?;
    blob.put_erasure_marker(&ErasureMarker {
        workspace_id: workspace,
        erased_at: Timestamp::now(),
    })
    .await
    .context("cannot write the erasure marker")?;
    tokio::time::sleep(settle).await;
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
