//! Leadership of a loop that one process at a time should run (the rule
//! scheduler, `docs/adr/0016-evaluator-revisions-rules-and-the-rule-scheduler.md`,
//! and the job compactor): a session-level Postgres advisory lock held on
//! a dedicated connection.
//!
//! The lock lasts as long as the session: when the leader exits, crashes
//! or loses its connection, Postgres releases it and another process's
//! next [`LeaderLock::try_acquire`] wins. The leader checks its
//! connection ([`LeaderLock::check`]) before each round of work and stops
//! leading when the check fails. The loops that use it must stay correct
//! when two processes briefly both believe they lead (the lock is an
//! optimization, not a fence).

use sqlx::{Connection as _, PgConnection, PgPool};

use crate::error::MetaError;

/// The advisory lock key of the rule scheduler: the bytes of `orrery_r`.
pub const RULE_SCHEDULER_LOCK: i64 = 0x6f72_7265_7279_5f72;

/// The advisory lock key of the job compactor, which the leading process
/// keeps between its runs: the bytes of `orrery_c`.
pub const JOB_COMPACTOR_LOCK: i64 = 0x6f72_7265_7279_5f63;

/// The advisory lock key of the archive scrub, which each pass holds so
/// that two passes cannot rewrite a segment from different tombstone sets:
/// the bytes of `orrery_s`.
pub const ARCHIVE_SCRUB_LOCK: i64 = 0x6f72_7265_7279_5f73;

/// A held leadership lock and the connection that holds it.
#[derive(Debug)]
pub struct LeaderLock {
    conn: PgConnection,
    key: i64,
}

impl LeaderLock {
    /// Takes the lock `key` on a connection of its own (detached from
    /// `pool`, so it does not occupy a pooled slot), or `None` when
    /// another session holds it.
    pub async fn try_acquire(pool: &PgPool, key: i64) -> Result<Option<Self>, MetaError> {
        let mut conn = pool.acquire().await?.detach();
        let held: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
            .bind(key)
            .fetch_one(&mut conn)
            .await?;
        if held {
            Ok(Some(Self { conn, key }))
        } else {
            let _ = conn.close().await;
            Ok(None)
        }
    }

    /// Whether the lock is still held: its connection answers (a session
    /// lock ends only with its session or an unlock).
    pub async fn check(&mut self) -> bool {
        sqlx::query("SELECT 1")
            .execute(&mut self.conn)
            .await
            .is_ok()
    }

    /// Releases the lock and closes its connection.
    pub async fn release(mut self) {
        let _ = sqlx::query("SELECT pg_advisory_unlock($1)")
            .bind(self.key)
            .execute(&mut self.conn)
            .await;
        let _ = self.conn.close().await;
    }
}
