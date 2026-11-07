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
