//! Organizations and workspaces (`docs/architecture.md` section 7).
//!
//! An organization owns workspaces; a workspace is the tenant. Creating a
//! workspace also creates its `default` tracing project (a database
//! trigger). The first organization ever created is the instance's default
//! organization, and the first workspace of an organization is its default
//! workspace (migration 0005); local mode acts in them.
//!
//! These are the only reads that are not scoped to one workspace: they
//! serve authentication, local mode and the admin commands, which act
//! above a single tenant.

use chrono::{DateTime, Utc};
use orrery_core::ids::{OrganizationId, WorkspaceId, WorkspaceScope};
use orrery_core::time::Timestamp;
use sqlx::{PgExecutor, PgPool};
use uuid::Uuid;

use crate::error::MetaError;
use crate::rows::timestamp;

/// An organization.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Organization {
    /// Its id.
    pub id: OrganizationId,
    /// Display name (not unique).
    pub name: String,
    /// Whether it is the instance's default organization.
    pub is_default: bool,
    /// When it was created.
    pub created_at: Timestamp,
    /// When it was last changed.
    pub updated_at: Timestamp,
}

/// A workspace: the tenant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Workspace {
    /// Its id.
    pub id: WorkspaceId,
    /// The organization that owns it.
    pub organization_id: OrganizationId,
    /// Name, unique within the organization.
    pub name: String,
    /// Whether it is its organization's default workspace.
    pub is_default: bool,
    /// When it was created.
    pub created_at: Timestamp,
    /// When it was last changed.
    pub updated_at: Timestamp,
}

impl Workspace {
    /// The scope of this workspace. Only for callers that are allowed to
    /// act in it (authentication, local mode, admin commands).
    pub const fn scope(&self) -> WorkspaceScope {
        WorkspaceScope::new(self.id)
    }
}

/// The unique index on workspace names within an organization.
pub const WORKSPACE_NAME_CONSTRAINT: &str = "workspaces_organization_id_name_key";
/// The foreign key from a workspace to its organization.
pub const WORKSPACE_ORGANIZATION_CONSTRAINT: &str = "workspaces_organization_id_fkey";

#[derive(sqlx::FromRow)]
struct OrganizationRow {
    id: Uuid,
    name: String,
    is_default: bool,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

impl From<OrganizationRow> for Organization {
    fn from(row: OrganizationRow) -> Self {
        Self {
            id: OrganizationId::from_uuid(row.id),
            name: row.name,
            is_default: row.is_default,
            created_at: timestamp(row.created_at),
            updated_at: timestamp(row.updated_at),
        }
    }
}

#[derive(sqlx::FromRow)]
struct WorkspaceRow {
    id: Uuid,
    organization_id: Uuid,
    name: String,
    is_default: bool,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

impl From<WorkspaceRow> for Workspace {
    fn from(row: WorkspaceRow) -> Self {
        Self {
            id: WorkspaceId::from_uuid(row.id),
            organization_id: OrganizationId::from_uuid(row.organization_id),
            name: row.name,
            is_default: row.is_default,
            created_at: timestamp(row.created_at),
            updated_at: timestamp(row.updated_at),
        }
    }
}

/// The columns of [`OrganizationRow`], as a literal for `concat!`.
macro_rules! organization_columns {
    () => {
        "id, name, is_default, created_at, updated_at"
    };
}

/// The columns of [`WorkspaceRow`], as a literal for `concat!`.
macro_rules! workspace_columns {
    () => {
        "id, organization_id, name, is_default, created_at, updated_at"
    };
}

/// Organizations.
#[derive(Clone, Copy, Debug)]
pub struct Organizations<'a> {
    pool: &'a PgPool,
}

impl<'a> Organizations<'a> {
    pub(crate) const fn new(pool: &'a PgPool) -> Self {
        Self { pool }
    }

    /// Creates an organization. The first one ever created becomes the
    /// default organization.
    pub async fn create(&self, name: &str) -> Result<Organization, MetaError> {
        create_organization(self.pool, name).await
    }

    /// The organization `id`, if it exists.
    pub async fn get(&self, id: OrganizationId) -> Result<Option<Organization>, MetaError> {
        let row: Option<OrganizationRow> = sqlx::query_as(concat!(
            "SELECT ",
            organization_columns!(),
            " FROM organizations WHERE id = $1"
        ))
        .bind(id.as_uuid())
        .fetch_optional(self.pool)
        .await?;
        Ok(row.map(Into::into))
    }

    /// The default organization, if any organization exists.
    pub async fn get_default(&self) -> Result<Option<Organization>, MetaError> {
        default_organization(self.pool).await
    }

    /// Every organization, oldest first.
    pub async fn list(&self) -> Result<Vec<Organization>, MetaError> {
        let rows: Vec<OrganizationRow> = sqlx::query_as(concat!(
            "SELECT ",
            organization_columns!(),
            " FROM organizations ORDER BY created_at, id"
        ))
        .fetch_all(self.pool)
        .await?;
        Ok(rows.into_iter().map(Into::into).collect())
    }
}

/// Workspaces.
#[derive(Clone, Copy, Debug)]
pub struct Workspaces<'a> {
    pool: &'a PgPool,
}

impl<'a> Workspaces<'a> {
    /// Deletes the workspace's row: every table of it cascades (a
    /// workspace erasure, ADR 0034). Whether it existed.
    pub async fn erase(&self, workspace: WorkspaceId) -> Result<bool, MetaError> {
        let result = sqlx::query("DELETE FROM workspaces WHERE id = $1")
            .bind(workspace.as_uuid())
            .execute(self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    pub(crate) const fn new(pool: &'a PgPool) -> Self {
        Self { pool }
    }

    /// Creates a workspace (and its `default` project) in `organization`.
    /// The organization's first workspace becomes its default workspace.
    ///
    /// Fails with [`MetaError::Conflict`] on [`WORKSPACE_NAME_CONSTRAINT`]
    /// when the name is taken in the organization, and with
    /// [`MetaError::MissingReference`] when the organization does not
    /// exist.
    pub async fn create(
        &self,
        organization: OrganizationId,
        name: &str,
    ) -> Result<Workspace, MetaError> {
        create_workspace(self.pool, organization, name).await
    }

    /// The workspace of `scope`. It exists unless it was deleted after the
    /// scope was obtained.
    pub async fn get(&self, scope: &WorkspaceScope) -> Result<Option<Workspace>, MetaError> {
        workspace_by_id(self.pool, scope.workspace_id()).await
    }

    /// The workspace `id`, whatever its organization (authentication and
    /// admin commands only).
    pub async fn find(&self, id: WorkspaceId) -> Result<Option<Workspace>, MetaError> {
        workspace_by_id(self.pool, id).await
    }

    /// The workspace `id` if it belongs to `organization`.
    pub async fn get_in_organization(
        &self,
        organization: OrganizationId,
        id: WorkspaceId,
    ) -> Result<Option<Workspace>, MetaError> {
        let row: Option<WorkspaceRow> = sqlx::query_as(concat!(
            "SELECT ",
            workspace_columns!(),
            " FROM workspaces WHERE id = $1 AND organization_id = $2"
        ))
        .bind(id.as_uuid())
        .bind(organization.as_uuid())
        .fetch_optional(self.pool)
        .await?;
        Ok(row.map(Into::into))
    }

    /// The default workspace of `organization`, if it has a workspace.
    pub async fn get_default(
        &self,
        organization: OrganizationId,
    ) -> Result<Option<Workspace>, MetaError> {
        default_workspace(self.pool, organization).await
    }

    /// The workspaces of `organization`, oldest first.
    pub async fn list_in_organization(
        &self,
        organization: OrganizationId,
    ) -> Result<Vec<Workspace>, MetaError> {
        let rows: Vec<WorkspaceRow> = sqlx::query_as(concat!(
            "SELECT ",
            workspace_columns!(),
            " FROM workspaces WHERE organization_id = $1 ORDER BY created_at, id"
        ))
        .bind(organization.as_uuid())
        .fetch_all(self.pool)
        .await?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    /// Renames the workspace of `scope`; `None` if it no longer exists.
    /// Fails with [`MetaError::Conflict`] when the name is taken.
    pub async fn rename(
        &self,
        scope: &WorkspaceScope,
        name: &str,
    ) -> Result<Option<Workspace>, MetaError> {
        let row: Option<WorkspaceRow> = sqlx::query_as(concat!(
            "UPDATE workspaces SET name = $2, updated_at = now() WHERE id = $1 RETURNING ",
            workspace_columns!()
        ))
        .bind(scope.workspace_id().as_uuid())
        .bind(name)
        .fetch_optional(self.pool)
        .await?;
        Ok(row.map(Into::into))
    }
}

pub(crate) async fn create_organization(
    executor: impl PgExecutor<'_>,
    name: &str,
) -> Result<Organization, MetaError> {
    let row: OrganizationRow = sqlx::query_as(concat!(
        "INSERT INTO organizations (name) VALUES ($1) RETURNING ",
        organization_columns!()
    ))
    .bind(name)
    .fetch_one(executor)
    .await?;
    Ok(row.into())
}

pub(crate) async fn create_workspace(
    executor: impl PgExecutor<'_>,
    organization: OrganizationId,
    name: &str,
) -> Result<Workspace, MetaError> {
    let row: WorkspaceRow = sqlx::query_as(concat!(
        "INSERT INTO workspaces (organization_id, name) VALUES ($1, $2) RETURNING ",
        workspace_columns!()
    ))
    .bind(organization.as_uuid())
    .bind(name)
    .fetch_one(executor)
    .await?;
    Ok(row.into())
}

pub(crate) async fn default_organization(
    executor: impl PgExecutor<'_>,
) -> Result<Option<Organization>, MetaError> {
    let row: Option<OrganizationRow> = sqlx::query_as(concat!(
        "SELECT ",
        organization_columns!(),
        " FROM organizations WHERE is_default"
    ))
    .fetch_optional(executor)
    .await?;
    Ok(row.map(Into::into))
}

pub(crate) async fn default_workspace(
    executor: impl PgExecutor<'_>,
    organization: OrganizationId,
) -> Result<Option<Workspace>, MetaError> {
    let row: Option<WorkspaceRow> = sqlx::query_as(concat!(
        "SELECT ",
        workspace_columns!(),
        " FROM workspaces WHERE organization_id = $1 AND is_default"
    ))
    .bind(organization.as_uuid())
    .fetch_optional(executor)
    .await?;
    Ok(row.map(Into::into))
}

async fn workspace_by_id(
    executor: impl PgExecutor<'_>,
    id: WorkspaceId,
) -> Result<Option<Workspace>, MetaError> {
    let row: Option<WorkspaceRow> = sqlx::query_as(concat!(
        "SELECT ",
        workspace_columns!(),
        " FROM workspaces WHERE id = $1"
    ))
    .bind(id.as_uuid())
    .fetch_optional(executor)
    .await?;
    Ok(row.map(Into::into))
}
