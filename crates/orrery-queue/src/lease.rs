//! Leasing (`docs/architecture.md` section 9; the statements of migration
//! 0004's header, plus rate limits and job keys).
//!
//! One lease is one transaction that locks only job rows (`SKIP LOCKED`),
//! so concurrent leases of one busy workspace proceed in parallel:
//!
//! 1. read, without locking, the fairness groups with eligible work of the
//!    requested kinds, least recently served first;
//! 2. from each, lock up to the remaining jobs in priority class and age
//!    order and take one call's worth from each job's rate-limit buckets
//!    (locked in key order; once the lease holds buckets, further ones
//!    only without waiting): a job whose bucket lacks room is deferred to
//!    the refill time, with the group's other queued jobs on the same
//!    buckets (up to [`SIBLINGS`]), and a job whose bucket another lease
//!    holds is left for later; fall through to the next group while fewer
//!    jobs are taken, so a throttled group never holds up the others;
//! 3. mark the jobs taken leased with a fresh job key each, and move the
//!    groups used or throttled to the back of the round-robin, skipping a
//!    group row another lease is updating.
//!
//! A lease that finds nothing waits (up to the request's wait) for a
//! notification, the earliest deferred job, or the polling fallback.

use std::collections::{BTreeSet, HashMap, HashSet};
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

pub(crate) const LEASE_GROUPS: &str = "SELECT g.fairness_key FROM job_groups g \
     WHERE EXISTS (SELECT 1 FROM jobs j WHERE j.fairness_key = g.fairness_key \
                   AND j.status = 'queued' AND j.run_after <= now() AND j.kind = ANY($1)) \
     ORDER BY g.last_leased_at, g.fairness_key \
     LIMIT $2";

pub(crate) const LEASE_JOBS: &str = "SELECT id, fairness_key, rate_limit_keys, estimated_units, attempts \
     FROM jobs \
     WHERE status = 'queued' AND run_after <= now() AND fairness_key = $1 AND kind = ANY($2) \
     ORDER BY priority, run_after, id \
     LIMIT $3 \
     FOR UPDATE SKIP LOCKED";

const MARK_LEASED: &str = concat!(
    "UPDATE jobs j SET status = 'leased', locked_by = $2, \
         locked_until = now() + make_interval(secs => $3), attempts = j.attempts + 1, \
         lease_key_sha256 = u.hash, lease_reserved = u.reserved, updated_at = now(), \
         first_leased_at = coalesce(j.first_leased_at, now()), renewed_at = now(), \
         lease_call_open = false \
     FROM unnest($1::uuid[], $4::bytea[], $5::bool[]) AS u(id, hash, reserved) \
     WHERE j.id = u.id RETURNING ",
    "j.id, j.workspace_id, j.kind, j.payload, j.status, j.priority, j.attempts, \
     j.max_attempts, j.run_after, j.locked_until, j.idempotency_key, j.last_error, j.result, \
     j.prompt_tokens, j.completion_tokens, j.llm_calls, j.rule_id, j.experiment_id, j.runner_owned, \
     j.created_at, j.updated_at, j.finished_at, j.first_leased_at, j.requeues"
);

/// The most queued jobs of a group one deferral moves along with the job
/// whose bucket lacks room: they draw from the same buckets, so they
/// require the same token estimate and could not be leased before it either.
pub(crate) const SIBLINGS: i64 = 500;

const DEFER: &str = "UPDATE jobs SET run_after = $3, updated_at = now() \
     WHERE id IN (SELECT id FROM jobs \
                  WHERE fairness_key = $1 AND rate_limit_keys = $2 AND estimated_units = $5 \
                    AND status = 'queued' AND run_after < $3 \
                  ORDER BY priority, run_after, id LIMIT $4 FOR UPDATE SKIP LOCKED)";

const BUMP_GROUPS: &str = "UPDATE job_groups SET last_leased_at = clock_timestamp() \
     WHERE fairness_key IN (SELECT fairness_key FROM job_groups \
                            WHERE fairness_key = ANY($1) ORDER BY fairness_key \
                            FOR UPDATE SKIP LOCKED)";

/// What [`reserve`] decided for a group's locked jobs.
#[derive(Default)]
struct Reserved {
    /// The jobs taken, and whether each holds a reservation.
    took: HashMap<Uuid, bool>,
    /// Whether some were deferred or left for later.
    throttled: bool,
    /// Whether the transaction locked buckets.
    locked_buckets: bool,
}

/// Takes one call's worth from each locked job's rate-limit buckets, in
/// lease order (waiting for the buckets only when `may_wait`), defers the
/// jobs whose buckets lack room (and their group's queued jobs on the
/// same buckets) to the refill time, and leaves the jobs whose buckets
/// another transaction holds.
async fn reserve(
    tx: &mut sqlx::PgConnection,
    locked: &[Candidate],
    may_wait: bool,
) -> Result<Reserved, QueueError> {
    let keys: Vec<String> = locked
        .iter()
        .flat_map(|job| job.rate_limit_keys.iter().cloned())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let (mut buckets, busy): (Buckets, BTreeSet<String>) = if may_wait {
        (buckets::lock(tx, &keys).await?, BTreeSet::new())
    } else {
        buckets::try_lock(tx, &keys).await?
    };
    let mut reserved = Reserved {
        locked_buckets: !buckets.is_empty(),
        ..Reserved::default()
    };
    if buckets.is_empty() && busy.is_empty() {
        reserved.took = locked.iter().map(|job| (job.id, false)).collect();
        return Ok(reserved);
    }
    let now: DateTime<Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(&mut *tx)
        .await?;
    let now = Timestamp::from_micros(now.timestamp_micros());
    let mut deferred: Vec<(&Candidate, DateTime<Utc>)> = Vec::new();
    for job in locked {
        if job.rate_limit_keys.iter().any(|key| busy.contains(key)) {
            reserved.throttled = true;
            continue;
        }
        let units = u32::try_from(job.estimated_units).unwrap_or(0);
        match buckets::take_all(&mut buckets, &job.rate_limit_keys, units, now) {
            Ok(took) => {
                reserved.took.insert(job.id, took);
            }
            Err(wait) => deferred.push((job, now.saturating_add(wait).to_datetime())),
        }
    }
    buckets::store(tx, &buckets).await?;
    let mut done: HashSet<(&[String], i32)> = HashSet::new();
    for (job, until) in deferred {
        reserved.throttled = true;
        if !done.insert((job.rate_limit_keys.as_slice(), job.estimated_units)) {
            continue;
        }
        let moved = sqlx::query(DEFER)
            .bind(&job.fairness_key)
            .bind(&job.rate_limit_keys)
            .bind(until)
            .bind(SIBLINGS)
            .bind(job.estimated_units)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        metrics().queue_rate_limited.inc_by(moved);
    }
    Ok(reserved)
}

/// The jobs one lease takes.
#[derive(Default)]
struct Taken {
    jobs: Vec<Candidate>,
    reserved: HashMap<Uuid, bool>,
    /// The groups served or throttled (to the back of the round-robin).
    groups: BTreeSet<String>,
}

/// Locks and reserves jobs from `groups` in order until `wanted` are
/// taken.
async fn take(
    tx: &mut sqlx::PgConnection,
    groups: &[String],
    kinds: &[String],
    wanted: usize,
) -> Result<Taken, QueueError> {
    let mut taken = Taken::default();
    let mut holds_buckets = false;
    for group in groups {
        if taken.jobs.len() >= wanted {
            break;
        }
        let rows: Vec<Candidate> = sqlx::query_as(LEASE_JOBS)
            .bind(group)
            .bind(kinds)
            .bind(i64::try_from(wanted - taken.jobs.len()).unwrap_or(1))
            .fetch_all(&mut *tx)
            .await?;
        if rows.is_empty() {
            continue;
        }
        let reserved = reserve(tx, &rows, !holds_buckets).await?;
        holds_buckets |= reserved.locked_buckets;
        if reserved.throttled || !reserved.took.is_empty() {
            taken.groups.insert(group.clone());
        }
        for job in rows {
            if let Some(took) = reserved.took.get(&job.id) {
                taken.reserved.insert(job.id, *took);
                taken.jobs.push(job);
            }
        }
    }
    Ok(taken)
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
        let Taken {
            jobs: leasing,
            reserved,
            groups: used,
        } = take(&mut tx, &groups, kinds, wanted).await?;
        let used: Vec<String> = used.into_iter().collect();
        if leasing.is_empty() {
            if used.is_empty() {
                tx.rollback().await?;
            } else {
                // Throttled groups go to the back all the same.
                sqlx::query(BUMP_GROUPS)
                    .bind(&used)
                    .execute(&mut *tx)
                    .await?;
                tx.commit().await?;
            }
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
        sqlx::query(BUMP_GROUPS)
            .bind(&used)
            .execute(&mut *tx)
            .await?;
        orrery_core::failpoint::crash(orrery_core::failpoint::QUEUE_LEASE_LOCKED_BEFORE_COMMIT);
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
