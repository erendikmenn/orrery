//! `orrery admin`: tenancy bootstrap outside local mode
//! (`docs/architecture.md` section 7), worker tokens
//! (`docs/adr/0014-worker-tokens-and-lease-bound-job-keys.md`), and the
//! import of global model prices (`sync-prices`,
//! `docs/contracts/data-model.md` section 9).
//!
//! The commands write to Postgres directly, so they run where the
//! deployment's `ORRERY_DATABASE_URL` is (inside the deployment, against
//! a migrated schema), and print one JSON object on stdout; logs go to
//! stderr. `create-api-key` and `create-worker-token` print the new key or
//! token: the only time it is ever shown.

use std::io::Write;
use std::path::PathBuf;

use anyhow::{Context as _, anyhow, bail};
use clap::Subcommand;
use orrery_core::ids::{OrganizationId, WorkerTokenId, WorkspaceId};
use orrery_core::pricing::PriceSource;
use orrery_core::time::Timestamp;
use orrery_meta::{
    ApiKeyRole, DEFAULT_PROJECT_NAME, MetaError, MetaStore, WORKSPACE_NAME_CONSTRAINT,
    WORKSPACE_ORGANIZATION_CONSTRAINT,
};
use serde_json::json;
use url::Url;

use crate::config::Config;

/// A tenancy administration command.
#[derive(Clone, Debug, PartialEq, Eq, Subcommand)]
pub enum AdminCommand {
    /// Create an organization; the first one becomes the default.
    CreateOrganization {
        /// Display name.
        #[arg(long, value_parser = non_empty)]
        name: String,
    },
    /// Create a workspace, with its `default` project.
    CreateWorkspace {
        /// The organization (default: the default organization).
        #[arg(long)]
        organization: Option<OrganizationId>,
        /// Name, unique within the organization.
        #[arg(long, value_parser = non_empty)]
        name: String,
    },
    /// Create an API key of a workspace and print it (shown only once).
    CreateApiKey {
        /// The workspace the key acts in.
        #[arg(long)]
        workspace: WorkspaceId,
        /// Display name.
        #[arg(long, value_parser = non_empty)]
        name: String,
        /// When the key stops working (RFC 3339); never by default.
        #[arg(long)]
        expires_at: Option<Timestamp>,
        /// `member`, or `admin` for a key that may also delete traces and
        /// manage admin keys (ADR 0034). (`--role` is the server role.)
        #[arg(long = "key-role", id = "key_role", default_value = "member")]
        role: ApiKeyRole,
    },
    /// Create a worker token for a fleet of eval workers and print it
    /// (shown only once).
    CreateWorkerToken {
        /// Display name (the fleet).
        #[arg(long, value_parser = non_empty)]
        name: String,
    },
    /// List the worker tokens (prefixes and metadata, never secrets).
    ListWorkerTokens,
    /// Revoke a worker token: its workers can no longer lease or report
    /// jobs (within 10 s in other processes).
    RevokeWorkerToken {
        /// The token's id.
        #[arg(long)]
        id: WorkerTokenId,
    },
    /// Rewrap every workspace data key under the current master key
    /// (`ORRERY_MASTER_KEY`), reading keys wrapped by the earlier ones
    /// (`ORRERY_PREVIOUS_MASTER_KEYS`); secrets are not re-encrypted.
    RotateMasterKey,
    /// Destroy every data key of a workspace (crypto-shredding): its
    /// provider credentials' secrets can never be decrypted again, until
    /// they are stored anew.
    ShredWorkspaceKeys {
        /// The workspace.
        #[arg(long)]
        workspace: WorkspaceId,
    },
    /// Erase a workspace: refuse its requests, remove its trace store rows,
    /// its blobs and its Postgres rows. Leaves a marker with only the id and
    /// time, so a restored deployment erases it again. Irreversible.
    EraseWorkspace {
        /// The workspace.
        #[arg(long)]
        workspace: WorkspaceId,
        /// Required: this cannot be undone.
        #[arg(long)]
        yes: bool,
    },
    /// Import global model prices from OpenRouter's public models API: a
    /// row for each model that has none yet or whose price changed.
    SyncPrices {
        /// The models API to read.
        #[arg(long, default_value = crate::openrouter::MODELS_URL)]
        url: Url,
        /// Read a saved response of the models API instead of downloading
        /// it (air-gapped installs).
        #[arg(long)]
        from_file: Option<PathBuf>,
    },
}

fn non_empty(value: &str) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty() {
        Err("must not be empty".to_owned())
    } else {
        Ok(value.to_owned())
    }
}

/// Runs `command` against the metadata store of `config`, printing its
/// result to `out`.
pub async fn run(
    config: &Config,
    command: AdminCommand,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    let pool = orrery_meta::connect(&config.postgres)
        .await
        .context("cannot connect to Postgres")?;
    let meta = MetaStore::new(pool);
    let result = match command {
        AdminCommand::RotateMasterKey | AdminCommand::ShredWorkspaceKeys { .. } => {
            keys(&meta, config, command).await
        }
        AdminCommand::EraseWorkspace { workspace, yes } => {
            if yes {
                crate::erase::erase_command(&meta, config, workspace).await
            } else {
                Err(anyhow!("erase-workspace is irreversible; pass --yes"))
            }
        }
        command => execute(&meta, command).await,
    };
    meta.close().await;
    let output = result?;
    serde_json::to_writer_pretty(&mut *out, &output)?;
    writeln!(out)?;
    Ok(())
}

/// `create-api-key`: a key of `workspace`, printed once.
async fn create_api_key(
    meta: &MetaStore,
    workspace: WorkspaceId,
    name: &str,
    expires_at: Option<Timestamp>,
    role: ApiKeyRole,
) -> anyhow::Result<serde_json::Value> {
    if expires_at.is_some_and(|at| at <= Timestamp::now()) {
        bail!("--expires-at is in the past");
    }
    let workspace = meta
        .workspaces()
        .find(workspace)
        .await
        .map_err(schema_hint)?
        .ok_or_else(|| anyhow!("no workspace {workspace}"))?;
    let created = meta
        .api_keys()
        .create_with_role(&workspace.scope(), name, expires_at, role)
        .await?;
    tracing::info!(
        workspace = %workspace.id,
        key_prefix = created.record.prefix,
        role = %role,
        "API key created"
    );
    Ok(json!({
        "id": created.record.id,
        "workspace_id": created.record.workspace_id,
        "name": created.record.name,
        "prefix": created.record.prefix,
        "created_at": created.record.created_at,
        "expires_at": created.record.expires_at,
        "role": created.record.role.as_str(),
        "key": created.key.expose(),
    }))
}

/// Adds the hint for the most likely cause of a failed admin write.
fn schema_hint(err: MetaError) -> anyhow::Error {
    anyhow::Error::new(err).context(
        "the metadata store refused the write (is its schema migrated? run `orrery migrate`)",
    )
}

async fn execute(meta: &MetaStore, command: AdminCommand) -> anyhow::Result<serde_json::Value> {
    match command {
        AdminCommand::CreateOrganization { name } => {
            let org = meta
                .organizations()
                .create(&name)
                .await
                .map_err(schema_hint)?;
            tracing::info!(organization = %org.id, "organization created");
            Ok(json!({
                "id": org.id,
                "name": org.name,
                "is_default": org.is_default,
                "created_at": org.created_at,
            }))
        }
        AdminCommand::CreateWorkspace { organization, name } => {
            let organization = match organization {
                Some(id) => id,
                None => {
                    meta.organizations()
                        .get_default()
                        .await
                        .map_err(schema_hint)?
                        .ok_or_else(|| {
                            anyhow!("no organization exists yet; create one with `orrery admin create-organization`")
                        })?
                        .id
                }
            };
            let workspace = match meta.workspaces().create(organization, &name).await {
                Ok(workspace) => workspace,
                Err(err) if err.violates(WORKSPACE_NAME_CONSTRAINT) => {
                    bail!("organization {organization} already has a workspace with this name")
                }
                Err(err) if err.violates(WORKSPACE_ORGANIZATION_CONSTRAINT) => {
                    bail!("no organization {organization}")
                }
                Err(err) => return Err(schema_hint(err)),
            };
            let project = meta
                .projects()
                .get_by_name(&workspace.scope(), DEFAULT_PROJECT_NAME)
                .await?
                .context("the workspace has no default project")?;
            tracing::info!(workspace = %workspace.id, "workspace created");
            Ok(json!({
                "id": workspace.id,
                "organization_id": workspace.organization_id,
                "name": workspace.name,
                "is_default": workspace.is_default,
                "created_at": workspace.created_at,
                "default_project_id": project.id,
            }))
        }
        AdminCommand::CreateApiKey {
            workspace,
            name,
            expires_at,
            role,
        } => create_api_key(meta, workspace, &name, expires_at, role).await,
        AdminCommand::CreateWorkerToken { .. }
        | AdminCommand::ListWorkerTokens
        | AdminCommand::RevokeWorkerToken { .. } => worker_tokens(meta, command).await,
        AdminCommand::RotateMasterKey | AdminCommand::ShredWorkspaceKeys { .. } => {
            bail!("data key commands need the configuration")
        }
        AdminCommand::EraseWorkspace { .. } => {
            bail!("erase-workspace needs the configuration")
        }
        AdminCommand::SyncPrices { url, from_file } => {
            sync_prices(meta, &url, from_file.as_deref()).await
        }
    }
}

/// The worker token commands.
async fn worker_tokens(
    meta: &MetaStore,
    command: AdminCommand,
) -> anyhow::Result<serde_json::Value> {
    match command {
        AdminCommand::CreateWorkerToken { name } => {
            let created = meta
                .worker_tokens()
                .create(&name)
                .await
                .map_err(schema_hint)?;
            tracing::info!(token_prefix = created.record.prefix, "worker token created");
            let mut record = worker_token_json(&created.record);
            if let Some(fields) = record.as_object_mut() {
                fields.insert("token".to_owned(), json!(created.token.expose()));
            }
            Ok(record)
        }
        AdminCommand::ListWorkerTokens => {
            let tokens = meta.worker_tokens().list().await.map_err(schema_hint)?;
            let items: Vec<serde_json::Value> = tokens.iter().map(worker_token_json).collect();
            Ok(json!({ "items": items }))
        }
        AdminCommand::RevokeWorkerToken { id } => {
            let revoked = meta
                .worker_tokens()
                .revoke(id)
                .await
                .map_err(schema_hint)?
                .ok_or_else(|| anyhow!("no worker token {id}"))?;
            tracing::info!(token_prefix = revoked.prefix, "worker token revoked");
            Ok(worker_token_json(&revoked))
        }
        _ => bail!("not a worker token command"),
    }
}

/// The data key commands: rotation and shredding.
async fn keys(
    meta: &MetaStore,
    config: &Config,
    command: AdminCommand,
) -> anyhow::Result<serde_json::Value> {
    match command {
        AdminCommand::RotateMasterKey => {
            let wrapper = config.key_wrapper().ok_or_else(|| {
                anyhow!("rotate-master-key needs ORRERY_MASTER_KEY (the new key)")
            })?;
            let report = meta
                .provider_credentials()
                .rewrap_keys(wrapper.as_ref())
                .await
                .map_err(|err| match err {
                    MetaError::Encryption(err) => anyhow!(
                        "a data key could not be unwrapped ({err}); add the master key that wrapped it to ORRERY_PREVIOUS_MASTER_KEYS"
                    ),
                    err => schema_hint(err),
                })?;
            tracing::info!(
                master_key = wrapper.current_key_id(),
                rewrapped = report.rewrapped,
                "data keys rewrapped under the current master key"
            );
            Ok(json!({
                "master_key_id": wrapper.current_key_id(),
                "rewrapped": report.rewrapped,
                "unchanged": report.unchanged,
            }))
        }
        AdminCommand::ShredWorkspaceKeys { workspace } => {
            let workspace = meta
                .workspaces()
                .find(workspace)
                .await
                .map_err(schema_hint)?
                .ok_or_else(|| anyhow!("no workspace {workspace}"))?;
            // Durable before it is acknowledged, so a restored Postgres
            // backup cannot bring the keys back unnoticed: the reconcile
            // re-shreds what was created before this time (ADR 0034).
            let blob = orrery_blob::BlobStore::open(&config.blob_url)
                .await
                .context("cannot open the blob store")?;
            blob.put_tombstone(
                workspace.id,
                &orrery_blob::Tombstone {
                    kind: orrery_blob::TombstoneKind::Shred,
                    project_id: None,
                    trace_ids: Vec::new(),
                    run_ids: Vec::new(),
                    feedback_ids: Vec::new(),
                    deleted_at: Timestamp::now(),
                    hours: Vec::new(),
                    created_before: Some(Timestamp::now()),
                },
            )
            .await
            .context("cannot write the shred tombstone")?;
            let destroyed = meta
                .provider_credentials()
                .shred(&workspace.scope())
                .await
                .map_err(schema_hint)?;
            tracing::warn!(workspace = %workspace.id, destroyed, "workspace data keys shredded");
            Ok(json!({ "workspace_id": workspace.id, "destroyed_keys": destroyed }))
        }
        _ => bail!("not a data key command"),
    }
}

/// A worker token's record (never its secret).
fn worker_token_json(record: &orrery_meta::WorkerTokenRecord) -> serde_json::Value {
    json!({
        "id": record.id,
        "name": record.name,
        "prefix": record.prefix,
        "created_at": record.created_at,
        "last_used_at": record.last_used_at,
        "revoked_at": record.revoked_at,
    })
}

/// `sync-prices`: imports OpenRouter's model prices from `url`, or from a
/// saved response at `from_file`.
async fn sync_prices(
    meta: &MetaStore,
    url: &Url,
    from_file: Option<&std::path::Path>,
) -> anyhow::Result<serde_json::Value> {
    let body = match from_file {
        Some(path) => tokio::fs::read(path)
            .await
            .with_context(|| format!("cannot read {}", path.display()))?
            .into(),
        None => crate::openrouter::download(url).await?,
    };
    let imported = crate::openrouter::prices_from_models(&body)?;
    let added = meta
        .model_prices()
        .import_global(&imported.prices, PriceSource::Openrouter, Timestamp::now())
        .await
        .map_err(schema_hint)?;
    tracing::info!(
        models = imported.prices.len(),
        added = added.len(),
        skipped = imported.skipped,
        "model prices imported"
    );
    Ok(json!({
        "source": PriceSource::Openrouter.as_str(),
        "models": imported.prices.len(),
        "skipped": imported.skipped,
        "added": added.len(),
    }))
}

#[cfg(test)]
mod tests {
    use clap::Parser as _;
    use orrery_core::api_key::ApiKey;
    use orrery_meta::testing::TestDatabase;
    use serde_json::Value;

    use super::*;
    use crate::{Cli, Command};

    fn parse(args: &[&str]) -> (Config, AdminCommand) {
        let cli = Cli::try_parse_from(args).unwrap();
        let Some(Command::Admin { command }) = cli.command else {
            panic!("not an admin command");
        };
        (cli.settings.resolve().unwrap(), command)
    }

    #[test]
    fn commands_parse_with_their_flags() {
        let (_, command) = parse(&["orrery", "admin", "create-organization", "--name", " Acme "]);
        assert_eq!(
            command,
            AdminCommand::CreateOrganization {
                name: "Acme".to_owned()
            }
        );
        let workspace = "01a17e76-9c64-738e-9cc4-e33934b7a2de";
        let (_, command) = parse(&[
            "orrery",
            "admin",
            "create-api-key",
            "--workspace",
            workspace,
            "--name",
            "ci",
            "--expires-at",
            "2030-01-01T00:00:00Z",
        ]);
        assert_eq!(
            command,
            AdminCommand::CreateApiKey {
                workspace: workspace.parse().unwrap(),
                name: "ci".to_owned(),
                expires_at: Some(Timestamp::parse("2030-01-01T00:00:00Z").unwrap()),
                role: ApiKeyRole::Member,
            }
        );
        let (_, command) = parse(&[
            "orrery",
            "admin",
            "create-api-key",
            "--workspace",
            workspace,
            "--name",
            "ops",
            "--key-role",
            "admin",
        ]);
        assert!(matches!(
            command,
            AdminCommand::CreateApiKey {
                role: ApiKeyRole::Admin,
                ..
            }
        ));
        let (_, command) = parse(&[
            "orrery",
            "admin",
            "erase-workspace",
            "--workspace",
            workspace,
            "--yes",
        ]);
        assert!(matches!(
            command,
            AdminCommand::EraseWorkspace { yes: true, .. }
        ));
        let (_, command) = parse(&["orrery", "admin", "sync-prices"]);
        assert_eq!(
            command,
            AdminCommand::SyncPrices {
                url: Url::parse(crate::openrouter::MODELS_URL).unwrap(),
                from_file: None,
            }
        );
        for bad in [
            &["orrery", "admin", "sync-prices", "--url", "not a url"][..],
            &["orrery", "admin", "create-organization", "--name", "  "][..],
            &[
                "orrery",
                "admin",
                "create-workspace",
                "--organization",
                "x",
                "--name",
                "w",
            ],
            &["orrery", "admin", "create-api-key", "--name", "ci"],
            &[
                "orrery",
                "admin",
                "create-api-key",
                "--workspace",
                workspace,
                "--name",
                "ci",
                "--key-role",
                "owner",
            ],
            &["orrery", "admin", "erase-workspace"],
            &["orrery", "admin", "delete-everything"],
        ] {
            assert!(Cli::try_parse_from(bad).is_err(), "{bad:?}");
        }
    }

    async fn run_json(db: &TestDatabase, args: &[&str]) -> anyhow::Result<Value> {
        let mut full = vec!["orrery", "--database-url", db.config.url.expose(), "admin"];
        full.extend_from_slice(args);
        let (config, command) = parse(&full);
        let mut out = Vec::new();
        run(&config, command, &mut out).await?;
        Ok(serde_json::from_slice(&out)?)
    }

    #[tokio::test]
    #[ignore = "needs containers: just test-integration"]
    async fn sync_prices_imports_new_and_changed_prices_once() {
        let db = TestDatabase::create().await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("models.json");
        let models = |completion: &str| {
            format!(
                r#"{{"data": [
                    {{"id": "acme/one", "canonical_slug": "acme/one-20261001",
                      "pricing": {{"prompt": "0.000001", "completion": "{completion}"}}}},
                    {{"id": "acme/two", "pricing": {{"prompt": "0.0000005", "completion": "0.000001"}}}},
                    {{"id": "openrouter/auto", "pricing": {{"prompt": "-1", "completion": "-1"}}}}
                ]}}"#
            )
        };
        let file = path.to_str().unwrap();
        std::fs::write(&path, models("0.000002")).unwrap();
        let first = run_json(&db, &["sync-prices", "--from-file", file])
            .await
            .unwrap();
        assert_eq!(first["models"], 2);
        assert_eq!(first["skipped"], 1);
        assert_eq!(first["added"], 2);
        let again = run_json(&db, &["sync-prices", "--from-file", file])
            .await
            .unwrap();
        assert_eq!(again["added"], 0);
        std::fs::write(&path, models("0.000003")).unwrap();
        let changed = run_json(&db, &["sync-prices", "--from-file", file])
            .await
            .unwrap();
        assert_eq!(changed["added"], 1);
        let imported: Vec<_> = db
            .meta
            .model_prices()
            .all()
            .await
            .unwrap()
            .into_iter()
            .filter(|p| p.source == PriceSource::Openrouter)
            .collect();
        assert_eq!(imported.len(), 3);
        assert!(imported.iter().all(|p| p.workspace_id.is_none()));
        let err = run_json(&db, &["sync-prices", "--from-file", "/no/such/file"])
            .await
            .unwrap_err();
        assert!(err.to_string().contains("cannot read"), "{err}");
        db.drop().await;
    }

    #[tokio::test]
    #[ignore = "needs containers: just test-integration"]
    async fn admin_commands_bootstrap_a_tenant_and_print_its_key_once() {
        let db = TestDatabase::create().await;

        // A workspace needs an organization.
        let err = run_json(&db, &["create-workspace", "--name", "w"])
            .await
            .unwrap_err();
        assert!(err.to_string().contains("no organization"), "{err}");

        let org = run_json(&db, &["create-organization", "--name", "Acme"])
            .await
            .unwrap();
        assert_eq!(org["name"], "Acme");
        assert_eq!(org["is_default"], true);
        let org_id = org["id"].as_str().unwrap().to_owned();

        // Without --organization, the default organization is used.
        let first = run_json(&db, &["create-workspace", "--name", "prod"])
            .await
            .unwrap();
        assert_eq!(first["organization_id"], org_id);
        assert_eq!(first["is_default"], true);
        assert!(first["default_project_id"].is_string());
        let second = run_json(
            &db,
            &[
                "create-workspace",
                "--organization",
                &org_id,
                "--name",
                "staging",
            ],
        )
        .await
        .unwrap();
        assert_eq!(second["is_default"], false);
        let err = run_json(&db, &["create-workspace", "--name", "prod"])
            .await
            .unwrap_err();
        assert!(err.to_string().contains("already has a workspace"), "{err}");
        let missing = OrganizationId::new_v7().to_string();
        let err = run_json(
            &db,
            &[
                "create-workspace",
                "--organization",
                &missing,
                "--name",
                "x",
            ],
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("no organization"), "{err}");

        let workspace_id = first["id"].as_str().unwrap().to_owned();
        let created = run_json(
            &db,
            &[
                "create-api-key",
                "--workspace",
                &workspace_id,
                "--name",
                "ci",
            ],
        )
        .await
        .unwrap();
        let key = ApiKey::parse_str(created["key"].as_str().unwrap()).unwrap();
        assert_eq!(created["prefix"], key.prefix());
        assert_eq!(created["workspace_id"], workspace_id);
        assert_eq!(created["expires_at"], Value::Null);
        let stored = db
            .meta
            .api_keys()
            .lookup(key.prefix())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.check(&key, Timestamp::now()), Ok(()));

        let unknown = WorkspaceId::new_v7().to_string();
        let err = run_json(
            &db,
            &["create-api-key", "--workspace", &unknown, "--name", "x"],
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("no workspace"), "{err}");
        let err = run_json(
            &db,
            &[
                "create-api-key",
                "--workspace",
                &workspace_id,
                "--name",
                "old",
                "--expires-at",
                "2000-01-01T00:00:00Z",
            ],
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("in the past"), "{err}");

        db.drop().await;
    }

    #[tokio::test]
    #[ignore = "needs containers: just test-integration"]
    async fn create_api_key_stores_the_role_it_is_given() {
        let db = TestDatabase::create().await;
        let workspace = db.meta.ensure_local_tenant().await.unwrap().workspace.id;
        let workspace = workspace.to_string();
        for (args, role) in [
            (&[][..], ApiKeyRole::Member),
            (&["--key-role", "member"][..], ApiKeyRole::Member),
            (&["--key-role", "admin"][..], ApiKeyRole::Admin),
        ] {
            let mut command = vec!["create-api-key", "--workspace", &workspace, "--name", "k"];
            command.extend_from_slice(args);
            let created = run_json(&db, &command).await.unwrap();
            assert_eq!(created["role"], role.as_str(), "{args:?}");
            let key = ApiKey::parse_str(created["key"].as_str().unwrap()).unwrap();
            let stored = db
                .meta
                .api_keys()
                .lookup(key.prefix())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(stored.role, role, "{args:?}");
        }
        db.drop().await;
    }

    #[tokio::test]
    #[ignore = "needs containers: just test-integration"]
    #[allow(clippy::too_many_lines)]
    async fn data_keys_rotate_to_a_new_master_key_and_shred() {
        use base64::Engine as _;
        use orrery_core::crypto::{LocalKeyWrapper, MasterKey};
        let db = TestDatabase::create().await;
        let tenant = db.meta.ensure_local_tenant().await.unwrap();
        let scope = tenant.workspace.scope();
        let old = LocalKeyWrapper::new(MasterKey::new(&[1; 32]).unwrap(), Vec::new());
        let credential = db
            .meta
            .provider_credentials()
            .create(
                &scope,
                orrery_meta::NewCredential {
                    name: "c".to_owned(),
                    base_url: "https://example.com/v1".to_owned(),
                    default_model: None,
                    extra_headers: std::collections::BTreeMap::new(),
                    requests_per_minute: None,
                    tokens_per_minute: None,
                    api_key: "sk-old".to_owned().into(),
                },
                &old,
            )
            .await
            .unwrap();
        let b64 = |byte: u8| base64::engine::general_purpose::STANDARD.encode([byte; 32]);
        let blobs = tempfile::tempdir().unwrap();
        let blob_url = format!("file://{}", blobs.path().display());
        let run_with = |args: Vec<String>| {
            let db = &db;
            let blob_url = blob_url.clone();
            async move {
                let mut full = vec![
                    "orrery".to_owned(),
                    "--database-url".to_owned(),
                    db.config.url.expose().clone(),
                    "--blob-url".to_owned(),
                    blob_url.clone(),
                ];
                full.extend(args);
                let refs: Vec<&str> = full.iter().map(String::as_str).collect();
                let cli = crate::Cli::try_parse_from(refs).unwrap();
                let Some(Command::Admin { command }) = cli.command else {
                    panic!("not an admin command");
                };
                let config = cli.settings.resolve().unwrap();
                let mut out = Vec::new();
                run(&config, command, &mut out).await?;
                anyhow::Ok(serde_json::from_slice::<Value>(&out)?)
            }
        };
        // Without the old key the rotation says which key is missing.
        let err = run_with(vec![
            "--master-key".to_owned(),
            b64(2),
            "admin".to_owned(),
            "rotate-master-key".to_owned(),
        ])
        .await
        .unwrap_err();
        assert!(
            err.to_string().contains("ORRERY_PREVIOUS_MASTER_KEYS"),
            "{err}"
        );
        let rotated = run_with(vec![
            "--master-key".to_owned(),
            b64(2),
            "--previous-master-keys".to_owned(),
            b64(1),
            "admin".to_owned(),
            "rotate-master-key".to_owned(),
        ])
        .await
        .unwrap();
        assert_eq!(rotated["rewrapped"], 1);
        let new = LocalKeyWrapper::new(MasterKey::new(&[2; 32]).unwrap(), Vec::new());
        assert_eq!(
            db.meta
                .provider_credentials()
                .decrypt(&scope, credential.id, &new)
                .await
                .unwrap()
                .unwrap()
                .api_key
                .expose(),
            "sk-old"
        );
        let shredded = run_with(vec![
            "admin".to_owned(),
            "shred-workspace-keys".to_owned(),
            "--workspace".to_owned(),
            scope.workspace_id().to_string(),
        ])
        .await
        .unwrap();
        assert_eq!(shredded["destroyed_keys"], 1);
        assert!(
            db.meta
                .provider_credentials()
                .decrypt(&scope, credential.id, &new)
                .await
                .is_err()
        );
        db.drop().await;
    }

    #[tokio::test]
    #[ignore = "needs containers: just test-integration"]
    async fn worker_token_commands_create_list_and_revoke() {
        let db = TestDatabase::create().await;
        let created = run_json(&db, &["create-worker-token", "--name", "fleet"])
            .await
            .unwrap();
        let text = created["token"].as_str().unwrap();
        let token = orrery_core::worker_token::WorkerToken::parse_str(text).unwrap();
        assert_eq!(created["prefix"], token.prefix());
        assert_eq!(created["name"], "fleet");
        let listed = run_json(&db, &["list-worker-tokens"]).await.unwrap();
        let items = listed["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        // A list never shows a token, only its prefix.
        assert!(items[0].get("token").is_none());
        assert!(!listed.to_string().contains(text));
        let id = created["id"].as_str().unwrap();
        let revoked = run_json(&db, &["revoke-worker-token", "--id", id])
            .await
            .unwrap();
        assert!(revoked["revoked_at"].is_string());
        let stored = db
            .meta
            .worker_tokens()
            .lookup(token.prefix())
            .await
            .unwrap()
            .unwrap();
        assert!(!stored.check(&token, Timestamp::now()));
        let missing = WorkerTokenId::new_v7().to_string();
        let err = run_json(&db, &["revoke-worker-token", "--id", &missing])
            .await
            .unwrap_err();
        assert!(err.to_string().contains("no worker token"), "{err}");
        db.drop().await;
    }
}
