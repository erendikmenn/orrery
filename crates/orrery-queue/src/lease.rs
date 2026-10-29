//! Leasing (`docs/architecture.md` section 9; the statements of migration
//! 0004's header, plus rate limits and job keys).
//!
//! One lease is one transaction that locks only job rows (`SKIP LOCKED`),
//! so concurrent leases of one busy workspace proceed in parallel:
//!
//! 1. read, without locking, the fairness groups with eligible work of the
//!    requested kinds, least recently served first;
//! 2. from each, lock up to the remaining jobs in priority class and age
//!    order, falling through to the next group while fewer are locked;
//! 3. take one call's worth from each job's rate-limit buckets (locked in
//!    key order); a job whose bucket lacks room is deferred to the refill
//!    time and not leased;
//! 4. mark the rest leased with a fresh job key each, and move the groups
//!    used to the back of the round-robin, skipping a group row another
//!    lease is updating.
//!
//! A lease that finds nothing waits (up to the request's wait) for a
//! notification, the earliest deferred job, or the polling fallback.

use std::collections::{BTreeSet, HashMap};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use orrery_core::ids::JobId;
use orrery_core::job::JobKey;
use orrery_core::metrics::{KindLabels, metrics};
use orrery_core::time::Timestamp;
use uuid::Uuid;

use crate::JobQueue;
use crate::buckets::{self, Buckets};
use crate::error::QueueError;
use crate::model::{Job, JobRow, LeaseRequest, LeasedJob};

/// A locked candidate job.
#[derive(sqlx::FromRow)]
struct Candidate {
    id: Uuid,
    fairness_key: String,
    rate_limit_keys: Vec<String>,
    estimated_units: i32,
    attempts: i32,
}

const LEASE_GROUPS: &str = "SELECT g.fairness_key FROM job_groups g \
     WHERE EXISTS (SELECT 1 FROM jobs j WHERE j.fairness_key = g.fairness_key \
                   AND j.status = 'queued' AND j.run_after <= now() AND j.kind = ANY($1)) \
     ORDER BY g.last_leased_at, g.fairness_key \
     LIMIT $2";

const LEASE_JOBS: &str = "SELECT id, fairness_key, rate_limit_keys, estimated_units, attempts \
     FROM jobs \
     WHERE status = 'queued' AND run_after <= now() AND fairness_key = $1 AND kind = ANY($2) \
     ORDER BY priority, run_after, id \
     LIMIT $3 \
     FOR UPDATE SKIP LOCKED";

const MARK_LEASED: &str = concat!(
    "UPDATE jobs j SET status = 'leased', locked_by = $2, \
         locked_until = now() + make_interval(secs => $3), attempts = j.attempts + 1, \
         lease_key_sha256 = u.hash, lease_reserved = u.reserved, updated_at = now() \
     FROM unnest($1::uuid[], $4::bytea[], $5::bool[]) AS u(id, hash, reserved) \
     WHERE j.id = u.id RETURNING ",
    "j.id, j.workspace_id, j.kind, j.payload, j.status, j.priority, j.attempts, \
     j.max_attempts, j.run_after, j.locked_until, j.idempotency_key, j.last_error, j.result, \
     j.prompt_tokens, j.completion_tokens, j.llm_calls, j.rule_id, j.experiment_id, \
     j.created_at, j.updated_at, j.finished_at"
);

const BUMP_GROUPS: &str = "UPDATE job_groups SET last_leased_at = clock_timestamp() \
     WHERE fairness_key IN (SELECT fairness_key FROM job_groups \
                            WHERE fairness_key = ANY($1) ORDER BY fairness_key \
                            FOR UPDATE SKIP LOCKED)";

/// Takes one call's worth from each locked job's rate-limit buckets, in
/// lease order, and defers the jobs whose buckets lack room to their
/// refill time. Returns whether each taken job holds a reservation, and
/// the deferred jobs.
async fn reserve(
    tx: &mut sqlx::PgConnection,
    locked: &[Candidate],
) -> Result<(HashMap<Uuid, bool>, Vec<(Uuid, DateTime<Utc>)>), QueueError> {
    let keys: Vec<String> = locked
        .iter()
        .flat_map(|job| job.rate_limit_keys.iter().cloned())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut buckets: Buckets = buckets::lock(tx, &keys).await?;
    let mut reserved = HashMap::new();
    let mut deferred: Vec<(Uuid, DateTime<Utc>)> = Vec::new();
    if buckets.is_empty() {
        return Ok((reserved, deferred));
    }
    let now: DateTime<Utc> = sqlx::query_scalar("SELECT now()")
        .fetch_one(&mut *tx)
        .await?;
    let now = Timestamp::from_micros(now.timestamp_micros());
    for job in locked {
        let units = u32::try_from(job.estimated_units).unwrap_or(0);
        match buckets::take_all(&mut buckets, &job.rate_limit_keys, units, now) {
            Ok(took) => {
                reserved.insert(job.id, took);
            }
            Err(wait) => deferred.push((job.id, now.saturating_add(wait).to_datetime())),
        }
    }
    buckets::store(tx, &buckets).await?;
    if !deferred.is_empty() {
        let (ids, until): (Vec<Uuid>, Vec<DateTime<Utc>>) = deferred.iter().copied().unzip();
        sqlx::query(
            "UPDATE jobs j SET run_after = d.run_after, updated_at = now() \
             FROM unnest($1::uuid[], $2::timestamptz[]) AS d(id, run_after) \
             WHERE j.id = d.id",
        )
        .bind(&ids)
        .bind(&until)
        .execute(&mut *tx)
        .await?;
        metrics()
            .queue_rate_limited
            .inc_by(u64::try_from(deferred.len()).unwrap_or(u64::MAX));
    }
    Ok((reserved, deferred))
}

impl JobQueue {
    /// Leases up to `request.max_jobs` eligible jobs of `request.kinds`,
    /// waiting up to `request.wait` for some; an empty list when none
    /// became eligible in time (or the queue is closed).
    pub async fn lease(&self, request: &LeaseRequest) -> Result<Vec<LeasedJob>, QueueError> {
        request.validate()?;
        let kinds: Vec<String> = request
            .kinds
            .iter()
            .map(|kind| kind.as_str().to_owned())
            .collect();
        let deadline = Instant::now() + request.wait;
        loop {
            // Registered before looking, so a notification that arrives
            // while this lease looks is not missed.
            let notified = self.inner.wake.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.is_closed() {
                return Ok(Vec::new());
            }
            let started = Instant::now();
            let leased = self.lease_once(request, &kinds).await;
            metrics()
                .queue_lease_duration
                .observe(started.elapsed().as_secs_f64());
            let leased = leased?;
            let now = Instant::now();
            if !leased.is_empty() || now >= deadline {
                if leased.is_empty() {
                    metrics().queue_empty_leases.inc();
                }
                for job in &leased {
                    metrics()
                        .queue_leased_jobs
                        .get_or_create(&KindLabels {
                            kind: job.job.kind.metric_label(),
                        })
                        .inc();
                }
                return Ok(leased);
            }
            let mut sleep = (deadline - now).min(self.inner.config.poll_interval);
            if let Some(next) = self.next_eligible(&kinds).await? {
                // Eligible jobs that another lease holds right now come
                // back as zero: look again shortly, not in a busy loop.
                sleep = sleep.min(next.max(Duration::from_millis(10)));
            }
            tokio::select! {
                () = &mut notified => {}
                () = tokio::time::sleep(sleep) => {}
            }
        }
    }

    /// How long until the earliest queued job of `kinds` that is not
    /// eligible yet becomes eligible.
    async fn next_eligible(&self, kinds: &[String]) -> Result<Option<Duration>, QueueError> {
        let seconds: Option<f64> = sqlx::query_scalar(
            "SELECT extract(epoch FROM min(run_after) - now())::float8 FROM jobs \
             WHERE status = 'queued' AND kind = ANY($1)",
        )
        .bind(kinds)
        .fetch_one(self.pool())
        .await?;
        Ok(seconds.map(|s| Duration::from_secs_f64(s.clamp(0.0, 3_600.0))))
    }

    /// One lease transaction, without waiting.
    async fn lease_once(
        &self,
        request: &LeaseRequest,
        kinds: &[String],
    ) -> Result<Vec<LeasedJob>, QueueError> {
        let mut tx = self.pool().begin().await?;
        let groups: Vec<String> = sqlx::query_scalar(LEASE_GROUPS)
            .bind(kinds)
            .bind(i64::from(self.inner.config.max_groups_per_lease))
            .fetch_all(&mut *tx)
            .await?;
        let wanted = usize::try_from(request.max_jobs).unwrap_or(1);
        let mut locked: Vec<Candidate> = Vec::new();
        for group in &groups {
            if locked.len() >= wanted {
                break;
            }
            let rows: Vec<Candidate> = sqlx::query_as(LEASE_JOBS)
                .bind(group)
                .bind(kinds)
                .bind(i64::try_from(wanted - locked.len()).unwrap_or(1))
                .fetch_all(&mut *tx)
                .await?;
            locked.extend(rows);
        }
        if locked.is_empty() {
            tx.rollback().await?;
            return Ok(Vec::new());
        }

        let (reserved, deferred) = reserve(&mut tx, &locked).await?;
        let leasing: Vec<&Candidate> = locked
            .iter()
            .filter(|job| !deferred.iter().any(|(id, _)| *id == job.id))
            .collect();
        if leasing.is_empty() {
            tx.commit().await?;
            return Ok(Vec::new());
        }

        // Keys, then the lease itself.
        let mut job_keys: HashMap<Uuid, JobKey> = HashMap::new();
        let mut ids = Vec::with_capacity(leasing.len());
        let mut hashes = Vec::with_capacity(leasing.len());
        let mut reservations = Vec::with_capacity(leasing.len());
        for job in &leasing {
            let attempt = u32::try_from(job.attempts).unwrap_or(0).saturating_add(1);
            let key = JobKey::generate(JobId::from_uuid(job.id), attempt)
                .map_err(|_| QueueError::RandomUnavailable)?;
            ids.push(job.id);
            hashes.push(key.secret_sha256().to_vec());
            reservations.push(reserved.get(&job.id).copied().unwrap_or(false));
            job_keys.insert(job.id, key);
        }
        let rows: Vec<JobRow> = sqlx::query_as(MARK_LEASED)
            .bind(&ids)
            .bind(request.holder.as_str())
            .bind(request.lease_for.as_secs_f64())
            .bind(&hashes)
            .bind(&reservations)
            .fetch_all(&mut *tx)
            .await?;
        let used: Vec<String> = leasing
            .iter()
            .map(|job| job.fairness_key.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        sqlx::query(BUMP_GROUPS)
            .bind(&used)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;

        // In lease order (priority and age within each group).
        let mut by_id: HashMap<Uuid, Job> = HashMap::new();
        for row in rows {
            let job = Job::try_from(row)?;
            by_id.insert(job.id.as_uuid(), job);
        }
        ids.iter()
            .map(|id| {
                let job = by_id
                    .remove(id)
                    .ok_or(QueueError::Corrupt("a leased job is missing"))?;
                let key = job_keys
                    .remove(id)
                    .ok_or(QueueError::Corrupt("a lease key is missing"))?;
                Ok(LeasedJob { job, key })
            })
            .collect()
    }
}
