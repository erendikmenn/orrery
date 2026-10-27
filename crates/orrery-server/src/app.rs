//! Building the process state at startup and taking it down at shutdown.
//!
//! Startup connects to every store and fails fast when one is unusable:
//! Postgres must answer and the blob store must take a write, since every
//! role needs them; ClickHouse connections are opened lazily (`/readyz`
//! reports it). Then local mode resolves its default workspace and the
//! archive writer starts. Shutdown flushes the archive
//! and trace writers together, then closes the Postgres pool.

use std::sync::Arc;

use anyhow::{Context as _, anyhow};
use orrery_api::{AppParts, AppState, AuthConfig, Authenticator};
use orrery_blob::archive::node_id;
use orrery_blob::{ArchiveConfig, ArchiveWriter, BlobError, BlobStore, UrlSigner};
use orrery_meta::MetaStore;
use orrery_storage::{ClickHouseStorage, Storage as _};

use crate::config::{AuthMode, Config};

/// The running process's stores and writers.
pub(crate) struct App {
    state: AppState,
    storage: Arc<ClickHouseStorage>,
    archive: Arc<ArchiveWriter>,
    meta: MetaStore,
}

/// A blob store error with its backend diagnostic, which names paths and
/// endpoints (never credentials): startup errors need it to be actionable.
fn blob_error(err: &BlobError) -> anyhow::Error {
    match err.diagnostic() {
        Some(diagnostic) => anyhow!("{err} ({diagnostic})"),
        None => anyhow!("{err}"),
    }
}

impl App {
    /// Connects to every store and resolves the authentication mode.
    pub(crate) async fn start(config: &Config) -> anyhow::Result<Self> {
        let storage = Arc::new(
            ClickHouseStorage::new(config.clickhouse.clone())
                .context("invalid ClickHouse settings")?,
        );
        let pool = orrery_meta::connect(&config.postgres)
            .await
            .context("cannot connect to Postgres")?;
        let meta = MetaStore::new(pool);
        let blob = BlobStore::open(&config.blob_url)
            .await
            .map_err(|err| blob_error(&err).context("cannot open the blob store"))?;
        blob.check()
            .await
            .map_err(|err| blob_error(&err).context("the blob store does not accept writes"))?;

        let mode = auth_mode(&meta, config).await?;
        let auth = Arc::new(Authenticator::new(
            meta.clone(),
            mode,
            AuthConfig::default(),
        ));
        let archive = Arc::new(ArchiveWriter::start(blob.clone(), archive_config(config)));
        let url_signer = config
            .url_signing_key
            .as_ref()
            .map(UrlSigner::new)
            .transpose()
            .context("invalid ORRERY_URL_SIGNING_KEY")?;
        tracing::info!(blob = blob.location(), "stores connected");

        let state = AppState::new(AppParts {
            storage: Arc::clone(&storage) as Arc<dyn orrery_storage::Storage>,
            meta: meta.clone(),
            blob,
            archive: Arc::clone(&archive),
            auth,
            url_signer,
            public_url: config.public_url.clone(),
        });
        Ok(Self {
            state,
            storage,
            archive,
            meta,
        })
    }

    /// The state handed to the HTTP routes.
    pub(crate) fn state(&self) -> AppState {
        self.state.clone()
    }

    /// Writes every buffered archive record and trace write, then closes
    /// the Postgres pool.
    pub(crate) async fn shutdown(self) {
        tokio::join!(self.archive.shutdown(), self.storage.shutdown());
        self.meta.close().await;
    }
}

/// The authentication mode; local mode needs its default workspace.
async fn auth_mode(meta: &MetaStore, config: &Config) -> anyhow::Result<orrery_api::AuthMode> {
    match config.auth {
        AuthMode::ApiKey => Ok(orrery_api::AuthMode::ApiKey),
        AuthMode::Local => {
            let tenant = meta
                .ensure_local_tenant()
                .await
                .context("creating the local-mode default workspace failed")?;
            tracing::info!(
                organization = %tenant.organization.id,
                workspace = %tenant.workspace.id,
                "local mode: requests without an API key act in the default workspace"
            );
            Ok(orrery_api::AuthMode::Local {
                organization_id: tenant.organization.id,
                workspace_id: tenant.workspace.id,
            })
        }
    }
}

/// The archive's group commit uses the trace writer's tuning, so a request
/// waits for both for about the same time.
fn archive_config(config: &Config) -> ArchiveConfig {
    let writer = &config.clickhouse.writer;
    ArchiveConfig {
        node: node_id(std::env::var("HOSTNAME").ok().as_deref()),
        flush_interval: writer.flush_interval,
        max_group_bytes: writer.max_batch_bytes,
        buffer_bytes: writer.buffer_bytes,
        max_concurrent_puts: writer.max_concurrent_inserts,
        ..ArchiveConfig::default()
    }
}
