//! Rate-limit buckets (`rate_limit_buckets`): reading them locked, taking
//! from them and giving back, inside the caller's transaction.
//!
//! Bucket rows are locked in key order (`ORDER BY key FOR UPDATE`), so
//! transactions that touch overlapping sets never deadlock; they serialize
//! the leases and calls of one provider key, which is the price of exact
//! limits (`docs/architecture.md` section 9). A transaction that already
//! holds buckets locks more only without waiting ([`try_lock`]), so the
//! order cannot be broken. A key without a bucket row has no limit.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use orrery_core::job::{RateLimit, RateUnit, TokenBucket};
use orrery_core::time::Timestamp;
use sqlx::PgConnection;

use crate::error::QueueError;

/// A locked bucket.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Locked {
    pub unit: RateUnit,
    pub bucket: TokenBucket,
    pub changed: bool,
}

/// The locked buckets of a transaction, by key.
pub(crate) type Buckets = BTreeMap<String, Locked>;

#[derive(sqlx::FromRow)]
struct BucketRow {
    key: String,
    unit: String,
    capacity: f64,
    refill_per_second: f64,
    tokens: f64,
    updated_at: DateTime<Utc>,
}

/// Locks the buckets of `keys` (those that exist) in key order.
pub(crate) async fn lock(conn: &mut PgConnection, keys: &[String]) -> Result<Buckets, QueueError> {
    if keys.is_empty() {
        return Ok(Buckets::new());
    }
    let rows: Vec<BucketRow> = sqlx::query_as(
        "SELECT key, unit, capacity, refill_per_second, tokens, updated_at \
         FROM rate_limit_buckets WHERE key = ANY($1) ORDER BY key FOR UPDATE",
    )
    .bind(keys)
    .fetch_all(&mut *conn)
    .await?;
    parse(rows)
}

/// Locks the buckets of `keys` that no other transaction holds, without
/// waiting, and names the keys whose buckets another transaction holds
/// (what draws from them cannot be checked now).
pub(crate) async fn try_lock(
    conn: &mut PgConnection,
    keys: &[String],
) -> Result<(Buckets, BTreeSet<String>), QueueError> {
    if keys.is_empty() {
        return Ok((Buckets::new(), BTreeSet::new()));
    }
    let rows: Vec<BucketRow> = sqlx::query_as(
        "SELECT key, unit, capacity, refill_per_second, tokens, updated_at \
         FROM rate_limit_buckets WHERE key = ANY($1) ORDER BY key FOR UPDATE SKIP LOCKED",
    )
    .bind(keys)
    .fetch_all(&mut *conn)
    .await?;
    let existing: Vec<String> =
        sqlx::query_scalar("SELECT key FROM rate_limit_buckets WHERE key = ANY($1)")
            .bind(keys)
            .fetch_all(&mut *conn)
            .await?;
    let buckets = parse(rows)?;
    let busy = existing
        .into_iter()
        .filter(|key| !buckets.contains_key(key))
        .collect();
    Ok((buckets, busy))
}

fn parse(rows: Vec<BucketRow>) -> Result<Buckets, QueueError> {
    rows.into_iter()
        .map(|row| {
            let unit = RateUnit::parse(&row.unit).ok_or(QueueError::Corrupt("a bucket unit"))?;
            Ok((
                row.key,
                Locked {
                    unit,
                    bucket: TokenBucket {
                        capacity: row.capacity,
                        refill_per_second: row.refill_per_second,
                        tokens: row.tokens,
                        updated_at: Timestamp::from_micros(row.updated_at.timestamp_micros()),
                    },
                    changed: false,
                },
            ))
        })
        .collect()
}

/// What a call takes from a bucket of `unit`: one request, or the job's
/// estimated tokens.
pub(crate) fn amount(unit: RateUnit, estimated_units: u32) -> f64 {
    match unit {
        RateUnit::Requests => 1.0,
        RateUnit::Tokens => f64::from(estimated_units),
    }
}

/// Takes one call's worth from every bucket of `keys` at `now`, or none
/// of them: `Err` with the longest wait when one lacks room. `Ok(true)`
/// when a bucket was taken from (there is a reservation to give back).
pub(crate) fn take_all(
    buckets: &mut Buckets,
    keys: &[String],
    estimated_units: u32,
    now: Timestamp,
) -> Result<bool, std::time::Duration> {
    let mut trial: Vec<(&String, Locked)> = Vec::new();
    let mut wait = None;
    for key in keys {
        let Some(locked) = buckets.get(key) else {
            continue;
        };
        let mut next = *locked;
        match next.bucket.take(amount(next.unit, estimated_units), now) {
            Ok(()) => {
                next.changed = true;
                trial.push((key, next));
            }
            Err(until) => wait = Some(wait.map_or(until, |w: std::time::Duration| w.max(until))),
        }
    }
    if let Some(wait) = wait {
        return Err(wait);
    }
    let took = !trial.is_empty();
    let updates: Vec<(String, Locked)> = trial
        .into_iter()
        .map(|(key, locked)| (key.clone(), locked))
        .collect();
    for (key, locked) in updates {
        buckets.insert(key, locked);
    }
    Ok(took)
}

/// Adds `amount(unit)` scaled by `factor` to every bucket of `keys` of
/// `unit` (or of every unit when `None`): a refund when positive.
pub(crate) fn adjust_all(
    buckets: &mut Buckets,
    keys: &[String],
    only: Option<RateUnit>,
    amount_of: impl Fn(RateUnit) -> f64,
    now: Timestamp,
) {
    for key in keys {
        if let Some(locked) = buckets.get_mut(key)
            && only.is_none_or(|unit| unit == locked.unit)
        {
            locked.bucket.adjust(amount_of(locked.unit), now);
            locked.changed = true;
        }
    }
}

/// Writes the changed buckets back.
pub(crate) async fn store(conn: &mut PgConnection, buckets: &Buckets) -> Result<(), QueueError> {
    let changed: Vec<(&String, &Locked)> = buckets.iter().filter(|(_, b)| b.changed).collect();
    if changed.is_empty() {
        return Ok(());
    }
    let keys: Vec<String> = changed.iter().map(|(key, _)| (*key).clone()).collect();
    let tokens: Vec<f64> = changed.iter().map(|(_, b)| b.bucket.tokens).collect();
    let at: Vec<DateTime<Utc>> = changed
        .iter()
        .map(|(_, b)| b.bucket.updated_at.to_datetime())
        .collect();
    sqlx::query(
        "UPDATE rate_limit_buckets b SET tokens = u.tokens, updated_at = u.updated_at \
         FROM unnest($1::text[], $2::float8[], $3::timestamptz[]) AS u(key, tokens, updated_at) \
         WHERE b.key = u.key",
    )
    .bind(&keys)
    .bind(&tokens)
    .bind(&at)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Creates or reconfigures the buckets of `limits` (of a workspace), in
/// key order. A bucket's capacity and refill follow the latest limit; its
/// level is kept, capped at a smaller capacity.
pub(crate) async fn configure(
    conn: &mut PgConnection,
    workspace_id: uuid::Uuid,
    limits: &BTreeMap<String, RateLimit>,
) -> Result<(), QueueError> {
    if limits.is_empty() {
        return Ok(());
    }
    let keys: Vec<String> = limits.keys().cloned().collect();
    let units: Vec<String> = limits
        .values()
        .map(|l| l.unit.as_str().to_owned())
        .collect();
    let capacities: Vec<f64> = limits.values().map(RateLimit::capacity).collect();
    let refills: Vec<f64> = limits.values().map(RateLimit::refill_per_second).collect();
    sqlx::query(
        "INSERT INTO rate_limit_buckets (key, workspace_id, unit, capacity, refill_per_second, tokens) \
         SELECT u.key, $1, u.unit, u.capacity, u.refill, u.capacity \
         FROM unnest($2::text[], $3::text[], $4::float8[], $5::float8[]) \
              AS u(key, unit, capacity, refill) \
         ORDER BY u.key \
         ON CONFLICT (key) DO UPDATE SET \
             unit = EXCLUDED.unit, capacity = EXCLUDED.capacity, \
             refill_per_second = EXCLUDED.refill_per_second, \
             tokens = least(rate_limit_buckets.tokens, EXCLUDED.capacity) \
         WHERE (rate_limit_buckets.unit, rate_limit_buckets.capacity, \
                rate_limit_buckets.refill_per_second) \
               IS DISTINCT FROM (EXCLUDED.unit, EXCLUDED.capacity, EXCLUDED.refill_per_second)",
    )
    .bind(workspace_id)
    .bind(&keys)
    .bind(&units)
    .bind(&capacities)
    .bind(&refills)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bucket(unit: RateUnit, capacity: f64, tokens: f64) -> Locked {
        Locked {
            unit,
            bucket: TokenBucket {
                capacity,
                refill_per_second: capacity / 60.0,
                tokens,
                updated_at: Timestamp::from_micros(0),
            },
            changed: false,
        }
    }

    #[test]
    fn a_call_takes_from_every_bucket_or_from_none() {
        let now = Timestamp::from_micros(0);
        let keys = vec!["r".to_owned(), "t".to_owned(), "none".to_owned()];
        let mut buckets = Buckets::new();
        buckets.insert("r".to_owned(), bucket(RateUnit::Requests, 60.0, 2.0));
        buckets.insert("t".to_owned(), bucket(RateUnit::Tokens, 6_000.0, 150.0));
        assert_eq!(take_all(&mut buckets, &keys, 100, now), Ok(true));
        assert!((buckets["r"].bucket.tokens - 1.0).abs() < 1e-9);
        assert!((buckets["t"].bucket.tokens - 50.0).abs() < 1e-9);
        // Tokens are short now: nothing is taken, and the wait is the
        // token bucket's (50 more at 100 per second).
        let wait = take_all(&mut buckets, &keys, 100, now).unwrap_err();
        assert_eq!(wait, std::time::Duration::from_millis(500));
        assert!((buckets["r"].bucket.tokens - 1.0).abs() < 1e-9);
        // A refund of tokens only.
        adjust_all(
            &mut buckets,
            &keys,
            Some(RateUnit::Tokens),
            |unit| amount(unit, 100),
            now,
        );
        assert!((buckets["t"].bucket.tokens - 150.0).abs() < 1e-9);
        assert!((buckets["r"].bucket.tokens - 1.0).abs() < 1e-9);
        // Keys without a bucket have no limit.
        let mut unlimited = Buckets::new();
        assert_eq!(take_all(&mut unlimited, &keys, 100, now), Ok(false));
    }
}
