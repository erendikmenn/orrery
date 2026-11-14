//! Building the process state at startup and taking it down at shutdown.
//!
//! Startup connects to every store and fails fast when one is unusable:
//! Postgres must answer and the blob store must take a write, since every
//! role needs them; ClickHouse connections are opened lazily (`/readyz`
//! reports it). Then the first tenant is bootstrapped if
//! `ORRERY_BOOTSTRAP_API_KEY` is set, local mode resolves its default
//! workspace, and the archive writer starts, then LangSmith ingest in the
//! roles that run it, the notification listener, which wakes the job
//! queue's waiting leases and keeps the caches in step with the other
//! processes, and in the `worker` and `all` roles the
//! periodic loops (the lease reaper, the queue depth, the orphaned-blob
//! sweep). Shutdown first ends
//! the queue's long polls, stops the loops, lets ingest write the updates
//! it deferred, flushes the archive and trace writers together, then
//! stops the listener and closes the Postgres pool.

use std::sync::Arc;

use anyhow::{Context as _, anyhow};
use orrery_api::{ApiConfig, AppParts, AppState, AuthConfig, Authenticator};
use orrery_blob::archive::node_id;
use orrery_blob::{ArchiveConfig, ArchiveWriter, BlobError, BlobStore, UrlSigner};
use orrery_core::api_key::ApiKey;
use orrery_ingest::{Ingest, IngestStores};
use orrery_meta::{KeyBootstrap, MetaStore, Notifications};
use orrery_storage::{ClickHouseStorage, Storage as _};

use crate::Role;
use crate::background::{LoopConfig, Loops};
use crate::config::{AuthMode, Config};

/// The running process's stores and writers.
pub(crate) struct App {
    state: AppState,
    storage: Arc<ClickHouseStorage>,
    archive: Arc<ArchiveWriter>,
    ingest: Option<Ingest>,
    meta: MetaStore,
    notifications: Notifications,
    /// The periodic loops of the `worker` and `all` roles.
    loops: Option<Loops>,
}

/// A blob store error with its backend diagnostic, which names paths and
/// endpoints (never credentials): startup errors need it to be actionable.
fn blob_error(err: &BlobError) -> anyhow::Error {
    match err.diagnostic() {
        Some(diagnostic) => anyhow!("{err} ({diagnostic})"),
        None => anyhow!("{err}"),
    }
}

/// The tuning of the background loops, from `config`.
fn loop_config(config: &Config) -> LoopConfig {
    LoopConfig {
        job_retention: config.job_retention,
        job_compaction_enabled: config.job_compaction_enabled,
        archive_scrub_after: config.archive_scrub_after,
        archive_body_limits: config.ingest.body,
        ..LoopConfig::default()
    }
}

impl App {
    /// Connects to every store, bootstraps the first tenant if configured
    /// and resolves the authentication mode. `local_worker` is the
    /// supervised worker's ephemeral token, which only this process
    /// accepts.
    pub(crate) async fn start(
        config: &Config,
        local_worker: Option<&orrery_core::worker_token::WorkerToken>,
        links: Option<url::Url>,
    ) -> anyhow::Result<Self> {
        let storage = Arc::new(
            ClickHouseStorage::new(config.clickhouse.clone())
                .context("invalid ClickHouse settings")?,
        );
        size_heavy_reads(Arc::clone(&storage));
        let pool = orrery_meta::connect(&config.postgres)
            .await
            .context("cannot connect to Postgres")?;
        let meta = MetaStore::with_lock_connections(pool, config.feedback_lock_connections);
        let blob = BlobStore::open(&config.blob_url)
            .await
            .map_err(|err| blob_error(&err).context("cannot open the blob store"))?;
        blob.check()
            .await
            .map_err(|err| blob_error(&err).context("the blob store does not accept writes"))?;

        bootstrap(&meta, config).await?;
        let mode = auth_mode(&meta, config).await?;
        let mut authenticator = Authenticator::new(meta.clone(), mode, AuthConfig::default());
        if let Some(token) = local_worker {
            authenticator = authenticator.with_local_worker_token(token);
        }
        let auth = Arc::new(authenticator);
        let archive = Arc::new(ArchiveWriter::start(blob.clone(), archive_config(config)));
        let url_signer = config
            .url_signing_key
            .as_ref()
            .map(UrlSigner::new)
            .transpose()
            .context("invalid ORRERY_URL_SIGNING_KEY")?;
        tracing::info!(blob = blob.location(), "stores connected");

        let storage_handle = Arc::clone(&storage) as Arc<dyn orrery_storage::Storage>;
        let ingest = matches!(config.role, Role::All | Role::Ingest).then(|| {
            Ingest::start(
                IngestStores {
                    storage: Arc::clone(&storage_handle),
                    meta: meta.clone(),
                    blob: blob.clone(),
                    archive: Arc::clone(&archive),
                },
                config.ingest.clone(),
            )
        });
        if let Some(ingest) = &ingest {
            // Costs are computed from the start: refuse to ingest without
            // the price table rather than store events unpriced.
            let prices = ingest
                .reload_prices()
                .await
                .context("cannot load the model prices from Postgres")?;
            tracing::info!(rows = prices, "model prices loaded");
        }
        let api = matches!(config.role, Role::All | Role::Api).then(|| ApiConfig {
            max_start_age: config.ingest.max_start_age,
            max_start_ahead: config.ingest.max_start_ahead,
            read_buffer_bytes: config.api_read_buffer_bytes,
            ..ApiConfig::default()
        });
        let byok = byok(config);
        let state = AppState::new(AppParts {
            storage: storage_handle,
            meta: meta.clone(),
            blob,
            archive: Arc::clone(&archive),
            auth,
            api,
            ingest: ingest.clone(),
            url_signer,
            public_url: links,
        })
        .with_byok(byok);
        // Other processes' (and triggers') notifications wake this
        // process's waiting leases.
        let notifications = Notifications::start(meta.pool().clone());
        tokio::spawn(state.queue().clone().follow(notifications.subscribe()));
        // And make this process forget what other processes changed.
        tokio::spawn(orrery_api::caches::follow_cache_notices(
            state.clone(),
            notifications.subscribe(),
        ));
        let loops = matches!(config.role, Role::All | Role::Worker).then(|| {
            let stores = crate::background::Stores {
                storage: Arc::clone(state.storage()),
                meta: meta.clone(),
                blob: state.blob().clone(),
            };
            Loops::start(state.queue(), stores, &loop_config(config))
        });
        Ok(Self {
            state,
            storage,
            archive,
            ingest,
            meta,
            notifications,
            loops,
        })
    }

    /// The state handed to the HTTP routes.
    pub(crate) fn state(&self) -> AppState {
        self.state.clone()
    }

    /// Writes the updates ingest deferred, then every buffered archive
    /// record and trace write, then closes the Postgres pool. Returns how
    /// many buffered records and writes could not be stored.
    pub(crate) async fn shutdown(self) -> usize {
        if let Some(loops) = self.loops {
            loops.stop().await;
        }
        if let Some(ingest) = &self.ingest {
            ingest.shutdown().await;
        }
        let (archive, storage) = tokio::join!(self.archive.shutdown(), self.storage.shutdown());
        self.notifications.shutdown().await;
        self.meta.close().await;
        archive + storage
    }
}

/// The BYOK parts of the API: the data key wrapper (without
/// `ORRERY_MASTER_KEY`, credentials are refused), the egress policy (local
/// mode may reach allowlisted hosts over http) and the outbound client.
fn byok(config: &Config) -> orrery_api::Byok {
    let local = config.auth == AuthMode::Local;
    let policy =
        orrery_llm::EgressPolicy::new(&config.llm_allowed_hosts, local).unwrap_or_default();
    let client = match orrery_llm::LlmClient::new(policy.clone(), config.llm) {
        Ok(client) => Some(client),
        Err(err) => {
            tracing::error!(error = %err, "the LLM proxy is unavailable");
            None
        }
    };
    let keys = config.key_wrapper();
    if keys.is_none() && matches!(config.role, Role::All | Role::Api) {
        tracing::info!("ORRERY_MASTER_KEY is not set: provider credentials are refused");
    }
    orrery_api::Byok {
        keys,
        policy,
        client,
    }
}

/// Registers `ORRERY_BOOTSTRAP_API_KEY` when no organization exists yet.
async fn bootstrap(meta: &MetaStore, config: &Config) -> anyhow::Result<()> {
    let Some(text) = &config.bootstrap_api_key else {
        return Ok(());
    };
    let key = ApiKey::parse(text).context("invalid ORRERY_BOOTSTRAP_API_KEY")?;
    let outcome = meta
        .bootstrap_with_key(&key)
        .await
        .context("bootstrapping the first tenant failed")?;
    if let KeyBootstrap::Created(created) = outcome {
        tracing::info!(
            organization = %created.organization.id,
            workspace = %created.workspace.id,
            key_prefix = key.prefix(),
            "created the first organization and workspace with the bootstrap API key"
        );
    } else {
        tracing::info!("ORRERY_BOOTSTRAP_API_KEY is ignored: an organization exists already");
    }
    Ok(())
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

/// Gives heavy reads their share of the server's cores once ClickHouse
/// answers (ADR 0040), asking again every few seconds until then; reads run
/// with the server's threads meanwhile.
fn size_heavy_reads(storage: Arc<ClickHouseStorage>) {
    tokio::spawn(async move {
        while let Err(err) = storage.size_heavy_reads().await {
            tracing::warn!(error = %err, "heavy reads not sized yet; asking again");
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use clap::Parser as _;
    use orrery_core::time::Timestamp;
    use orrery_meta::testing::TestDatabase;

    use super::*;
    use crate::Cli;

    fn config(db: &TestDatabase, blobs: &std::path::Path, extra: &[&str]) -> Config {
        let url = format!("file://{}", blobs.display());
        let mut args = vec![
            "orrery",
            "--database-url",
            db.config.url.expose(),
            "--blob-url",
            &url,
        ];
        args.extend_from_slice(extra);
        Cli::try_parse_from(args)
            .unwrap()
            .settings
            .resolve()
            .unwrap()
    }

    #[tokio::test]
    #[ignore = "needs containers: just test-integration"]
    async fn the_bootstrap_key_registers_the_first_tenant_once() {
        let db = TestDatabase::create().await;
        let blobs = tempfile::tempdir().unwrap();
        let key = ApiKey::generate().unwrap();
        let text = key.to_key_string();
        let api_key_mode = [
            "--listen",
            "0.0.0.0:8484",
            "--auth",
            "api-key",
            "--bootstrap-api-key",
        ];

        let mut args = api_key_mode.to_vec();
        args.push(text.expose());
        let app = App::start(&config(&db, blobs.path(), &args), None, None)
            .await
            .unwrap();
        assert_eq!(app.state().auth().mode(), orrery_api::AuthMode::ApiKey);
        let stored = db
            .meta
            .api_keys()
            .lookup(key.prefix())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.check(&key, Timestamp::now()), Ok(()));
        // The operator's first key may delete (ADR 0034).
        assert_eq!(stored.role, orrery_meta::ApiKeyRole::Admin);
        let org = db
            .meta
            .organizations()
            .get_default()
            .await
            .unwrap()
            .unwrap();
        let workspace = db
            .meta
            .workspaces()
            .get_default(org.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.workspace_id, workspace.id);
        app.shutdown().await;

        // A restart with another key changes nothing.
        let other = ApiKey::generate().unwrap();
        let other_text = other.to_key_string();
        let mut args = api_key_mode.to_vec();
        args.push(other_text.expose());
        let app = App::start(&config(&db, blobs.path(), &args), None, None)
            .await
            .unwrap();
        app.shutdown().await;
        assert_eq!(
            db.meta.api_keys().lookup(other.prefix()).await.unwrap(),
            None
        );
        assert_eq!(db.meta.organizations().list().await.unwrap().len(), 1);

        db.drop().await;
    }

    #[tokio::test]
    #[ignore = "needs containers: just test-integration"]
    async fn local_mode_starts_in_the_default_workspace() {
        let db = TestDatabase::create().await;
        let blobs = tempfile::tempdir().unwrap();
        let config = config(
            &db,
            blobs.path(),
            &["--listen", "127.0.0.1:8484", "--auth", "local"],
        );
        let app = App::start(&config, None, None).await.unwrap();
        let tenant = db.meta.ensure_local_tenant().await.unwrap();
        assert_eq!(
            app.state().auth().mode(),
            orrery_api::AuthMode::Local {
                organization_id: tenant.organization.id,
                workspace_id: tenant.workspace.id,
            }
        );
        assert!(app.state().url_signer().is_some());
        app.shutdown().await;
        db.drop().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    #[ignore = "needs containers: just test-integration"]
    async fn startup_fails_when_the_blob_store_refuses_writes() {
        use std::os::unix::fs::PermissionsExt as _;

        let db = TestDatabase::create().await;
        let blobs = tempfile::tempdir().unwrap();
        std::fs::set_permissions(blobs.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
        let result = App::start(&config(&db, blobs.path(), &[]), None, None).await;
        std::fs::set_permissions(blobs.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let message = format!("{:#}", result.err().unwrap());
        assert!(message.contains("blob store"), "{message}");
        db.drop().await;
    }
}
