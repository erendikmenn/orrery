//! Worker tokens (`docs/adr/0014-worker-tokens-and-lease-bound-job-keys.md`).
//!
//! A worker token authenticates an eval worker fleet to the worker API.
//! Like an API key, only its public prefix and the SHA-256 of its secret
//! are stored, and the token is returned once, when it is created; unlike
//! one, it belongs to no workspace. Authentication looks a token up by
//! prefix ([`WorkerTokens::lookup`]) and checks it with
//! [`StoredWorkerToken::check`].

use chrono::{DateTime, Utc};
use orrery_core::api_key::SECRET_HASH_LEN;
use orrery_core::ids::WorkerTokenId;
use orrery_core::secret::SecretString;
use orrery_core::time::Timestamp;
use orrery_core::worker_token::WorkerToken;
use sqlx::PgPool;
use uuid::Uuid;

use crate::error::MetaError;
use crate::rows::{optional_timestamp, timestamp};

/// The unique index on token prefixes.
pub const WORKER_TOKEN_PREFIX_CONSTRAINT: &str = "worker_tokens_prefix_key";

/// How many fresh prefixes [`WorkerTokens::create`] tries.
const CREATE_ATTEMPTS: usize = 3;

/// A worker token's record (never its secret).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkerTokenRecord {
    /// Its id.
    pub id: WorkerTokenId,
    /// Display name (the fleet).
    pub name: String,
    /// The public prefix (`orrw_` and 12 base32 characters).
    pub prefix: String,
    /// When it was created.
    pub created_at: Timestamp,
    /// When it was last used (updated at most about once a minute).
    pub last_used_at: Option<Timestamp>,
    /// When it was revoked, if it was.
    pub revoked_at: Option<Timestamp>,
}

/// A token that was just created: its record and the full token, which
/// is never available again.
#[derive(Debug)]
pub struct CreatedWorkerToken {
    /// The record.
    pub record: WorkerTokenRecord,
    /// The full token. Show it once; never log it.
    pub token: SecretString,
}

/// What authentication needs to know about a stored token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredWorkerToken {
    /// Its id.
    pub id: WorkerTokenId,
    /// SHA-256 of the secret.
    pub secret_sha256: [u8; SECRET_HASH_LEN],
    /// When it was revoked, if it was.
    pub revoked_at: Option<Timestamp>,
}

impl StoredWorkerToken {
    /// Whether `token` is this record's token and still valid at `now`:
    /// the secret is compared in constant time first, so a caller without
    /// it learns nothing about the token.
    pub fn check(&self, token: &WorkerToken, now: Timestamp) -> bool {
        token.verify(&self.secret_sha256) && self.revoked_at.is_none_or(|at| at > now)
    }
}

#[derive(sqlx::FromRow)]
struct TokenRow {
    id: Uuid,
    name: String,
    prefix: String,
    created_at: DateTime<Utc>,
    last_used_at: Option<DateTime<Utc>>,
    revoked_at: Option<DateTime<Utc>>,
}

impl From<TokenRow> for WorkerTokenRecord {
    fn from(row: TokenRow) -> Self {
        Self {
            id: WorkerTokenId::from_uuid(row.id),
            name: row.name,
            prefix: row.prefix,
            created_at: timestamp(row.created_at),
            last_used_at: optional_timestamp(row.last_used_at),
            revoked_at: optional_timestamp(row.revoked_at),
        }
    }
}

/// Worker tokens.
#[derive(Clone, Copy, Debug)]
pub struct WorkerTokens<'a> {
    pool: &'a PgPool,
}

impl<'a> WorkerTokens<'a> {
    pub(crate) const fn new(pool: &'a PgPool) -> Self {
        Self { pool }
    }

    /// Creates a token with a fresh random prefix and secret.
    pub async fn create(&self, name: &str) -> Result<CreatedWorkerToken, MetaError> {
        let mut attempt = 0;
        loop {
            attempt += 1;
            let token = WorkerToken::generate().map_err(|_| MetaError::RandomUnavailable)?;
            let inserted: Result<TokenRow, MetaError> = sqlx::query_as(
                "INSERT INTO worker_tokens (name, prefix, secret_sha256) VALUES ($1, $2, $3) \
                 RETURNING id, name, prefix, created_at, last_used_at, revoked_at",
            )
            .bind(name)
            .bind(token.prefix())
            .bind(token.secret_sha256().as_slice())
            .fetch_one(self.pool)
            .await
            .map_err(MetaError::from);
            match inserted {
                Ok(row) => {
                    return Ok(CreatedWorkerToken {
                        record: row.into(),
                        token: token.to_token_string(),
                    });
                }
                Err(err)
                    if err.violates(WORKER_TOKEN_PREFIX_CONSTRAINT)
                        && attempt < CREATE_ATTEMPTS => {}
                Err(err) => return Err(err),
            }
        }
    }

    /// Every token, revoked ones included, newest first.
    pub async fn list(&self) -> Result<Vec<WorkerTokenRecord>, MetaError> {
        let rows: Vec<TokenRow> = sqlx::query_as(
            "SELECT id, name, prefix, created_at, last_used_at, revoked_at \
             FROM worker_tokens ORDER BY created_at DESC, id DESC",
        )
        .fetch_all(self.pool)
        .await?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    /// Revokes token `id`; `None` if there is no such token. Revoking a
    /// revoked token keeps its first revocation time.
    pub async fn revoke(&self, id: WorkerTokenId) -> Result<Option<WorkerTokenRecord>, MetaError> {
        let row: Option<TokenRow> = sqlx::query_as(
            "UPDATE worker_tokens SET revoked_at = coalesce(revoked_at, now()) WHERE id = $1 \
             RETURNING id, name, prefix, created_at, last_used_at, revoked_at",
        )
        .bind(id.as_uuid())
        .fetch_optional(self.pool)
        .await?;
        Ok(row.map(Into::into))
    }

    /// The stored token with `prefix`: the lookup authentication starts
    /// from.
    pub async fn lookup(&self, prefix: &str) -> Result<Option<StoredWorkerToken>, MetaError> {
        let row: Option<(Uuid, Vec<u8>, Option<DateTime<Utc>>)> = sqlx::query_as(
            "SELECT id, secret_sha256, revoked_at FROM worker_tokens WHERE prefix = $1",
        )
        .bind(prefix)
        .fetch_optional(self.pool)
        .await?;
        row.map(|(id, hash, revoked_at)| {
            Ok(StoredWorkerToken {
                id: WorkerTokenId::from_uuid(id),
                secret_sha256: hash
                    .try_into()
                    .map_err(|_| MetaError::Corrupt("worker token hash is not 32 bytes"))?,
                revoked_at: optional_timestamp(revoked_at),
            })
        })
        .transpose()
    }

    /// Records that token `id` was used at `at` (never moving
    /// `last_used_at` back).
    pub async fn touch(&self, id: WorkerTokenId, at: Timestamp) -> Result<(), MetaError> {
        sqlx::query(
            "UPDATE worker_tokens SET last_used_at = $2 \
             WHERE id = $1 AND (last_used_at IS NULL OR last_used_at < $2)",
        )
        .bind(id.as_uuid())
        .bind(at.to_datetime())
        .execute(self.pool)
        .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_the_secret_before_revocation() {
        let token = WorkerToken::generate().unwrap();
        let other = WorkerToken::generate().unwrap();
        let now = Timestamp::parse("2026-10-29T12:00:00Z").unwrap();
        let stored = StoredWorkerToken {
            id: WorkerTokenId::new_v7(),
            secret_sha256: token.secret_sha256(),
            revoked_at: None,
        };
        assert!(stored.check(&token, now));
        assert!(!stored.check(&other, now));
        let revoked = StoredWorkerToken {
            revoked_at: Some(now),
            ..stored.clone()
        };
        assert!(!revoked.check(&token, now));
        let later = StoredWorkerToken {
            revoked_at: Some(Timestamp::parse("2026-10-30T12:00:00Z").unwrap()),
            ..stored
        };
        assert!(later.check(&token, now));
    }
}
