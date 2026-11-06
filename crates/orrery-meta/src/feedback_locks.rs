//! Cross-process feedback serialization, bounded to 256 stripes per workspace.
use crate::{MetaError, MetaStore, Transaction};
use orrery_core::ids::{FeedbackId, WorkspaceScope};

impl MetaStore {
    /// Acquire feedback stripes in one transaction; dropping it releases them.
    /// Preparation, archive durability and trace-store completion happen while
    /// the caller holds this guard, so it holds a connection of the store's
    /// separate pool for feedback locks, never one of the shared pool.
    pub async fn lock_feedback(
        &self,
        scope: &WorkspaceScope,
        ids: &[FeedbackId],
    ) -> Result<Transaction<'static>, MetaError> {
        let mut tx = self.feedback_lock_pool().begin().await?;
        lock_feedback_with(&mut tx, scope, ids).await?;
        Ok(tx)
    }
}

/// Lock feedback stripes on an existing transaction (annotation submissions).
/// Hash collisions only serialize unrelated IDs; they never share stored data.
pub async fn lock_feedback_with(
    conn: &mut sqlx::PgConnection,
    scope: &WorkspaceScope,
    ids: &[FeedbackId],
) -> Result<(), MetaError> {
    let ids: Vec<_> = ids.iter().map(FeedbackId::as_uuid).collect();
    sqlx::query("SET LOCAL lock_timeout = '10s'")
        .execute(&mut *conn)
        .await?;
    // Postgres evaluates this volatile output after the ordered stripe input.
    // All callers acquire the same actual lock keys in ascending signed order.
    sqlx::query("SELECT pg_advisory_xact_lock(stripe) FROM (SELECT DISTINCT \
        (hashtextextended($1,0) & -256::bigint) | (hashtextextended(id::text,0) & 255::bigint) AS stripe \
        FROM unnest($2::uuid[]) AS id) AS stripes ORDER BY stripe")
        .bind(format!("orrery/feedback/v1/{}",scope.workspace_id()))
        .bind(ids).execute(conn).await?;
    Ok(())
}
