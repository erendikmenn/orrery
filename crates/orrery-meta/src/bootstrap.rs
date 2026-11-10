//! The first tenant of an instance (`docs/architecture.md` section 7).
//!
//! An instance starts without organizations. Two things create the first
//! one at startup:
//!
//! - `ORRERY_BOOTSTRAP_API_KEY` ([`MetaStore::bootstrap_with_key`]): when no
//!   organization exists yet, creates an organization and a workspace named
//!   `default` (with its `default` project) and registers the key. Ignored
//!   once any organization exists, so it is safe to leave set.
//! - Local mode ([`MetaStore::ensure_local_tenant`]): the default
//!   organization and its default workspace, created when missing; requests
//!   without a key act in them.
//!
//! Both take the same transaction-scoped advisory lock, so every process of
//! a deployment may run them at once and exactly one creates the tenant.

use orrery_core::api_key::ApiKey;
use sqlx::{PgConnection, Postgres, Transaction};

use crate::api_keys::{ApiKeyRecord, ApiKeyRole, insert_api_key};
use crate::error::MetaError;
use crate::store::MetaStore;
use crate::tenancy::{
    Organization, Workspace, create_organization, create_workspace, default_organization,
    default_workspace,
};

/// The name of the organization and workspace that bootstrap creates.
pub const BOOTSTRAP_TENANT_NAME: &str = "default";
/// The name under which the bootstrap key is registered.
pub const BOOTSTRAP_KEY_NAME: &str = "bootstrap";

/// The advisory lock key that serializes bootstraps (orrery's own range;
/// migration 0005 uses the key before it).
const BOOTSTRAP_LOCK: i64 = 7_239_817_264_002;

/// What [`MetaStore::bootstrap_with_key`] created.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BootstrappedTenant {
    /// The new organization.
    pub organization: Organization,
    /// Its new workspace.
    pub workspace: Workspace,
    /// The registered key.
    pub key: ApiKeyRecord,
}

/// The outcome of [`MetaStore::bootstrap_with_key`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyBootstrap {
    /// No organization existed: the tenant was created and the key
    /// registered.
    Created(Box<BootstrappedTenant>),
    /// An organization already exists; nothing was changed.
    Ignored,
}

/// The default organization and workspace that local mode acts in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalTenant {
    /// The default organization.
    pub organization: Organization,
    /// Its default workspace.
    pub workspace: Workspace,
}

impl MetaStore {
    /// Registers `key` in a new `default` organization and workspace when
    /// no organization exists yet; otherwise does nothing.
    pub async fn bootstrap_with_key(&self, key: &ApiKey) -> Result<KeyBootstrap, MetaError> {
        let mut tx = self.locked_transaction().await?;
        let any: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM organizations)")
            .fetch_one(&mut *tx)
            .await?;
        if any {
            return Ok(KeyBootstrap::Ignored);
        }
        let organization = create_organization(&mut *tx, BOOTSTRAP_TENANT_NAME).await?;
        let workspace = create_workspace(&mut *tx, organization.id, BOOTSTRAP_TENANT_NAME).await?;
        // The operator's first key: the only key until it creates others,
        // so it may also delete (ADR 0034).
        let record = insert_api_key(
            &mut *tx,
            &workspace.scope(),
            BOOTSTRAP_KEY_NAME,
            key,
            None,
            ApiKeyRole::Admin,
        )
        .await?;
        tx.commit().await?;
        Ok(KeyBootstrap::Created(Box::new(BootstrappedTenant {
            organization,
            workspace,
            key: record,
        })))
    }

    /// The default organization and its default workspace, creating
    /// whichever is missing (both named `default`).
    pub async fn ensure_local_tenant(&self) -> Result<LocalTenant, MetaError> {
        let mut tx = self.locked_transaction().await?;
        let organization = match default_organization(&mut *tx).await? {
            Some(organization) => organization,
            None => create_organization(&mut *tx, BOOTSTRAP_TENANT_NAME).await?,
        };
        let workspace = ensure_default_workspace(&mut tx, &organization).await?;
        tx.commit().await?;
        Ok(LocalTenant {
            organization,
            workspace,
        })
    }

    async fn locked_transaction(&self) -> Result<Transaction<'static, Postgres>, MetaError> {
        let mut tx = self.pool().begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(BOOTSTRAP_LOCK)
            .execute(&mut *tx)
            .await?;
        Ok(tx)
    }
}

async fn ensure_default_workspace(
    conn: &mut PgConnection,
    organization: &Organization,
) -> Result<Workspace, MetaError> {
    if let Some(workspace) = default_workspace(&mut *conn, organization.id).await? {
        return Ok(workspace);
    }
    let workspace = create_workspace(&mut *conn, organization.id, BOOTSTRAP_TENANT_NAME).await?;
    if workspace.is_default {
        Ok(workspace)
    } else {
        Err(MetaError::Corrupt(
            "the default organization has workspaces but none is its default",
        ))
    }
}
