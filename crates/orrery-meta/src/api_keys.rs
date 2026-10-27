//! API keys (`docs/architecture.md` section 7).
//!
//! A key belongs to one workspace. Only its public prefix and the SHA-256
//! of its secret are stored ([`orrery_core::api_key`] explains why one
//! SHA-256 suffices); the full key is returned once, when it is created.
//! Authentication looks a key up by prefix ([`ApiKeys::lookup`]) and checks
//! the secret, revocation and expiry with [`StoredApiKey::check`].

use chrono::{DateTime, Utc};
use orrery_core::api_key::{ApiKey, SECRET_HASH_LEN};
use orrery_core::ids::{ApiKeyId, WorkspaceId, WorkspaceScope};
use orrery_core::secret::SecretString;
use orrery_core::time::Timestamp;
use sqlx::{PgExecutor, PgPool};
use uuid::Uuid;

use crate::error::MetaError;
use crate::rows::{optional_timestamp, timestamp};

/// The unique index on key prefixes.
pub const API_KEY_PREFIX_CONSTRAINT: &str = "api_keys_prefix_key";

/// How many fresh prefixes [`ApiKeys::create`] tries before giving up. A
/// collision of two 60-bit random prefixes is already improbable.
const CREATE_ATTEMPTS: usize = 3;

/// An API key's record (never its secret).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApiKeyRecord {
    /// Its id.
    pub id: ApiKeyId,
    /// The workspace it acts in.
    pub workspace_id: WorkspaceId,
    /// Display name.
    pub name: String,
    /// The public prefix (`orr_` and 12 base32 characters).
    pub prefix: String,
    /// When it was created.
    pub created_at: Timestamp,
    /// When it was last used (updated at most about once a minute).
    pub last_used_at: Option<Timestamp>,
    /// When it stops working, if ever.
    pub expires_at: Option<Timestamp>,
    /// When it was revoked, if it was.
    pub revoked_at: Option<Timestamp>,
}

/// A key that was just created: its record and the full key, which is
/// never available again.
#[derive(Debug)]
pub struct CreatedApiKey {
    /// The record.
    pub record: ApiKeyRecord,
    /// The full key (`<prefix>_<secret>`). Show it once; never log it.
    pub key: SecretString,
}

/// What authentication needs to know about a stored key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredApiKey {
    /// Its id.
    pub id: ApiKeyId,
    /// The workspace it acts in.
    pub workspace_id: WorkspaceId,
    /// SHA-256 of the secret.
    pub secret_sha256: [u8; SECRET_HASH_LEN],
    /// When it stops working, if ever.
    pub expires_at: Option<Timestamp>,
    /// When it was revoked, if it was.
    pub revoked_at: Option<Timestamp>,
}

/// Why a presented key is not accepted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum KeyRejection {
    /// The secret does not match (or no key has the prefix).
    #[error("invalid API key")]
    Invalid,
    /// The key was revoked.
    #[error("the API key was revoked")]
    Revoked,
    /// The key expired.
    #[error("the API key expired")]
    Expired,
}

impl StoredApiKey {
    /// Checks a presented key against this record at time `now`: the
    /// secret (in constant time) first, so a caller without the secret
    /// learns nothing about the key, then revocation, then expiry.
    pub fn check(&self, key: &ApiKey, now: Timestamp) -> Result<(), KeyRejection> {
        if !key.verify(&self.secret_sha256) {
            return Err(KeyRejection::Invalid);
        }
        if self.revoked_at.is_some_and(|at| at <= now) {
            return Err(KeyRejection::Revoked);
        }
        if self.expires_at.is_some_and(|at| at <= now) {
            return Err(KeyRejection::Expired);
        }
        Ok(())
    }
}

#[derive(sqlx::FromRow)]
struct ApiKeyRow {
    id: Uuid,
    workspace_id: Uuid,
    name: String,
    prefix: String,
    created_at: DateTime<Utc>,
    last_used_at: Option<DateTime<Utc>>,
    expires_at: Option<DateTime<Utc>>,
    revoked_at: Option<DateTime<Utc>>,
}

impl From<ApiKeyRow> for ApiKeyRecord {
    fn from(row: ApiKeyRow) -> Self {
        Self {
            id: ApiKeyId::from_uuid(row.id),
            workspace_id: WorkspaceId::from_uuid(row.workspace_id),
            name: row.name,
            prefix: row.prefix,
            created_at: timestamp(row.created_at),
            last_used_at: optional_timestamp(row.last_used_at),
            expires_at: optional_timestamp(row.expires_at),
            revoked_at: optional_timestamp(row.revoked_at),
        }
    }
}

#[derive(sqlx::FromRow)]
struct StoredRow {
    id: Uuid,
    workspace_id: Uuid,
    secret_sha256: Vec<u8>,
    expires_at: Option<DateTime<Utc>>,
    revoked_at: Option<DateTime<Utc>>,
}

/// The columns of [`ApiKeyRow`], as a literal for `concat!`.
macro_rules! api_key_columns {
    () => {
        "id, workspace_id, name, prefix, created_at, last_used_at, expires_at, revoked_at"
    };
}

/// API keys.
#[derive(Clone, Copy, Debug)]
pub struct ApiKeys<'a> {
    pool: &'a PgPool,
}

impl<'a> ApiKeys<'a> {
    pub(crate) const fn new(pool: &'a PgPool) -> Self {
        Self { pool }
    }

    /// Creates a key with a fresh random prefix and secret.
    pub async fn create(
        &self,
        scope: &WorkspaceScope,
        name: &str,
        expires_at: Option<Timestamp>,
    ) -> Result<CreatedApiKey, MetaError> {
        let mut attempt = 0;
        loop {
            attempt += 1;
            let key = ApiKey::generate().map_err(|_| MetaError::RandomUnavailable)?;
            match insert_api_key(self.pool, scope, name, &key, expires_at).await {
                Ok(record) => {
                    return Ok(CreatedApiKey {
                        record,
                        key: key.to_key_string(),
                    });
                }
                Err(err)
                    if err.violates(API_KEY_PREFIX_CONSTRAINT) && attempt < CREATE_ATTEMPTS => {}
                Err(err) => return Err(err),
            }
        }
    }

    /// Registers a key that was generated elsewhere (the bootstrap key).
    /// Fails with [`MetaError::Conflict`] on [`API_KEY_PREFIX_CONSTRAINT`]
    /// when its prefix is taken.
    pub async fn register(
        &self,
        scope: &WorkspaceScope,
        name: &str,
        key: &ApiKey,
        expires_at: Option<Timestamp>,
    ) -> Result<ApiKeyRecord, MetaError> {
        insert_api_key(self.pool, scope, name, key, expires_at).await
    }

    /// The keys of the workspace, revoked ones included, newest first.
    pub async fn list(&self, scope: &WorkspaceScope) -> Result<Vec<ApiKeyRecord>, MetaError> {
        let rows: Vec<ApiKeyRow> = sqlx::query_as(concat!(
            "SELECT ",
            api_key_columns!(),
            " FROM api_keys WHERE workspace_id = $1 ORDER BY created_at DESC, id DESC"
        ))
        .bind(scope.workspace_id().as_uuid())
        .fetch_all(self.pool)
        .await?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    /// The key `id` of the workspace.
    pub async fn get(
        &self,
        scope: &WorkspaceScope,
        id: ApiKeyId,
    ) -> Result<Option<ApiKeyRecord>, MetaError> {
        let row: Option<ApiKeyRow> = sqlx::query_as(concat!(
            "SELECT ",
            api_key_columns!(),
            " FROM api_keys WHERE workspace_id = $1 AND id = $2"
        ))
        .bind(scope.workspace_id().as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(self.pool)
        .await?;
        Ok(row.map(Into::into))
    }

    /// Revokes the key `id` of the workspace; `None` if there is no such
    /// key. Revoking a revoked key keeps its first revocation time.
    pub async fn revoke(
        &self,
        scope: &WorkspaceScope,
        id: ApiKeyId,
    ) -> Result<Option<ApiKeyRecord>, MetaError> {
        let row: Option<ApiKeyRow> = sqlx::query_as(concat!(
            "UPDATE api_keys SET revoked_at = coalesce(revoked_at, now()) \
             WHERE workspace_id = $1 AND id = $2 RETURNING ",
            api_key_columns!()
        ))
        .bind(scope.workspace_id().as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(self.pool)
        .await?;
        Ok(row.map(Into::into))
    }

    /// The stored key with `prefix`, whatever its workspace: the lookup
    /// that authentication starts from. Check the presented key with
    /// [`StoredApiKey::check`].
    pub async fn lookup(&self, prefix: &str) -> Result<Option<StoredApiKey>, MetaError> {
        let row: Option<StoredRow> = sqlx::query_as(
            "SELECT id, workspace_id, secret_sha256, expires_at, revoked_at \
             FROM api_keys WHERE prefix = $1",
        )
        .bind(prefix)
        .fetch_optional(self.pool)
        .await?;
        row.map(|row| {
            Ok(StoredApiKey {
                id: ApiKeyId::from_uuid(row.id),
                workspace_id: WorkspaceId::from_uuid(row.workspace_id),
                secret_sha256: row
                    .secret_sha256
                    .try_into()
                    .map_err(|_| MetaError::Corrupt("API key hash is not 32 bytes"))?,
                expires_at: optional_timestamp(row.expires_at),
                revoked_at: optional_timestamp(row.revoked_at),
            })
        })
        .transpose()
    }

    /// Records that the key `id` was used at `at` (never moving
    /// `last_used_at` back). Authentication calls it at most about once a
    /// minute per key.
    pub async fn touch(&self, id: ApiKeyId, at: Timestamp) -> Result<(), MetaError> {
        sqlx::query(
            "UPDATE api_keys SET last_used_at = $2 \
             WHERE id = $1 AND (last_used_at IS NULL OR last_used_at < $2)",
        )
        .bind(id.as_uuid())
        .bind(at.to_datetime())
        .execute(self.pool)
        .await?;
        Ok(())
    }
}

pub(crate) async fn insert_api_key(
    executor: impl PgExecutor<'_>,
    scope: &WorkspaceScope,
    name: &str,
    key: &ApiKey,
    expires_at: Option<Timestamp>,
) -> Result<ApiKeyRecord, MetaError> {
    let row: ApiKeyRow = sqlx::query_as(concat!(
        "INSERT INTO api_keys (workspace_id, name, prefix, secret_sha256, expires_at) \
         VALUES ($1, $2, $3, $4, $5) RETURNING ",
        api_key_columns!()
    ))
    .bind(scope.workspace_id().as_uuid())
    .bind(name)
    .bind(key.prefix())
    .bind(key.secret_sha256().as_slice())
    .bind(expires_at.map(Timestamp::to_datetime))
    .fetch_one(executor)
    .await?;
    Ok(row.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stored(key: &ApiKey) -> StoredApiKey {
        StoredApiKey {
            id: ApiKeyId::new_v7(),
            workspace_id: WorkspaceId::new_v7(),
            secret_sha256: key.secret_sha256(),
            expires_at: None,
            revoked_at: None,
        }
    }

    #[test]
    fn checks_secret_then_revocation_then_expiry() {
        let key = ApiKey::generate().unwrap();
        let other = ApiKey::generate().unwrap();
        let now = Timestamp::parse("2026-10-27T12:00:00Z").unwrap();
        let earlier = Timestamp::parse("2026-10-27T11:00:00Z").unwrap();
        let later = Timestamp::parse("2026-10-27T13:00:00Z").unwrap();

        let record = stored(&key);
        assert_eq!(record.check(&key, now), Ok(()));
        assert_eq!(record.check(&other, now), Err(KeyRejection::Invalid));

        let revoked = StoredApiKey {
            revoked_at: Some(earlier),
            ..stored(&key)
        };
        assert_eq!(revoked.check(&key, now), Err(KeyRejection::Revoked));
        // A wrong secret never learns that the key exists but is revoked.
        assert_eq!(revoked.check(&other, now), Err(KeyRejection::Invalid));

        let expired = StoredApiKey {
            expires_at: Some(now),
            ..stored(&key)
        };
        assert_eq!(expired.check(&key, now), Err(KeyRejection::Expired));
        let valid_until_later = StoredApiKey {
            expires_at: Some(later),
            ..stored(&key)
        };
        assert_eq!(valid_until_later.check(&key, now), Ok(()));
    }
}
