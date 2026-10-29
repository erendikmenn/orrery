//! Checking job keys (`docs/adr/0014-worker-tokens-and-lease-bound-job-keys.md`).
//!
//! A job key is checked against its job's row every time, with no cache:
//! the secret's hash in constant time first (so a caller without the
//! secret learns nothing about the job), then that the job is still
//! leased with the key's attempt and before `locked_until`. The lease
//! clears the stored hash when it ends, so a key stops working at once.

use orrery_core::ids::{JobId, WorkspaceId};
use orrery_core::job::{JobGrants, JobKey, JobKind};
use uuid::Uuid;

use crate::JobQueue;
use crate::error::QueueError;
use crate::model::JobAccess;

#[derive(sqlx::FromRow)]
struct KeyRow {
    workspace_id: Uuid,
    kind: String,
    idempotency_key: String,
    grants: serde_json::Value,
    lease_key_sha256: Option<Vec<u8>>,
    current: bool,
}

impl JobQueue {
    /// What `key` may do, when it belongs to a current lease; `None` for a
    /// key of no job, of an ended lease or with a wrong secret.
    /// `ephemeral_issuer` is this process's currently accepted local worker
    /// issuer, if any. It must come from server configuration, never a request.
    pub async fn job_access(
        &self,
        key: &JobKey,
        ephemeral_issuer: Option<&str>,
    ) -> Result<Option<JobAccess>, QueueError> {
        let row: Option<KeyRow> = sqlx::query_as(
            "SELECT workspace_id, kind, idempotency_key, grants, lease_key_sha256, \
                 (status = 'leased' AND attempts = $2 AND locked_until > clock_timestamp() \
                  AND (($3::text IS NOT NULL AND split_part(locked_by, '/', 1) = $3) \
                       OR EXISTS (SELECT 1 FROM worker_tokens t \
                                  WHERE t.id = CASE \
                                    WHEN split_part(j.locked_by, '/', 1) ~ \
                                      '^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$' \
                                    THEN split_part(j.locked_by, '/', 1)::uuid END \
                                    AND (t.revoked_at IS NULL OR t.revoked_at > clock_timestamp())))) AS current \
             FROM jobs j WHERE id = $1",
        )
        .bind(key.job_id().as_uuid())
        .bind(i32::try_from(key.attempt()).unwrap_or(-1))
        .bind(ephemeral_issuer)
        .fetch_optional(self.pool())
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let Some(hash) = row.lease_key_sha256 else {
            return Ok(None);
        };
        if !key.verify(&hash) || !row.current {
            return Ok(None);
        }
        Ok(Some(JobAccess {
            job_id: JobId::from_uuid(key.job_id().as_uuid()),
            attempt: key.attempt(),
            workspace_id: WorkspaceId::from_uuid(row.workspace_id),
            kind: JobKind::new(&row.kind).map_err(|_| QueueError::Corrupt("an invalid kind"))?,
            idempotency_key: row.idempotency_key,
            grants: serde_json::from_value::<JobGrants>(row.grants)
                .map_err(|_| QueueError::Corrupt("invalid grants"))?,
        }))
    }
}
