//! Workspace redaction policies (`docs/contracts/data-model.md` section
//! 4.4, ADR 0034). Append-only: every change is a new revision with who
//! made it; the current policy is the highest revision.

use chrono::{DateTime, Utc};
use orrery_core::ids::WorkspaceScope;
use orrery_core::redaction::RedactionPolicy;
use orrery_core::time::Timestamp;
use sqlx::PgPool;

use crate::error::MetaError;
use crate::rows::timestamp;

/// A revision of a workspace's redaction policy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredRedactionPolicy {
    /// The revision, from 1.
    pub revision: i64,
    /// The keys.
    pub policy: RedactionPolicy,
    /// Who made this change (`api-key:<id>` or `local`).
    pub changed_by: String,
    /// When.
    pub created_at: Timestamp,
}

#[derive(sqlx::FromRow)]
struct PolicyRow {
    revision: i64,
    keep_keys: Vec<String>,
    drop_keys: Vec<String>,
    changed_by: String,
    created_at: DateTime<Utc>,
}

impl PolicyRow {
    fn into_stored(self) -> StoredRedactionPolicy {
        StoredRedactionPolicy {
            revision: self.revision,
            policy: RedactionPolicy {
                keep_keys: self.keep_keys,
                drop_keys: self.drop_keys,
            },
            changed_by: self.changed_by,
            created_at: timestamp(self.created_at),
        }
    }
}

/// The redaction policies of a store.
#[derive(Clone, Copy, Debug)]
pub struct RedactionPolicies<'a> {
    pool: &'a PgPool,
}

impl<'a> RedactionPolicies<'a> {
    pub(crate) const fn new(pool: &'a PgPool) -> Self {
        Self { pool }
    }

    /// The workspace's current policy; `None` when it never set one.
    pub async fn current(
        &self,
        scope: &WorkspaceScope,
    ) -> Result<Option<StoredRedactionPolicy>, MetaError> {
        let row: Option<PolicyRow> = sqlx::query_as(
            "SELECT revision, keep_keys, drop_keys, changed_by, created_at \
             FROM workspace_redaction_policies WHERE workspace_id = $1 \
             ORDER BY revision DESC LIMIT 1",
        )
        .bind(scope.workspace_id().as_uuid())
        .fetch_optional(self.pool)
        .await?;
        Ok(row.map(PolicyRow::into_stored))
    }

    /// Every revision of the workspace's policy, newest first.
    pub async fn history(
        &self,
        scope: &WorkspaceScope,
    ) -> Result<Vec<StoredRedactionPolicy>, MetaError> {
        let rows: Vec<PolicyRow> = sqlx::query_as(
            "SELECT revision, keep_keys, drop_keys, changed_by, created_at \
             FROM workspace_redaction_policies WHERE workspace_id = $1 \
             ORDER BY revision DESC",
        )
        .bind(scope.workspace_id().as_uuid())
        .fetch_all(self.pool)
        .await?;
        Ok(rows.into_iter().map(PolicyRow::into_stored).collect())
    }

    /// Stores `policy` as the workspace's next revision. The workspace row
    /// is locked, so concurrent changes get consecutive revisions.
    pub async fn set(
        &self,
        scope: &WorkspaceScope,
        policy: &RedactionPolicy,
        changed_by: &str,
    ) -> Result<StoredRedactionPolicy, MetaError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("SELECT id FROM workspaces WHERE id = $1 FOR UPDATE")
            .bind(scope.workspace_id().as_uuid())
            .execute(&mut *tx)
            .await?;
        let row: PolicyRow = sqlx::query_as(
            "INSERT INTO workspace_redaction_policies \
                 (workspace_id, revision, keep_keys, drop_keys, changed_by) \
             SELECT $1, coalesce(max(revision), 0) + 1, $2, $3, $4 \
             FROM workspace_redaction_policies WHERE workspace_id = $1 \
             RETURNING revision, keep_keys, drop_keys, changed_by, created_at",
        )
        .bind(scope.workspace_id().as_uuid())
        .bind(&policy.keep_keys)
        .bind(&policy.drop_keys)
        .bind(changed_by)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(row.into_stored())
    }
}
