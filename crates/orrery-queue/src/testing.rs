//! Test support (feature `testing`): statements that set up and inspect
//! queue state for the tests and benchmarks of this and other crates,
//! which must not issue the queue's SQL themselves. Failures panic: this
//! module is for tests only.

// Test support: failures panic, so a broken test setup stops the test.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use orrery_core::ids::JobId;
use uuid::Uuid;

use crate::JobQueue;

impl JobQueue {
    /// Seeds `n` terminal jobs of `workspace`, keys `<tag>-<i>`, finished
    /// between `days` days and an hour more ago (a third each succeeded,
    /// failed and cancelled, each with one call's usage), in the
    /// workspace's existing fairness group (enqueue one job first), through
    /// the receipt trigger, in statements of at most 500,000 rows.
    ///
    /// The admission trigger looks each key up in `jobs` with a plan it
    /// caches per session: planned over a table the statistics call empty,
    /// that lookup scans the table, and one large statement turns
    /// quadratic. Statements therefore grow tenfold from 1,000 rows, with
    /// the table analyzed after each.
    pub async fn seed_finished_jobs(&self, workspace: Uuid, tag: &str, n: u64, days: u32) {
        let group: String = sqlx::query_scalar(
            "SELECT fairness_key FROM job_groups WHERE workspace_id = $1 LIMIT 1",
        )
        .bind(workspace)
        .fetch_one(self.pool())
        .await
        .expect("the workspace's fairness group");
        let mut start = 0_u64;
        let mut chunk = 1_000_u64;
        while start < n {
            let end = (start + chunk).min(n);
            chunk = (chunk * 10).min(500_000);
            sqlx::query(
                "INSERT INTO jobs (workspace_id, kind, payload, status, priority, fairness_key, \
                     idempotency_key, attempts, created_at, updated_at, finished_at, \
                     first_leased_at, prompt_tokens, completion_tokens, llm_calls, result, \
                     last_error) \
                 SELECT $1, 'evaluate_run', jsonb_build_object('run', jsonb_build_object( \
                         'id', gen_random_uuid(), 'trace_id', gen_random_uuid(), \
                         'project_id', gen_random_uuid(), 'start_time', t.at), \
                     'evaluator', jsonb_build_object('id', gen_random_uuid(), 'revision', 1)), \
                     (ARRAY['succeeded', 'failed', 'cancelled'])[g % 3 + 1], 0, $2, $3 || '-' || g, \
                     1, t.at, t.at, t.at, t.at, 120, 30, 1, \
                     CASE WHEN g % 3 = 0 THEN '{\"feedback_ids\": []}'::jsonb END, \
                     CASE WHEN g % 3 = 1 THEN 'judge refused' END \
                 FROM generate_series($4::bigint, $5::bigint) AS g, \
                     LATERAL (SELECT now() - make_interval(days => $6, secs => g % 3600) AS at) AS t",
            )
            .bind(workspace)
            .bind(&group)
            .bind(tag)
            .bind(i64::try_from(start).expect("a row number"))
            .bind(i64::try_from(end - 1).expect("a row number"))
            .bind(i32::try_from(days).expect("days"))
            .execute(self.pool())
            .await
            .expect("seed finished jobs");
            sqlx::query("ANALYZE jobs")
                .execute(self.pool())
                .await
                .expect("analyze jobs");
            start = end;
        }
    }

    /// Seeds `n` compacted receipts of rule `rule` in `workspace`, as
    /// compaction leaves them, keys `<tag>-<i>`.
    pub async fn seed_compacted_receipts(&self, workspace: Uuid, rule: Uuid, tag: &str, n: u64) {
        let mut start = 0_u64;
        while start < n {
            let end = (start + 1_000_000).min(n);
            sqlx::query(
                "INSERT INTO job_receipts (workspace_id, idempotency_key, job_id, compacted, kind, \
                     status, priority, runner_owned, origin_rule_id, prompt_tokens, \
                     completion_tokens, llm_calls, created_at, finished_at) \
                 SELECT $1, $3 || '-' || g, gen_random_uuid(), true, 'evaluate_run', \
                     (ARRAY['succeeded', 'failed', 'cancelled'])[g % 3 + 1], (g % 3)::smallint, \
                     false, $2, 120, 30, 1, now() - interval '40 days', now() - interval '40 days' \
                 FROM generate_series($4::bigint, $5::bigint) AS g",
            )
            .bind(workspace)
            .bind(rule)
            .bind(tag)
            .bind(i64::try_from(start).expect("a row number"))
            .bind(i64::try_from(end - 1).expect("a row number"))
            .execute(self.pool())
            .await
            .expect("seed compacted receipts");
            start = end;
        }
    }

    /// The plans of the lease's group and job reads for `kinds` and
    /// `group`, costs and row estimates left out, so plans of two table
    /// sizes compare by shape.
    pub async fn explain_lease(&self, kinds: &[String], group: &str) -> (String, String) {
        let shape = |lines: Vec<String>| {
            lines
                .iter()
                .map(|line| line.split("  (cost=").next().unwrap_or_default().to_owned())
                .collect::<Vec<_>>()
                .join("\n")
        };
        let groups: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "EXPLAIN {}",
            crate::lease::LEASE_GROUPS
        )))
        .bind(kinds)
        .bind(16_i64)
        .fetch_all(self.pool())
        .await
        .expect("the lease groups plan");
        let jobs: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "EXPLAIN {}",
            crate::lease::LEASE_JOBS
        )))
        .bind(group)
        .bind(kinds)
        .bind(1_i64)
        .fetch_all(self.pool())
        .await
        .expect("the lease jobs plan");
        (shape(groups), shape(jobs))
    }

    /// Bytes of `table` with its indexes and toast, and its rows (after a
    /// `VACUUM ANALYZE` of it).
    pub async fn table_size(&self, table: &str) -> (i64, i64) {
        assert!(
            table.chars().all(|c| c.is_ascii_lowercase() || c == '_'),
            "a table name"
        );
        sqlx::query(sqlx::AssertSqlSafe(format!("VACUUM ANALYZE {table}")))
            .execute(self.pool())
            .await
            .expect("vacuum");
        sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT pg_total_relation_size('{table}'), count(*) FROM {table}"
        )))
        .fetch_one(self.pool())
        .await
        .expect("a table size")
    }

    /// The plans of the count statements of `rule` and of `experiment` in
    /// `workspace`, on a connection that may not scan a table or a bitmap:
    /// an index that covers a read shows as an index-only scan.
    pub async fn explain_stats_reads(
        &self,
        workspace: Uuid,
        rule: Uuid,
        experiment: Uuid,
    ) -> (String, String) {
        let mut conn = self.pool().acquire().await.expect("a connection");
        for setting in ["SET enable_seqscan = off", "SET enable_bitmapscan = off"] {
            sqlx::query(setting)
                .execute(&mut *conn)
                .await
                .expect("a plan setting");
        }
        let rule: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "EXPLAIN {}",
            crate::rules::RULE_COUNTS
        )))
        .bind(workspace)
        .bind(rule)
        .fetch_all(&mut *conn)
        .await
        .expect("the rule counts plan");
        let experiment: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "EXPLAIN {}",
            crate::experiments::EXPERIMENT_COUNTS
        )))
        .bind(workspace)
        .bind(vec![experiment])
        .fetch_all(&mut *conn)
        .await
        .expect("the experiment counts plan");
        // The settings must not reach the pool's next borrower.
        let _ = conn.close().await;
        (rule.join("\n"), experiment.join("\n"))
    }

    /// Ends the lease of `job` now, as if its holder had stopped
    /// heartbeating long ago (the reaper requeues it).
    pub async fn expire_lease(&self, job: JobId) {
        sqlx::query(
            "UPDATE jobs SET locked_until = now() - interval '1 second' \
             WHERE id = $1 AND status = 'leased'",
        )
        .bind(job.as_uuid())
        .execute(self.pool())
        .await
        .expect("expire a lease");
    }

    /// Makes `job` eligible now (ends its backoff or deferral).
    pub async fn make_eligible(&self, job: JobId) {
        sqlx::query("UPDATE jobs SET run_after = now() WHERE id = $1")
            .bind(job.as_uuid())
            .execute(self.pool())
            .await
            .expect("make a job eligible");
    }

    /// The level of bucket `key` now (`None` when it does not exist).
    pub async fn bucket_level(&self, key: &str) -> Option<f64> {
        sqlx::query_scalar(
            "SELECT least(capacity, tokens + refill_per_second * \
                 extract(epoch FROM now() - updated_at)::float8) \
             FROM rate_limit_buckets WHERE key = $1",
        )
        .bind(key)
        .fetch_optional(self.pool())
        .await
        .expect("read a bucket")
    }

    /// Sets bucket `key`'s tokens (as of now).
    pub async fn set_bucket(&self, key: &str, tokens: f64) {
        sqlx::query("UPDATE rate_limit_buckets SET tokens = $2, updated_at = now() WHERE key = $1")
            .bind(key)
            .bind(tokens)
            .execute(self.pool())
            .await
            .expect("set a bucket");
    }

    /// The `run_after` of `job`, in seconds from now (negative when past).
    pub async fn seconds_until_eligible(&self, job: JobId) -> f64 {
        sqlx::query_scalar(
            "SELECT extract(epoch FROM run_after - now())::float8 FROM jobs WHERE id = $1",
        )
        .bind(job.as_uuid())
        .fetch_one(self.pool())
        .await
        .expect("read run_after")
    }

    /// Whether `job` holds an unused rate-limit reservation.
    pub async fn holds_reservation(&self, job: JobId) -> bool {
        sqlx::query_scalar("SELECT lease_reserved FROM jobs WHERE id = $1")
            .bind(job.as_uuid())
            .fetch_one(self.pool())
            .await
            .expect("read lease_reserved")
    }

    /// The fairness groups in round-robin order (least recently served
    /// first).
    pub async fn group_order(&self) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT fairness_key FROM job_groups ORDER BY last_leased_at, fairness_key",
        )
        .fetch_all(self.pool())
        .await
        .expect("read groups")
    }
}
