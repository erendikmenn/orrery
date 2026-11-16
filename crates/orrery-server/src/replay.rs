//! `orrery replay`: rebuilds the trace store from the raw event archive
//! (`docs/architecture.md` section 6.6, `docs/contracts/data-model.md`
//! section 8.4).
//!
//! The archive (`ORRERY_BLOB_URL`) is replayed into the ClickHouse database
//! the settings name (`--clickhouse-database`), created and migrated if
//! needed, through the same ingest pipeline with each record's recorded
//! request id, receive time and `seq`, using the metadata store
//! (`ORRERY_DATABASE_URL`) for projects and model prices. By default a
//! workspace is replayed only into a database that holds none of its
//! events, since replaying into the original tables would count every
//! event twice; the database to rebuild into is a fresh one (replay mode
//! fresh); `--allow-existing` replays in place. Workspaces are replayed
//! `--parallel` at a time, each in archive order
//! (`docs/adr/0042-parallel-batched-archive-replay.md`).

use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::{Context as _, bail};
use futures_util::StreamExt as _;
use orrery_blob::{ArchiveConfig, ArchiveWriter, BlobStore};
use orrery_core::ids::{WorkspaceId, WorkspaceScope};
use orrery_ingest::{Ingest, IngestStores, ReplayMode};
use orrery_meta::MetaStore;
use orrery_storage::{ClickHouseStorage, Storage as _};
use serde_json::json;

use crate::config::Config;

/// Workspaces replayed at once by default.
pub const DEFAULT_PARALLEL_WORKSPACES: u16 = 4;

/// What to replay.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayOptions {
    /// The workspaces to replay; every workspace of the archive when empty.
    pub workspaces: Vec<WorkspaceId>,
    /// Replay into a database that already holds events of a workspace, in
    /// place: each record removes exactly its recorded keys. Without it the
    /// replay is into fresh tables: it also removes the current set.
    pub allow_existing: bool,
    /// Workspaces replayed at once (at least one).
    pub parallel: usize,
}

impl Default for ReplayOptions {
    fn default() -> Self {
        Self {
            workspaces: Vec::new(),
            allow_existing: false,
            parallel: usize::from(DEFAULT_PARALLEL_WORKSPACES),
        }
    }
}

/// Resolve selectors once before target checks or per-workspace dispatch.
async fn selected_workspaces(
    blob: &BlobStore,
    options: &ReplayOptions,
) -> anyhow::Result<Vec<WorkspaceId>> {
    let mut workspaces = if options.workspaces.is_empty() {
        blob.list_archive_workspaces()
            .await
            .context("cannot list the archive")?
    } else {
        options.workspaces.clone()
    };
    // A selector denotes a workspace, not another concurrent replay of it.
    // Deduplicate before both emptiness checks and independent replay states.
    workspaces.sort_unstable();
    workspaces.dedup();
    Ok(workspaces)
}

/// Replays the archive and returns the summary that `orrery replay`
/// prints.
pub async fn replay(config: &Config, options: &ReplayOptions) -> anyhow::Result<serde_json::Value> {
    let storage =
        ClickHouseStorage::new(config.clickhouse.clone()).context("invalid ClickHouse settings")?;
    storage
        .migrate()
        .await
        .context("cannot migrate the target ClickHouse database")?;
    let pool = orrery_meta::connect(&config.postgres)
        .await
        .context("cannot connect to Postgres")?;
    let meta = MetaStore::new(pool);
    let blob = BlobStore::open(&config.blob_url)
        .await
        .context("cannot open the blob store")?;
    let workspaces = selected_workspaces(&blob, options).await?;
    let mut empty = BTreeMap::new();
    for workspace in &workspaces {
        let holds = storage
            .holds_events(&WorkspaceScope::new(*workspace))
            .await
            .context("cannot read the target database")?;
        if holds && !options.allow_existing {
            bail!(
                "the target database {} already holds events of workspace {workspace}; replay into a fresh database (--clickhouse-database) or pass --allow-existing",
                config.clickhouse.database
            );
        }
        empty.insert(*workspace, !holds);
    }
    // Replayed requests are not archived again; ingest needs a writer all
    // the same.
    let archive = Arc::new(ArchiveWriter::start(blob.clone(), ArchiveConfig::default()));
    let storage = Arc::new(storage);
    let ingest = Ingest::start(
        IngestStores {
            storage: Arc::clone(&storage) as Arc<dyn orrery_storage::Storage>,
            meta: meta.clone(),
            blob,
            archive: Arc::clone(&archive),
        },
        config.ingest.clone(),
    );
    let result = async {
        ingest
            .reload_prices()
            .await
            .context("cannot load the model prices")?;
        let mode = if options.allow_existing {
            ReplayMode::InPlace
        } else {
            ReplayMode::Fresh
        };
        // Each workspace in archive order; workspaces share nothing a
        // replay orders, so several run at once.
        let mut replayed = futures_util::stream::iter(workspaces.iter().copied())
            .map(|workspace| {
                let ingest = &ingest;
                let target_empty = empty.get(&workspace).copied().unwrap_or(false);
                async move {
                    let report = ingest
                        .replay_workspace_into(workspace, mode, target_empty)
                        .await
                        .with_context(|| format!("cannot replay workspace {workspace}"));
                    (workspace, report)
                }
            })
            .buffer_unordered(options.parallel.max(1));
        let mut reports = BTreeMap::new();
        while let Some((workspace, report)) = replayed.next().await {
            let report = report?;
            reports.insert(
                workspace.to_string(),
                json!({
                    "segments": report.segments,
                    "records": report.records,
                    "written": report.written,
                    "duplicates": report.duplicates,
                    "skipped": report.skipped,
                    "failed": report.failed,
                }),
            );
        }
        anyhow::Ok(reports)
    }
    .await;
    // Updates still waiting for their run's project are written now.
    ingest.shutdown().await;
    archive.shutdown().await;
    let lost = storage.shutdown().await;
    meta.close().await;
    let reports = result?;
    if lost > 0 {
        bail!("{lost} replayed writes could not be stored");
    }
    Ok(json!({
        "database": config.clickhouse.database,
        "workspaces": reports,
    }))
}
