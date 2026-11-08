//! BYOK provider credentials and the workspace data keys that encrypt
//! them (`docs/architecture.md` section 8, ADR 0007, ADR 0013).
//!
//! A credential's secret is stored only as AES-256-GCM ciphertext under its
//! workspace's data key (DEK), which is stored only wrapped by a
//! [`KeyWrapper`] (`workspace_keys`); [`orrery_core::crypto`] has the
//! envelope. A workspace gets its DEK with its first credential. Reads
//! never decrypt: only [`ProviderCredentials::decrypt`] does, for the LLM
//! proxy and connection tests. Rotating the master key rewraps every DEK
//! ([`ProviderCredentials::rewrap_keys`]); secrets are not re-encrypted.
//! Shredding a workspace's keys ([`ProviderCredentials::shred`]) destroys
//! its wrapped DEKs, which makes every secret of the workspace unreadable
//! for good (crypto-shredding).

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use orrery_core::crypto::{CryptoError, DataKey, KeyWrapper, NONCE_LEN, Sealed, WrappedKey};
use orrery_core::ids::{CredentialId, ProjectId, WorkspaceId, WorkspaceScope};
use orrery_core::patch::Patch;
use orrery_core::secret::SecretString;
use orrery_core::time::Timestamp;
use serde_json::Value;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::error::MetaError;
use crate::rows::{optional_timestamp, timestamp};

/// The unique constraint on credential names in a workspace.
pub const CREDENTIAL_NAME_CONSTRAINT: &str = "provider_credentials_workspace_id_name_key";
/// The foreign key of evaluators on their credential: a credential an
/// evaluator uses cannot be deleted.
pub const CREDENTIAL_IN_USE_CONSTRAINT: &str =
    "evaluators_provider_credential_id_workspace_id_fkey";
/// The foreign key of a running experiment's target on its credential.
pub const CREDENTIAL_TARGET_IN_USE_CONSTRAINT: &str = "runner_credential_in_use";
/// The foreign key of a running experiment's pins on the credentials of its
/// pinned evaluator revisions.
pub const CREDENTIAL_PINNED_IN_USE_CONSTRAINT: &str = "runner_pinned_credential_in_use";
/// The running experiments a refused deletion names, at most.
pub const CREDENTIAL_BLOCKERS: u32 = 10;
/// The `master_key_id` of a shredded data key.
pub const SHREDDED_KEY_ID: &str = "shredded";

/// A credential as read: never its secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderCredential {
    /// Its id.
    pub id: CredentialId,
    /// Its workspace.
    pub workspace_id: WorkspaceId,
    /// Unique in the workspace.
    pub name: String,
    /// `openai_compatible`.
    pub provider: String,
    /// The OpenAI-compatible API root.
    pub base_url: String,
    /// The model used when a call names none.
    pub default_model: Option<String>,
    /// Non-secret headers sent with every call.
    pub extra_headers: BTreeMap<String, String>,
    /// The rate limit of calls.
    pub requests_per_minute: Option<u32>,
    /// The rate limit of tokens per model.
    pub tokens_per_minute: Option<u32>,
    /// When it was stored.
    pub created_at: Timestamp,
    /// When it last changed.
    pub updated_at: Timestamp,
    /// When it was last used for a call.
    pub last_used_at: Option<Timestamp>,
}

/// A credential with its decrypted secret. Never log or keep it longer
/// than a call.
#[derive(Debug)]
pub struct UsableCredential {
    /// The credential.
    pub credential: ProviderCredential,
    /// The secret (zeroized when dropped).
    pub api_key: SecretString,
}

/// A credential to store.
#[derive(Debug)]
pub struct NewCredential {
    /// Unique in the workspace.
    pub name: String,
    /// The OpenAI-compatible API root (validated by the caller).
    pub base_url: String,
    /// The default model.
    pub default_model: Option<String>,
    /// Non-secret headers (validated by the caller).
    pub extra_headers: BTreeMap<String, String>,
    /// Calls per minute.
    pub requests_per_minute: Option<u32>,
    /// Tokens per minute and model.
    pub tokens_per_minute: Option<u32>,
    /// The secret.
    pub api_key: SecretString,
}

/// A change of a credential (JSON Merge Patch).
#[derive(Debug, Default)]
pub struct CredentialUpdate {
    /// A new name.
    pub name: Option<String>,
    /// A new base URL.
    pub base_url: Option<String>,
    /// A new or cleared default model.
    pub default_model: Patch<String>,
    /// New headers (replacing all of them).
    pub extra_headers: Option<BTreeMap<String, String>>,
    /// A new or cleared rate limit of calls.
    pub requests_per_minute: Patch<u32>,
    /// A new or cleared rate limit of tokens.
    pub tokens_per_minute: Patch<u32>,
    /// A new secret (rotation): sealed under the workspace's active key.
    pub api_key: Option<SecretString>,
}

/// What a master key rotation did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RewrapReport {
    /// Data keys rewrapped under the current master key.
    pub rewrapped: u64,
    /// Data keys that were under it already (or shredded).
    pub unchanged: u64,
}

#[derive(sqlx::FromRow)]
struct CredentialRow {
    id: Uuid,
    workspace_id: Uuid,
    name: String,
    provider: String,
    base_url: String,
    default_model: Option<String>,
    extra_headers: Value,
    requests_per_minute: Option<i32>,
    tokens_per_minute: Option<i32>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    last_used_at: Option<DateTime<Utc>>,
}

/// The columns of [`CredentialRow`], as a literal for `concat!`.
macro_rules! credential_columns {
    () => {
        "id, workspace_id, name, provider, base_url, default_model, extra_headers, \
         requests_per_minute, tokens_per_minute, created_at, updated_at, last_used_at"
    };
}

fn limit(value: Option<i32>) -> Option<u32> {
    value.and_then(|v| u32::try_from(v).ok())
}

fn stored_limit(value: Option<u32>) -> Option<i32> {
    value.map(|v| i32::try_from(v).unwrap_or(i32::MAX))
}

impl TryFrom<CredentialRow> for ProviderCredential {
    type Error = MetaError;

    fn try_from(row: CredentialRow) -> Result<Self, Self::Error> {
        let extra_headers: BTreeMap<String, String> = serde_json::from_value(row.extra_headers)
            .map_err(|_| MetaError::Corrupt("extra headers are not strings"))?;
        Ok(Self {
            id: CredentialId::from_uuid(row.id),
            workspace_id: WorkspaceId::from_uuid(row.workspace_id),
            name: row.name,
            provider: row.provider,
            base_url: row.base_url,
            default_model: row.default_model,
            extra_headers,
            requests_per_minute: limit(row.requests_per_minute),
            tokens_per_minute: limit(row.tokens_per_minute),
            created_at: timestamp(row.created_at),
            updated_at: timestamp(row.updated_at),
            last_used_at: optional_timestamp(row.last_used_at),
        })
    }
}

#[derive(sqlx::FromRow)]
struct KeyRow {
    id: Uuid,
    master_key_id: String,
    wrapped_key: Vec<u8>,
    nonce: Vec<u8>,
}

impl KeyRow {
    fn wrapped(&self) -> Result<WrappedKey, MetaError> {
        let nonce: [u8; NONCE_LEN] = self
            .nonce
            .as_slice()
            .try_into()
            .map_err(|_| MetaError::Corrupt("a key nonce is not 12 bytes"))?;
        Ok(WrappedKey {
            key_id: self.master_key_id.clone(),
            sealed: Sealed {
                nonce,
                ciphertext: self.wrapped_key.clone(),
            },
        })
    }
}

/// A data key and its workspace.
#[derive(sqlx::FromRow)]
struct StoredKey {
    workspace_id: Uuid,
    #[sqlx(flatten)]
    key: KeyRow,
}

/// Provider credentials.
#[derive(Clone, Copy, Debug)]
pub struct ProviderCredentials<'a> {
    pool: &'a PgPool,
}

/// The workspace's active data key, created (and wrapped) when it has
/// none; concurrent first credentials of a workspace agree on one key.
async fn active_key(
    conn: &mut PgConnection,
    workspace: WorkspaceId,
    keys: &dyn KeyWrapper,
) -> Result<(Uuid, DataKey), MetaError> {
    const ACTIVE: &str = "SELECT id, master_key_id, wrapped_key, nonce FROM workspace_keys \
         WHERE workspace_id = $1 AND retired_at IS NULL";
    let existing: Option<KeyRow> = sqlx::query_as(ACTIVE)
        .bind(workspace.as_uuid())
        .fetch_optional(&mut *conn)
        .await?;
    if let Some(row) = existing {
        let dek = keys.unwrap(workspace, &row.wrapped()?).await?;
        return Ok((row.id, dek));
    }
    let dek = DataKey::generate()?;
    let wrapped = keys.wrap(workspace, &dek).await?;
    let inserted: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO workspace_keys (workspace_id, master_key_id, wrapped_key, nonce) \
         VALUES ($1, $2, $3, $4) \
         ON CONFLICT (workspace_id) WHERE retired_at IS NULL DO NOTHING RETURNING id",
    )
    .bind(workspace.as_uuid())
    .bind(&wrapped.key_id)
    .bind(&wrapped.sealed.ciphertext)
    .bind(wrapped.sealed.nonce.as_slice())
    .fetch_optional(&mut *conn)
    .await?;
    if let Some(id) = inserted {
        return Ok((id, dek));
    }
    // Another transaction created it first: use theirs.
    let row: KeyRow = sqlx::query_as(ACTIVE)
        .bind(workspace.as_uuid())
        .fetch_one(&mut *conn)
        .await?;
    let dek = keys.unwrap(workspace, &row.wrapped()?).await?;
    Ok((row.id, dek))
}

impl<'a> ProviderCredentials<'a> {
    pub(crate) const fn new(pool: &'a PgPool) -> Self {
        Self { pool }
    }

    /// Stores a credential, its secret sealed under the workspace's
    /// active data key (created with the workspace's first credential).
    pub async fn create(
        &self,
        scope: &WorkspaceScope,
        new: NewCredential,
        keys: &dyn KeyWrapper,
    ) -> Result<ProviderCredential, MetaError> {
        let workspace = scope.workspace_id();
        let id = CredentialId::new_v7();
        let mut tx = self.pool.begin().await?;
        let (key_id, dek) = active_key(&mut tx, workspace, keys).await?;
        let sealed = dek.seal_secret(workspace, id, &new.api_key)?;
        drop(dek);
        let headers = serde_json::to_value(&new.extra_headers)
            .map_err(|_| MetaError::Corrupt("extra headers"))?;
        let row: CredentialRow = sqlx::query_as(concat!(
            "INSERT INTO provider_credentials (id, workspace_id, name, base_url, default_model, \
                 extra_headers, requests_per_minute, tokens_per_minute, workspace_key_id, \
                 secret_ciphertext, secret_nonce) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) RETURNING ",
            credential_columns!()
        ))
        .bind(id.as_uuid())
        .bind(workspace.as_uuid())
        .bind(&new.name)
        .bind(&new.base_url)
        .bind(new.default_model.as_deref())
        .bind(&headers)
        .bind(stored_limit(new.requests_per_minute))
        .bind(stored_limit(new.tokens_per_minute))
        .bind(key_id)
        .bind(&sealed.ciphertext)
        .bind(sealed.nonce.as_slice())
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        row.try_into()
    }

    /// The workspace's credentials, by name.
    pub async fn list(&self, scope: &WorkspaceScope) -> Result<Vec<ProviderCredential>, MetaError> {
        let rows: Vec<CredentialRow> = sqlx::query_as(concat!(
            "SELECT ",
            credential_columns!(),
            " FROM provider_credentials WHERE workspace_id = $1 ORDER BY name, id"
        ))
        .bind(scope.workspace_id().as_uuid())
        .fetch_all(self.pool)
        .await?;
        rows.into_iter().map(TryInto::try_into).collect()
    }

    /// Credential `id` of the workspace.
    pub async fn get(
        &self,
        scope: &WorkspaceScope,
        id: CredentialId,
    ) -> Result<Option<ProviderCredential>, MetaError> {
        let row: Option<CredentialRow> = sqlx::query_as(concat!(
            "SELECT ",
            credential_columns!(),
            " FROM provider_credentials WHERE workspace_id = $1 AND id = $2"
        ))
        .bind(scope.workspace_id().as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(self.pool)
        .await?;
        row.map(TryInto::try_into).transpose()
    }

    /// Changes credential `id` of the workspace; `None` when there is no
    /// such credential. A new secret is sealed under the workspace's
    /// active data key.
    pub async fn update(
        &self,
        scope: &WorkspaceScope,
        id: CredentialId,
        update: CredentialUpdate,
        keys: &dyn KeyWrapper,
    ) -> Result<Option<ProviderCredential>, MetaError> {
        let workspace = scope.workspace_id();
        let mut tx = self.pool.begin().await?;
        let exists: Option<i32> = sqlx::query_scalar(
            "SELECT 1 FROM provider_credentials WHERE workspace_id = $1 AND id = $2 FOR UPDATE",
        )
        .bind(workspace.as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(&mut *tx)
        .await?;
        if exists.is_none() {
            return Ok(None);
        }
        let secret = match &update.api_key {
            Some(api_key) => {
                let (key_id, dek) = active_key(&mut tx, workspace, keys).await?;
                Some((key_id, dek.seal_secret(workspace, id, api_key)?))
            }
            None => None,
        };
        let headers = update
            .extra_headers
            .as_ref()
            .map(serde_json::to_value)
            .transpose()
            .map_err(|_| MetaError::Corrupt("extra headers"))?;
        let (model_set, model) = update.default_model.into_column();
        let (rpm_set, rpm) = update.requests_per_minute.into_column();
        let (tpm_set, tpm) = update.tokens_per_minute.into_column();
        let row: CredentialRow = sqlx::query_as(concat!(
            "UPDATE provider_credentials SET \
                 name = coalesce($3, name), \
                 base_url = coalesce($4, base_url), \
                 default_model = CASE WHEN $5 THEN $6 ELSE default_model END, \
                 extra_headers = coalesce($7, extra_headers), \
                 requests_per_minute = CASE WHEN $8 THEN $9 ELSE requests_per_minute END, \
                 tokens_per_minute = CASE WHEN $10 THEN $11 ELSE tokens_per_minute END, \
                 workspace_key_id = coalesce($12, workspace_key_id), \
                 secret_ciphertext = coalesce($13, secret_ciphertext), \
                 secret_nonce = coalesce($14, secret_nonce), \
                 updated_at = now() \
             WHERE workspace_id = $1 AND id = $2 RETURNING ",
            credential_columns!()
        ))
        .bind(workspace.as_uuid())
        .bind(id.as_uuid())
        .bind(update.name.as_deref())
        .bind(update.base_url.as_deref())
        .bind(model_set)
        .bind(model.as_deref())
        .bind(headers)
        .bind(rpm_set)
        .bind(stored_limit(rpm))
        .bind(tpm_set)
        .bind(stored_limit(tpm))
        .bind(secret.as_ref().map(|(key, _)| *key))
        .bind(secret.as_ref().map(|(_, sealed)| sealed.ciphertext.clone()))
        .bind(secret.as_ref().map(|(_, sealed)| sealed.nonce.to_vec()))
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        row.try_into().map(Some)
    }

    /// Deletes credential `id` of the workspace; `false` when there is no
    /// such credential. Fails with a conflict on
    /// [`CREDENTIAL_IN_USE_CONSTRAINT`] while an evaluator uses it,
    /// [`CREDENTIAL_TARGET_IN_USE_CONSTRAINT`] while a running experiment's
    /// target uses it, or [`CREDENTIAL_PINNED_IN_USE_CONSTRAINT`] while a
    /// running experiment pinned an evaluator revision that uses it.
    pub async fn delete(
        &self,
        scope: &WorkspaceScope,
        id: CredentialId,
    ) -> Result<bool, MetaError> {
        let deleted =
            sqlx::query("DELETE FROM provider_credentials WHERE workspace_id = $1 AND id = $2")
                .bind(scope.workspace_id().as_uuid())
                .bind(id.as_uuid())
                .execute(self.pool)
                .await
                .map_err(|err| match MetaError::from(err) {
                    MetaError::MissingReference { constraint } => {
                        MetaError::Conflict { constraint }
                    }
                    other => other,
                })?;
        Ok(deleted.rows_affected() > 0)
    }

    /// The running experiments that retain credential `id` of the
    /// workspace, through their target or a pinned evaluator revision: at
    /// most [`CREDENTIAL_BLOCKERS`], in id order.
    pub async fn running_experiments(
        &self,
        scope: &WorkspaceScope,
        id: CredentialId,
    ) -> Result<Vec<ProjectId>, MetaError> {
        let ids: Vec<Uuid> = sqlx::query_scalar(
            "SELECT project_id FROM experiment_runners \
                 WHERE workspace_id = $1 AND live_credential_id = $2 \
             UNION \
             SELECT project_id FROM experiment_runner_credentials \
                 WHERE workspace_id = $1 AND credential_id = $2 \
             ORDER BY project_id LIMIT $3",
        )
        .bind(scope.workspace_id().as_uuid())
        .bind(id.as_uuid())
        .bind(i64::from(CREDENTIAL_BLOCKERS))
        .fetch_all(self.pool)
        .await?;
        Ok(ids.into_iter().map(ProjectId::from_uuid).collect())
    }

    /// Credential `id` of the workspace with its secret decrypted, for one
    /// call; `None` when there is no such credential. Fails with
    /// [`MetaError::Encryption`] when the secret cannot be decrypted (its
    /// key was shredded, or wrapped by a master key this process lacks).
    pub async fn decrypt(
        &self,
        scope: &WorkspaceScope,
        id: CredentialId,
        keys: &dyn KeyWrapper,
    ) -> Result<Option<UsableCredential>, MetaError> {
        #[derive(sqlx::FromRow)]
        struct SecretRow {
            #[sqlx(flatten)]
            credential: CredentialRow,
            secret_ciphertext: Vec<u8>,
            secret_nonce: Vec<u8>,
            master_key_id: String,
            wrapped_key: Vec<u8>,
            nonce: Vec<u8>,
            key_id: Uuid,
        }
        let workspace = scope.workspace_id();
        // Routing metadata and ciphertext must belong to the same snapshot:
        // a concurrent PATCH may rotate both the destination and its secret.
        let row: Option<SecretRow> = sqlx::query_as(
            "SELECT c.*, k.master_key_id, k.wrapped_key, \
                 k.nonce, k.id AS key_id \
             FROM provider_credentials c \
             JOIN workspace_keys k ON k.id = c.workspace_key_id AND k.workspace_id = c.workspace_id \
             WHERE c.workspace_id = $1 AND c.id = $2",
        )
        .bind(workspace.as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let credential = row.credential.try_into()?;
        let key = KeyRow {
            id: row.key_id,
            master_key_id: row.master_key_id,
            wrapped_key: row.wrapped_key,
            nonce: row.nonce,
        };
        if key.master_key_id == SHREDDED_KEY_ID {
            return Err(MetaError::Encryption(CryptoError::Decrypt));
        }
        let dek = keys.unwrap(workspace, &key.wrapped()?).await?;
        let nonce: [u8; NONCE_LEN] = row
            .secret_nonce
            .as_slice()
            .try_into()
            .map_err(|_| MetaError::Corrupt("a secret nonce is not 12 bytes"))?;
        let api_key = dek.open_secret(
            workspace,
            id,
            &Sealed {
                nonce,
                ciphertext: row.secret_ciphertext,
            },
        )?;
        Ok(Some(UsableCredential {
            credential,
            api_key,
        }))
    }

    /// Records that credential `id` was used at `at`.
    pub async fn touch(
        &self,
        scope: &WorkspaceScope,
        id: CredentialId,
        at: Timestamp,
    ) -> Result<(), MetaError> {
        sqlx::query(
            "UPDATE provider_credentials SET last_used_at = $3 \
             WHERE workspace_id = $1 AND id = $2 AND (last_used_at IS NULL OR last_used_at < $3)",
        )
        .bind(scope.workspace_id().as_uuid())
        .bind(id.as_uuid())
        .bind(at.to_datetime())
        .execute(self.pool)
        .await?;
        Ok(())
    }

    /// Rewraps every data key that the current master key of `keys`
    /// did not wrap (`orrery admin rotate-master-key`), in batches, each in
    /// a transaction. `keys` must still hold the previous keys.
    pub async fn rewrap_keys(&self, keys: &dyn KeyWrapper) -> Result<RewrapReport, MetaError> {
        const BATCH: i64 = 100;
        let current = keys.current_key_id().to_owned();
        let mut report = RewrapReport::default();
        loop {
            let mut tx = self.pool.begin().await?;
            let rows: Vec<StoredKey> = sqlx::query_as(
                "SELECT id, workspace_id, master_key_id, wrapped_key, nonce FROM workspace_keys \
                 WHERE master_key_id <> $1 AND master_key_id <> $2 \
                 ORDER BY id LIMIT $3 FOR UPDATE SKIP LOCKED",
            )
            .bind(&current)
            .bind(SHREDDED_KEY_ID)
            .bind(BATCH)
            .fetch_all(&mut *tx)
            .await?;
            if rows.is_empty() {
                tx.rollback().await?;
                break;
            }
            for stored in rows {
                let workspace = WorkspaceId::from_uuid(stored.workspace_id);
                let id = stored.key.id;
                let row = stored.key;
                let dek = keys.unwrap(workspace, &row.wrapped()?).await?;
                let wrapped = keys.wrap(workspace, &dek).await?;
                sqlx::query(
                    "UPDATE workspace_keys SET master_key_id = $2, wrapped_key = $3, nonce = $4 \
                     WHERE id = $1",
                )
                .bind(id)
                .bind(&wrapped.key_id)
                .bind(&wrapped.sealed.ciphertext)
                .bind(wrapped.sealed.nonce.as_slice())
                .execute(&mut *tx)
                .await?;
                report.rewrapped += 1;
            }
            tx.commit().await?;
        }
        let unchanged: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM workspace_keys WHERE master_key_id IN ($1, $2)",
        )
        .bind(&current)
        .bind(SHREDDED_KEY_ID)
        .fetch_one(self.pool)
        .await?;
        report.unchanged = u64::try_from(unchanged)
            .unwrap_or(0)
            .saturating_sub(report.rewrapped);
        Ok(report)
    }

    /// Destroys every data key of the workspace (crypto-shredding): the
    /// wrapped keys are overwritten and retired, so no secret stored under
    /// them can ever be decrypted again, whatever master key is at hand;
    /// the credentials stay, unusable until their secret is stored again
    /// (under a new key). Returns how many keys were destroyed.
    /// Shreds the workspace's data keys created before `before`, never later
    /// ones: a shred repeated after a restore (ADR 0034). Returns how many.
    pub async fn shred_before(
        &self,
        scope: &WorkspaceScope,
        before: Timestamp,
    ) -> Result<u64, MetaError> {
        let destroyed = sqlx::query(
            "UPDATE workspace_keys SET master_key_id = $2, \
                 wrapped_key = '\\x000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000'::bytea, \
                 nonce = '\\x000000000000000000000000'::bytea, \
                 retired_at = coalesce(retired_at, now()) \
             WHERE workspace_id = $1 AND master_key_id <> $2 AND created_at < $3",
        )
        .bind(scope.workspace_id().as_uuid())
        .bind(SHREDDED_KEY_ID)
        .bind(before.to_datetime())
        .execute(self.pool)
        .await?;
        Ok(destroyed.rows_affected())
    }

    pub async fn shred(&self, scope: &WorkspaceScope) -> Result<u64, MetaError> {
        let destroyed = sqlx::query(
            "UPDATE workspace_keys SET master_key_id = $2, \
                 wrapped_key = '\\x000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000'::bytea, \
                 nonce = '\\x000000000000000000000000'::bytea, \
                 retired_at = coalesce(retired_at, now()) \
             WHERE workspace_id = $1 AND master_key_id <> $2",
        )
        .bind(scope.workspace_id().as_uuid())
        .bind(SHREDDED_KEY_ID)
        .execute(self.pool)
        .await?;
        Ok(destroyed.rows_affected())
    }
}
