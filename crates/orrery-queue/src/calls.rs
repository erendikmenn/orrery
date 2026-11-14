//! Rate limits and usage of LLM calls through the proxy
//! (`docs/adr/0013-an-orrery-side-llm-proxy-keeps-provider-keys-in-rust.md`).
//!
//! A lease reserves one call (one request, the job's estimated tokens) in
//! its buckets. [`JobQueue::begin_call`] uses that reservation for the
//! lease's first call and reserves anew for later ones (or refuses with
//! [`QueueError::RateLimited`] until the buckets refill);
//! [`JobQueue::finish_call`] corrects the token buckets with what the
//! provider reported and adds it to the job's usage.
//!
//! The lease's reservation stays the lease's (`lease_reserved`) until its
//! call settles: when the proxy dies between the provider's answer and the
//! settlement (failpoint `proxy.provider_answered_before_settle`), the
//! correction is lost but the lease's end returns the reservation, as for a
//! lease that made no call. A settlement that comes after the lease ended
//! (the reservation already returned) debits what the call used instead.
//! Only one call at a time uses it (`lease_call_open`): a call made while
//! the first is still open reserves anew, as a later call does.

use orrery_core::job::RateUnit;
use orrery_core::metrics::metrics;
use orrery_core::time::Timestamp;
use sqlx::PgConnection;

use crate::JobQueue;
use crate::buckets;
use crate::error::QueueError;
use crate::model::{CallReservation, CallUsage, JobAccess};

#[derive(sqlx::FromRow)]
struct CallRow {
    current: bool,
    lease_reserved: bool,
    lease_call_open: bool,
    rate_limit_keys: Vec<String>,
    estimated_units: i32,
}

/// Reserves the rate limits of one LLM call of the lease `access` belongs
/// to, in the caller's transaction ([`JobQueue::begin_call`]).
async fn reserve_call(
    conn: &mut PgConnection,
    access: &JobAccess,
) -> Result<CallReservation, QueueError> {
    let row: Option<CallRow> = sqlx::query_as(
        "SELECT (status = 'leased' AND attempts = $2 AND locked_until > now()) AS current, \
             lease_reserved, lease_call_open, rate_limit_keys, estimated_units \
         FROM jobs WHERE id = $1 FOR UPDATE",
    )
    .bind(access.job_id.as_uuid())
    .bind(i32::try_from(access.attempt).unwrap_or(-1))
    .fetch_optional(&mut *conn)
    .await?;
    let row = row.ok_or(QueueError::LeaseLost)?;
    if !row.current {
        return Err(QueueError::LeaseLost);
    }
    let units = u32::try_from(row.estimated_units).unwrap_or(0);
    let own = row.lease_reserved && !row.lease_call_open;
    let lease = own.then_some(access.attempt);
    if own {
        // The lease's own reservation: it stays the lease's until the call
        // settles (finish_call), so a lease that ends first returns it. No
        // other call uses it meanwhile.
        sqlx::query("UPDATE jobs SET lease_call_open = true WHERE id = $1")
            .bind(access.job_id.as_uuid())
            .execute(&mut *conn)
            .await?;
    } else if !row.rate_limit_keys.is_empty() {
        let mut locked = buckets::lock(&mut *conn, &row.rate_limit_keys).await?;
        if !locked.is_empty() {
            let now: chrono::DateTime<chrono::Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
                .fetch_one(&mut *conn)
                .await?;
            let now = Timestamp::from_micros(now.timestamp_micros());
            if let Err(retry_after) =
                buckets::take_all(&mut locked, &row.rate_limit_keys, units, now)
            {
                metrics().queue_rate_limited.inc();
                return Err(QueueError::RateLimited { retry_after });
            }
            buckets::store(&mut *conn, &locked).await?;
        }
    }
    Ok(CallReservation {
        job_id: access.job_id,
        tokens: units,
        keys: row.rate_limit_keys,
        lease,
    })
}

impl JobQueue {
    /// Reserves the rate limits of one LLM call of the lease `access`
    /// belongs to: [`QueueError::LeaseLost`] when the lease ended, and
    /// [`QueueError::RateLimited`] when a bucket has no room.
    pub async fn begin_call(&self, access: &JobAccess) -> Result<CallReservation, QueueError> {
        let mut tx = self.pool().begin().await?;
        let reserved = reserve_call(&mut tx, access).await;
        crate::lifecycle::settle(tx, reserved).await
    }

    /// Settles a call: corrects the token buckets by the difference
    /// between the reservation and the reported usage, gives the whole
    /// reservation back when no call reached the provider, and adds the
    /// usage to the job's totals. Runs whether or not the lease is still
    /// current: the call happened.
    pub async fn finish_call(
        &self,
        reservation: &CallReservation,
        usage: CallUsage,
    ) -> Result<(), QueueError> {
        let mut retries = 0;
        loop {
            let result = self.finish_call_once(reservation, usage).await;
            if retries < 2 && result.as_ref().err().is_some_and(definitely_aborted) {
                retries += 1;
                tokio::time::sleep(std::time::Duration::from_millis(10 * retries)).await;
                continue;
            }
            return result;
        }
    }

    async fn finish_call_once(
        &self,
        reservation: &CallReservation,
        usage: CallUsage,
    ) -> Result<(), QueueError> {
        let reserved = f64::from(reservation.tokens);
        let (prompt, completion, calls) = match usage {
            CallUsage::Reported {
                prompt_tokens,
                completion_tokens,
            } => (prompt_tokens, completion_tokens, 1),
            CallUsage::Unknown => (0, 0, 1),
            CallUsage::None => (0, 0, 0),
        };
        let mut tx = self.pool().begin().await?;
        // Completion, cancellation and the reaper also acquire the job
        // before its buckets. Settlement must use that same order. A call on
        // the lease's own reservation takes it from the lease now, unless
        // the lease ended first and returned it.
        let held: Option<Option<bool>> = sqlx::query_scalar(
            "SELECT lease_reserved AND status = 'leased' AND attempts = $2 \
             FROM jobs WHERE id = $1 FOR UPDATE",
        )
        .bind(reservation.job_id.as_uuid())
        .bind(
            reservation
                .lease
                .map(|lease| i32::try_from(lease).unwrap_or(-1)),
        )
        .fetch_optional(&mut *tx)
        .await?;
        let returned = reservation.lease.is_some() && !held.flatten().unwrap_or(false);
        if reservation.lease.is_some() && !returned {
            sqlx::query("UPDATE jobs SET lease_reserved = false WHERE id = $1")
                .bind(reservation.job_id.as_uuid())
                .execute(&mut *tx)
                .await?;
        }
        #[allow(clippy::cast_precision_loss)]
        let used = prompt.saturating_add(completion) as f64;
        // (requests, tokens) given back to the buckets; negative debits.
        let correction = match (usage, returned) {
            (CallUsage::Reported { .. }, false) => Some((0.0, reserved - used)),
            (CallUsage::Unknown, false) | (CallUsage::None, true) => None,
            (CallUsage::None, false) => Some((1.0, reserved)),
            // The lease's end gave the whole reservation back already.
            (CallUsage::Reported { .. }, true) => Some((-1.0, -used)),
            (CallUsage::Unknown, true) => Some((-1.0, -reserved)),
        };
        if let Some((requests, tokens)) = correction
            && !reservation.keys.is_empty()
        {
            let mut locked = buckets::lock(&mut tx, &reservation.keys).await?;
            if !locked.is_empty() {
                let now: chrono::DateTime<chrono::Utc> =
                    sqlx::query_scalar("SELECT clock_timestamp()")
                        .fetch_one(&mut *tx)
                        .await?;
                let now = Timestamp::from_micros(now.timestamp_micros());
                buckets::adjust_all(
                    &mut locked,
                    &reservation.keys,
                    None,
                    |unit| match unit {
                        RateUnit::Requests => requests,
                        RateUnit::Tokens => tokens,
                    },
                    now,
                );
                buckets::store(&mut tx, &locked).await?;
            }
        }
        if calls > 0 {
            sqlx::query(
                "UPDATE jobs SET prompt_tokens = prompt_tokens + $2, \
                     completion_tokens = completion_tokens + $3, llm_calls = llm_calls + 1, \
                     updated_at = now() \
                 WHERE id = $1",
            )
            .bind(reservation.job_id.as_uuid())
            .bind(i64::try_from(prompt).unwrap_or(i64::MAX))
            .bind(i64::try_from(completion).unwrap_or(i64::MAX))
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }
}

/// Retry only errors for which Postgres guarantees rollback. A transport
/// failure during COMMIT is ambiguous and must not double-charge usage.
fn definitely_aborted(error: &QueueError) -> bool {
    matches!(error,
        QueueError::Store(orrery_meta::MetaError::Database(sqlx::Error::Database(db))
            | orrery_meta::MetaError::Unavailable(sqlx::Error::Database(db)))
            if matches!(db.code().as_deref(), Some("40P01" | "40001")))
}
