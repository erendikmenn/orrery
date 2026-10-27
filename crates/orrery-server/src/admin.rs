//! `orrery admin`: tenancy bootstrap outside local mode
//! (`docs/architecture.md` section 7).
//!
//! The commands write to Postgres directly, so they run where the
//! deployment's `ORRERY_DATABASE_URL` is (inside the deployment, against
//! a migrated schema), and print one JSON object on stdout; logs go to
//! stderr. `create-api-key` prints the new key: the only time it is ever
//! shown.

use std::io::Write;

use anyhow::{Context as _, anyhow, bail};
use clap::Subcommand;
use orrery_core::ids::{OrganizationId, WorkspaceId};
use orrery_core::time::Timestamp;
use orrery_meta::{
    DEFAULT_PROJECT_NAME, MetaError, MetaStore, WORKSPACE_NAME_CONSTRAINT,
    WORKSPACE_ORGANIZATION_CONSTRAINT,
};
use serde_json::json;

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
    let result = execute(&meta, command).await;
    meta.close().await;
    let output = result?;
    serde_json::to_writer_pretty(&mut *out, &output)?;
    writeln!(out)?;
    Ok(())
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
        } => {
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
                .create(&workspace.scope(), &name, expires_at)
                .await?;
            tracing::info!(
                workspace = %workspace.id,
                key_prefix = created.record.prefix,
                "API key created"
            );
            Ok(json!({
                "id": created.record.id,
                "workspace_id": created.record.workspace_id,
                "name": created.record.name,
                "prefix": created.record.prefix,
                "created_at": created.record.created_at,
                "expires_at": created.record.expires_at,
                "key": created.key.expose(),
            }))
        }
    }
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
            }
        );
        for bad in [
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
}
