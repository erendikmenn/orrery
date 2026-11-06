//! Enqueueing: idempotent per workspace and idempotency key, in one
//! statement per call (rule ticks enqueue hundreds of jobs at once), with
//! the jobs' fairness groups and rate-limit buckets created or
//! reconfigured in the same transaction.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use chrono::{DateTime, Utc};
use orrery_core::ids::{JobId, WorkspaceScope};
use orrery_core::job::RateLimit;
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::error::QueueError;
use crate::model::{Enqueued, NewJob};
use crate::{JobQueue, buckets};

/// The most jobs one call enqueues.
pub const MAX_ENQUEUE: usize = 10_000;

impl JobQueue {
    /// Enqueues `jobs` for the workspace of `scope`, in one transaction.
    /// A job whose idempotency key the workspace has already used is not
    /// enqueued again: its existing id comes back with `created: false`.
    pub async fn enqueue(
        &self,
        scope: &WorkspaceScope,
        jobs: &[NewJob],
    ) -> Result<Vec<Enqueued>, QueueError> {
        let mut tx = self.pool().begin().await?;
        let enqueued = enqueue_with(&mut tx, scope, jobs).await?;
        tx.commit().await?;
        Ok(enqueued)
    }
}

/// The jobs to insert, as one array per column (`unnest`).
struct Columns {
    ids: Vec<Uuid>,
    kinds: Vec<String>,
    payloads: Vec<Value>,
    grants: Vec<Value>,
    priorities: Vec<i16>,
    fairness: Vec<String>,
    limit_keys: Vec<Value>,
    units: Vec<i32>,
    attempts: Vec<i32>,
    run_after: Vec<Option<DateTime<Utc>>>,
    keys: Vec<String>,
    rules: Vec<Option<Uuid>>,
    experiments: Vec<Option<Uuid>>,
    runner_owned: Vec<bool>,
}

impl Columns {
    fn of(jobs: &[NewJob], default_group: &str) -> Result<Self, QueueError> {
        let mut columns = Self {
            ids: Vec::with_capacity(jobs.len()),
            kinds: Vec::with_capacity(jobs.len()),
            payloads: Vec::with_capacity(jobs.len()),
            grants: Vec::with_capacity(jobs.len()),
            priorities: Vec::with_capacity(jobs.len()),
            fairness: Vec::with_capacity(jobs.len()),
            limit_keys: Vec::with_capacity(jobs.len()),
            units: Vec::with_capacity(jobs.len()),
            attempts: Vec::with_capacity(jobs.len()),
            run_after: Vec::with_capacity(jobs.len()),
            keys: Vec::with_capacity(jobs.len()),
            rules: Vec::with_capacity(jobs.len()),
            experiments: Vec::with_capacity(jobs.len()),
            runner_owned: Vec::with_capacity(jobs.len()),
        };
        for job in jobs {
            columns.ids.push(JobId::new_v7().as_uuid());
            columns.kinds.push(job.kind.as_str().to_owned());
            columns.payloads.push(Value::Object(job.payload.clone()));
            columns.grants.push(
                serde_json::to_value(&job.grants).map_err(|_| QueueError::Corrupt("grants"))?,
            );
            columns.priorities.push(job.priority.as_i16());
            columns.fairness.push(
                job.fairness_key
                    .clone()
                    .unwrap_or_else(|| default_group.to_owned()),
            );
            let keys: Vec<&str> = job.rate_limits.iter().map(|l| l.key.as_str()).collect();
            columns.limit_keys.push(Value::from(keys));
            columns
                .units
                .push(i32::try_from(job.estimated_units).unwrap_or(i32::MAX));
            columns
                .attempts
                .push(i32::try_from(job.max_attempts).unwrap_or(i32::MAX));
            columns
                .run_after
                .push(job.run_after.map(orrery_core::time::Timestamp::to_datetime));
            columns.keys.push(job.idempotency_key.clone());
            columns.runner_owned.push(job.runner_owned);
            columns.rules.push(job.rule_id.map(|id| id.as_uuid()));
            columns
                .experiments
                .push(job.experiment_id.map(|id| id.as_uuid()));
        }
        Ok(columns)
    }
}

/// Enqueues `jobs` within the caller's transaction (so a rule tick can
/// advance its watermark atomically with the jobs it enqueues). Waiting
/// leases are woken when the transaction commits (the jobs' trigger
/// notifies).
pub async fn enqueue_with(
    conn: &mut PgConnection,
    scope: &WorkspaceScope,
    jobs: &[NewJob],
) -> Result<Vec<Enqueued>, QueueError> {
    if jobs.is_empty() {
        return Ok(Vec::new());
    }
    if jobs.len() > MAX_ENQUEUE {
        return Err(orrery_core::error::ValidationError::new(
            "jobs",
            format!("at most {MAX_ENQUEUE} per call"),
        )
        .into());
    }
    for job in jobs {
        job.validate()?;
    }
    let workspace = scope.workspace_id().as_uuid();
    let default_group = workspace.to_string();

    // Groups first, in key order: the jobs' foreign key needs them.
    let groups: BTreeSet<String> = jobs
        .iter()
        .map(|job| {
            job.fairness_key
                .clone()
                .unwrap_or_else(|| default_group.clone())
        })
        .collect();
    let groups: Vec<String> = groups.into_iter().collect();
    sqlx::query(
        "INSERT INTO job_groups (fairness_key, workspace_id) \
         SELECT g, $2 FROM unnest($1::text[]) AS g ORDER BY g \
         ON CONFLICT (fairness_key) DO NOTHING",
    )
    .bind(&groups)
    .bind(workspace)
    .execute(&mut *conn)
    .await?;

    // Buckets, with the latest limits of their credentials.
    let limits: BTreeMap<String, RateLimit> = jobs
        .iter()
        .flat_map(|job| job.rate_limits.iter())
        .map(|limit| (limit.key.clone(), limit.clone()))
        .collect();
    buckets::configure(conn, workspace, &limits).await?;

    let columns = Columns::of(jobs, &default_group)?;
    let inserted: Vec<(Uuid, String)> = sqlx::query_as(
        "INSERT INTO jobs (id, workspace_id, kind, payload, grants, priority, fairness_key, \
             rate_limit_keys, estimated_units, max_attempts, run_after, idempotency_key, \
             rule_id, experiment_id, runner_owned) \
         SELECT u.id, $1, u.kind, u.payload, u.grants, u.priority, u.fairness, \
             ARRAY(SELECT jsonb_array_elements_text(u.limits)), u.units, u.attempts, \
             coalesce(u.run_after, now()), u.key, u.rule, u.experiment, u.runner_owned \
         FROM unnest($2::uuid[], $3::text[], $4::jsonb[], $5::jsonb[], $6::int2[], $7::text[], \
                     $8::jsonb[], $9::int4[], $10::int4[], $11::timestamptz[], $12::text[], \
                     $13::uuid[], $14::uuid[], $15::bool[]) \
              AS u(id, kind, payload, grants, priority, fairness, limits, units, attempts, \
                   run_after, key, rule, experiment, runner_owned) ORDER BY key \
         ON CONFLICT (workspace_id, idempotency_key) DO NOTHING \
         RETURNING id, idempotency_key",
    )
    .bind(workspace)
    .bind(&columns.ids)
    .bind(&columns.kinds)
    .bind(&columns.payloads)
    .bind(&columns.grants)
    .bind(&columns.priorities)
    .bind(&columns.fairness)
    .bind(&columns.limit_keys)
    .bind(&columns.units)
    .bind(&columns.attempts)
    .bind(&columns.run_after)
    .bind(&columns.keys)
    .bind(&columns.rules)
    .bind(&columns.experiments)
    .bind(&columns.runner_owned)
    .fetch_all(&mut *conn)
    .await?;

    resolve(conn, workspace, columns.keys, inserted).await
}

/// The outcome of each job of an insert, in order: the inserted ones, and
/// the existing jobs of the keys that were taken.
async fn resolve(
    conn: &mut PgConnection,
    workspace: Uuid,
    keys: Vec<String>,
    inserted: Vec<(Uuid, String)>,
) -> Result<Vec<Enqueued>, QueueError> {
    let mut by_key: HashMap<String, (Uuid, bool)> = inserted
        .into_iter()
        .map(|(id, key)| (key, (id, true)))
        .collect();
    let existing: Vec<String> = keys
        .iter()
        .filter(|key| !by_key.contains_key(*key))
        .cloned()
        .collect();
    if !existing.is_empty() {
        let found: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT job_id, idempotency_key FROM job_receipts \
             WHERE workspace_id = $1 AND idempotency_key = ANY($2)",
        )
        .bind(workspace)
        .bind(&existing)
        .fetch_all(&mut *conn)
        .await?;
        for (id, key) in found {
            by_key.entry(key).or_insert((id, false));
        }
    }
    keys.iter()
        .map(|key| {
            by_key
                .get(key)
                .map(|(id, created)| Enqueued {
                    id: JobId::from_uuid(*id),
                    created: *created,
                })
                .ok_or(QueueError::Corrupt("an enqueued job is missing"))
        })
        .collect()
}
