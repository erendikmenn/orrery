//! Evaluators and their revisions (`docs/architecture.md` section 10,
//! `docs/adr/0016-evaluator-revisions-rules-and-the-rule-scheduler.md`).
//!
//! Every create and replace writes the next immutable revision; the
//! evaluator row holds the current one. Definitions are stored as JSON
//! text (`EvaluatorConfig::config_json`), so a judge's output properties
//! keep their order. Deletes are soft: the name is free again and a judge
//! lets go of its credential, while revisions stay readable for the jobs
//! that name them.

use chrono::{DateTime, Utc};
use orrery_core::evaluator::{EvaluatorConfig, EvaluatorKind};
use orrery_core::ids::{CredentialId, EvaluatorId, RuleId, WorkspaceScope};
use orrery_core::time::Timestamp;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::cursor::{Cursor, paginate};
use crate::error::MetaError;
use crate::rows::timestamp;

/// The unique index of live evaluator names: a taken name is 409.
pub const EVALUATOR_NAME_CONSTRAINT: &str = "evaluators_name_idx";
/// The foreign key of a judge's credential: a credential of no workspace
/// of the caller's is 404.
pub const EVALUATOR_CREDENTIAL_CONSTRAINT: &str =
    "evaluators_provider_credential_id_workspace_id_fkey";

/// An evaluator to write.
#[derive(Clone, Debug, PartialEq)]
pub struct EvaluatorWrite {
    /// Its name, unique among the workspace's live evaluators.
    pub name: String,
    /// A description.
    pub description: Option<String>,
    /// Its definition (checked by the caller).
    pub config: EvaluatorConfig,
    /// A judge's credential.
    pub provider_credential_id: Option<CredentialId>,
    /// The feedback keys it writes (derived by the caller).
    pub feedback_keys: Vec<String>,
}

/// A stored evaluator at its current revision.
#[derive(Clone, Debug, PartialEq)]
pub struct Evaluator {
    /// Its id.
    pub id: EvaluatorId,
    /// Its name.
    pub name: String,
    /// Its description.
    pub description: Option<String>,
    /// Its definition.
    pub config: EvaluatorConfig,
    /// A judge's credential.
    pub provider_credential_id: Option<CredentialId>,
    /// The feedback keys it writes.
    pub feedback_keys: Vec<String>,
    /// The current revision.
    pub revision: u32,
    /// When it was created.
    pub created_at: Timestamp,
    /// When it was last written.
    pub updated_at: Timestamp,
}

/// One revision of an evaluator.
#[derive(Clone, Debug, PartialEq)]
pub struct EvaluatorRevision {
    /// The evaluator.
    pub evaluator_id: EvaluatorId,
    /// The revision number.
    pub revision: u32,
    /// The evaluator's name at this revision.
    pub name: String,
    /// The definition.
    pub config: EvaluatorConfig,
    /// A judge's credential.
    pub provider_credential_id: Option<CredentialId>,
    /// The feedback keys.
    pub feedback_keys: Vec<String>,
    /// When it was written.
    pub created_at: Timestamp,
}

#[derive(sqlx::FromRow)]
struct EvaluatorRow {
    id: Uuid,
    name: String,
    description: Option<String>,
    kind: String,
    config: String,
    provider_credential_id: Option<Uuid>,
    feedback_keys: Vec<String>,
    revision: i32,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

fn config_of(kind: &str, text: &str) -> Result<EvaluatorConfig, MetaError> {
    let kind = EvaluatorKind::parse(kind).ok_or(MetaError::Corrupt("an unknown evaluator kind"))?;
    EvaluatorConfig::from_stored(kind, text)
        .map_err(|_| MetaError::Corrupt("an evaluator definition does not parse"))
}

fn revision_number(value: i32) -> u32 {
    u32::try_from(value).unwrap_or(1)
}

impl TryFrom<EvaluatorRow> for Evaluator {
    type Error = MetaError;

    fn try_from(row: EvaluatorRow) -> Result<Self, MetaError> {
        Ok(Self {
            id: EvaluatorId::from_uuid(row.id),
            name: row.name,
            description: row.description,
            config: config_of(&row.kind, &row.config)?,
            provider_credential_id: row.provider_credential_id.map(CredentialId::from_uuid),
            feedback_keys: row.feedback_keys,
            revision: revision_number(row.revision),
            created_at: timestamp(row.created_at),
            updated_at: timestamp(row.updated_at),
        })
    }
}

#[derive(sqlx::FromRow)]
struct RevisionRow {
    evaluator_id: Uuid,
    revision: i32,
    name: String,
    kind: String,
    config: String,
    provider_credential_id: Option<Uuid>,
    feedback_keys: Vec<String>,
    created_at: DateTime<Utc>,
}

impl TryFrom<RevisionRow> for EvaluatorRevision {
    type Error = MetaError;

    fn try_from(row: RevisionRow) -> Result<Self, MetaError> {
        Ok(Self {
            evaluator_id: EvaluatorId::from_uuid(row.evaluator_id),
            revision: revision_number(row.revision),
            name: row.name,
            config: config_of(&row.kind, &row.config)?,
            provider_credential_id: row.provider_credential_id.map(CredentialId::from_uuid),
            feedback_keys: row.feedback_keys,
            created_at: timestamp(row.created_at),
        })
    }
}

macro_rules! evaluator_columns {
    () => {
        "id, name, description, kind, config, provider_credential_id, feedback_keys, revision, \
         created_at, updated_at"
    };
}

/// The definition of `write` as stored.
fn stored_config(write: &EvaluatorWrite) -> Result<String, MetaError> {
    write
        .config
        .config_json()
        .map_err(|_| MetaError::Corrupt("an evaluator definition does not serialize"))
}

/// Writes revision `revision` of `evaluator` as `write` describes it.
async fn insert_revision(
    conn: &mut PgConnection,
    scope: &WorkspaceScope,
    evaluator: Uuid,
    revision: i32,
    write: &EvaluatorWrite,
    config: &str,
) -> Result<(), MetaError> {
    sqlx::query(
        "INSERT INTO evaluator_revisions (evaluator_id, workspace_id, revision, name, kind, \
             config, provider_credential_id, feedback_keys) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(evaluator)
    .bind(scope.workspace_id().as_uuid())
    .bind(revision)
    .bind(&write.name)
    .bind(write.config.kind().as_str())
    .bind(config)
    .bind(write.provider_credential_id.map(|id| id.as_uuid()))
    .bind(&write.feedback_keys)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// The `evaluators` repository.
#[derive(Clone, Copy, Debug)]
pub struct Evaluators<'a> {
    pool: &'a PgPool,
}

impl<'a> Evaluators<'a> {
    pub(crate) const fn new(pool: &'a PgPool) -> Self {
        Self { pool }
    }

    /// Creates an evaluator at revision 1. A taken name is
    /// [`MetaError::Conflict`] on [`EVALUATOR_NAME_CONSTRAINT`]; a
    /// credential of no workspace of the caller's is
    /// [`MetaError::MissingReference`] on
    /// [`EVALUATOR_CREDENTIAL_CONSTRAINT`].
    pub async fn create(
        &self,
        scope: &WorkspaceScope,
        write: &EvaluatorWrite,
    ) -> Result<Evaluator, MetaError> {
        let config = stored_config(write)?;
        let mut tx = self.pool.begin().await?;
        let row: EvaluatorRow = sqlx::query_as(concat!(
            "INSERT INTO evaluators (workspace_id, name, description, kind, config, \
                 provider_credential_id, feedback_keys) \
             VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING ",
            evaluator_columns!()
        ))
        .bind(scope.workspace_id().as_uuid())
        .bind(&write.name)
        .bind(write.description.as_deref())
        .bind(write.config.kind().as_str())
        .bind(&config)
        .bind(write.provider_credential_id.map(|id| id.as_uuid()))
        .bind(&write.feedback_keys)
        .fetch_one(&mut *tx)
        .await?;
        insert_revision(&mut tx, scope, row.id, 1, write, &config).await?;
        tx.commit().await?;
        Evaluator::try_from(row)
    }

    /// The live evaluator `id` of the workspace.
    pub async fn get(
        &self,
        scope: &WorkspaceScope,
        id: EvaluatorId,
    ) -> Result<Option<Evaluator>, MetaError> {
        let row: Option<EvaluatorRow> = sqlx::query_as(concat!(
            "SELECT ",
            evaluator_columns!(),
            " FROM evaluators WHERE id = $1 AND workspace_id = $2 AND deleted_at IS NULL"
        ))
        .bind(id.as_uuid())
        .bind(scope.workspace_id().as_uuid())
        .fetch_optional(self.pool)
        .await?;
        row.map(Evaluator::try_from).transpose()
    }

    /// A page of at most `limit` live evaluators, newest first, after
    /// `cursor`.
    pub async fn list(
        &self,
        scope: &WorkspaceScope,
        limit: u32,
        cursor: Option<&str>,
    ) -> Result<(Vec<Evaluator>, Option<String>), MetaError> {
        let after = cursor.map(Cursor::decode).transpose()?;
        let rows: Vec<EvaluatorRow> = sqlx::query_as(concat!(
            "SELECT ",
            evaluator_columns!(),
            " FROM evaluators WHERE workspace_id = $1 AND deleted_at IS NULL \
               AND ($2::timestamptz IS NULL OR (created_at, id) < ($2, $3)) \
             ORDER BY created_at DESC, id DESC LIMIT $4"
        ))
        .bind(scope.workspace_id().as_uuid())
        .bind(after.map(|c| c.created_at.to_datetime()))
        .bind(after.map_or(Uuid::nil(), |c| c.id))
        .bind(i64::from(limit) + 1)
        .fetch_all(self.pool)
        .await?;
        let evaluators = rows
            .into_iter()
            .map(Evaluator::try_from)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(paginate(evaluators, limit, |e| Cursor {
            created_at: e.created_at,
            id: e.id.as_uuid(),
        }))
    }

    /// Replaces the definition of live evaluator `id` with the next
    /// revision; `None` when there is none. A write of another kind is
    /// [`MetaError::Invalid`] (constraint `evaluators_kind_unchanged`).
    pub async fn replace(
        &self,
        scope: &WorkspaceScope,
        id: EvaluatorId,
        write: &EvaluatorWrite,
    ) -> Result<Option<Evaluator>, MetaError> {
        let config = stored_config(write)?;
        let mut tx = self.pool.begin().await?;
        let current: Option<(String, i32)> = sqlx::query_as(
            "SELECT kind, revision FROM evaluators \
             WHERE id = $1 AND workspace_id = $2 AND deleted_at IS NULL FOR UPDATE",
        )
        .bind(id.as_uuid())
        .bind(scope.workspace_id().as_uuid())
        .fetch_optional(&mut *tx)
        .await?;
        let Some((kind, revision)) = current else {
            return Ok(None);
        };
        if kind != write.config.kind().as_str() {
            return Err(MetaError::Invalid {
                constraint: Some("evaluators_kind_unchanged".to_owned()),
            });
        }
        let next = revision.saturating_add(1);
        let row: EvaluatorRow = sqlx::query_as(concat!(
            "UPDATE evaluators SET name = $3, description = $4, config = $5, \
                 provider_credential_id = $6, feedback_keys = $7, revision = $8, \
                 updated_at = now() \
             WHERE id = $1 AND workspace_id = $2 RETURNING ",
            evaluator_columns!()
        ))
        .bind(id.as_uuid())
        .bind(scope.workspace_id().as_uuid())
        .bind(&write.name)
        .bind(write.description.as_deref())
        .bind(&config)
        .bind(write.provider_credential_id.map(|c| c.as_uuid()))
        .bind(&write.feedback_keys)
        .bind(next)
        .fetch_one(&mut *tx)
        .await?;
        insert_revision(&mut tx, scope, id.as_uuid(), next, write, &config).await?;
        tx.commit().await?;
        Evaluator::try_from(row).map(Some)
    }

    /// Revision `revision` of evaluator `id` of the workspace; with
    /// `deleted`, also of a deleted evaluator (what the jobs that name it
    /// read).
    pub async fn revision(
        &self,
        scope: &WorkspaceScope,
        id: EvaluatorId,
        revision: u32,
        deleted: bool,
    ) -> Result<Option<EvaluatorRevision>, MetaError> {
        let Ok(revision) = i32::try_from(revision) else {
            return Ok(None);
        };
        let row: Option<RevisionRow> = sqlx::query_as(
            "SELECT r.evaluator_id, r.revision, r.name, r.kind, r.config, \
                 r.provider_credential_id, r.feedback_keys, r.created_at \
             FROM evaluator_revisions r JOIN evaluators e \
               ON e.id = r.evaluator_id AND e.workspace_id = r.workspace_id \
             WHERE r.evaluator_id = $1 AND r.workspace_id = $2 AND r.revision = $3 \
               AND ($4 OR e.deleted_at IS NULL)",
        )
        .bind(id.as_uuid())
        .bind(scope.workspace_id().as_uuid())
        .bind(revision)
        .bind(deleted)
        .fetch_optional(self.pool)
        .await?;
        row.map(EvaluatorRevision::try_from).transpose()
    }

    /// The rules of live evaluator `id`, locking it (the first step of a
    /// delete: the caller cancels the rules' queued jobs before
    /// [`Evaluators::delete_with`] deletes them); `None` when there is no
    /// such evaluator.
    pub async fn lock_rules_with(
        conn: &mut PgConnection,
        scope: &WorkspaceScope,
        id: EvaluatorId,
    ) -> Result<Option<Vec<RuleId>>, MetaError> {
        let found: Option<i32> = sqlx::query_scalar(
            "SELECT 1 FROM evaluators \
             WHERE id = $1 AND workspace_id = $2 AND deleted_at IS NULL FOR UPDATE",
        )
        .bind(id.as_uuid())
        .bind(scope.workspace_id().as_uuid())
        .fetch_optional(&mut *conn)
        .await?;
        if found.is_none() {
            return Ok(None);
        }
        let rules: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM evaluator_rules WHERE evaluator_id = $1 AND workspace_id = $2 \
             FOR UPDATE",
        )
        .bind(id.as_uuid())
        .bind(scope.workspace_id().as_uuid())
        .fetch_all(&mut *conn)
        .await?;
        Ok(Some(rules.into_iter().map(RuleId::from_uuid).collect()))
    }

    /// Soft-deletes evaluator `id` (locked by
    /// [`Evaluators::lock_rules_with`]) and deletes its rules: its name is
    /// free again and it lets go of its credential.
    pub async fn delete_with(
        conn: &mut PgConnection,
        scope: &WorkspaceScope,
        id: EvaluatorId,
    ) -> Result<bool, MetaError> {
        sqlx::query("DELETE FROM evaluator_rules WHERE evaluator_id = $1 AND workspace_id = $2")
            .bind(id.as_uuid())
            .bind(scope.workspace_id().as_uuid())
            .execute(&mut *conn)
            .await?;
        let deleted = sqlx::query(
            "UPDATE evaluators SET deleted_at = now(), provider_credential_id = NULL, \
                 updated_at = now() \
             WHERE id = $1 AND workspace_id = $2 AND deleted_at IS NULL",
        )
        .bind(id.as_uuid())
        .bind(scope.workspace_id().as_uuid())
        .execute(&mut *conn)
        .await?;
        Ok(deleted.rows_affected() > 0)
    }
}
