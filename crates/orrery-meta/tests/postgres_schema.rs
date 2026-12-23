//! Integration tests for the Postgres schema.
//!
//! These run against the real Postgres from `deploy/docker-compose.yml`
//! (`just test-integration`). Each test applies the migrations to a fresh
//! database named `orrery_it_<uuid>` and drops it at the end.
//!
//! Connection settings: `ORRERY_DATABASE_URL`, defaulting to
//! `deploy/.env.example`.

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

use std::str::FromStr as _;

use orrery_meta::MIGRATOR;
use sqlx::migrate::Migrator;
use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions};
use sqlx::{AssertSqlSafe, Row as _};
use uuid::Uuid;

fn admin_options() -> PgConnectOptions {
    let url = std::env::var("ORRERY_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://orrery:orrery-dev@127.0.0.1:15432/orrery".to_owned());
    PgConnectOptions::from_str(&url).unwrap()
}

/// A fresh database with every migration applied.
struct TestDb {
    name: String,
    pool: PgPool,
}

impl TestDb {
    async fn new() -> Self {
        Self::migrated_to(i64::MAX).await
    }

    /// A fresh database with the migrations up to `version` applied.
    async fn migrated_to(version: i64) -> Self {
        let name = format!("orrery_it_{}", Uuid::new_v4().simple());
        let admin = PgPool::connect_with(admin_options()).await.unwrap();
        sqlx::query(AssertSqlSafe(format!("CREATE DATABASE {name}")))
            .execute(&admin)
            .await
            .unwrap();
        admin.close().await;
        let pool = PgPoolOptions::new()
            .max_connections(4)
            .connect_with(admin_options().database(&name))
            .await
            .unwrap();
        let migrator = Migrator {
            migrations: MIGRATOR
                .iter()
                .filter(|m| m.version <= version)
                .cloned()
                .collect(),
            ..Migrator::DEFAULT
        };
        migrator.run(&pool).await.unwrap();
        Self { name, pool }
    }

    async fn drop(self) {
        self.pool.close().await;
        let admin = PgPool::connect_with(admin_options()).await.unwrap();
        sqlx::query(AssertSqlSafe(format!(
            "DROP DATABASE IF EXISTS {} WITH (FORCE)",
            self.name
        )))
        .execute(&admin)
        .await
        .unwrap();
        admin.close().await;
    }

    /// Creates an organization and a workspace, returning the workspace id.
    async fn workspace(&self) -> Uuid {
        let org: Uuid =
            sqlx::query_scalar("INSERT INTO organizations (name) VALUES ('org') RETURNING id")
                .fetch_one(&self.pool)
                .await
                .unwrap();
        sqlx::query_scalar(
            "INSERT INTO workspaces (organization_id, name) VALUES ($1, $2) RETURNING id",
        )
        .bind(org)
        .bind(format!("ws-{}", Uuid::new_v4().simple()))
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    async fn enqueue(&self, workspace: Uuid, key: &str, priority: i16) -> Option<Uuid> {
        // The job's fairness group (the workspace) exists first.
        sqlx::query(
            "INSERT INTO job_groups (fairness_key, workspace_id) VALUES ($1::text, $1) \
             ON CONFLICT (fairness_key) DO NOTHING",
        )
        .bind(workspace)
        .execute(&self.pool)
        .await
        .unwrap();
        sqlx::query_scalar(
            "INSERT INTO jobs (workspace_id, kind, fairness_key, priority, idempotency_key, \
             rate_limit_keys, payload) \
             VALUES ($1, 'evaluate_run', $1::text, $2, $3, ARRAY['cred:test'], '{\"run_id\": 1}') \
             ON CONFLICT (workspace_id, idempotency_key) DO NOTHING RETURNING id",
        )
        .bind(workspace)
        .bind(priority)
        .bind(key)
        .fetch_optional(&self.pool)
        .await
        .unwrap()
    }
}

/// Inserts a live rule on `column` (`project_id` or `dataset_id`), with a
/// queued job, and tombstones `table`'s row `target` the way a binary from
/// before the deletion fences did.
async fn tombstone_under_a_rule(
    db: &TestDb,
    workspace: Uuid,
    (table, column, target): (&str, &str, Uuid),
) -> (Uuid, Uuid) {
    let evaluator: Uuid = sqlx::query_scalar(
        "INSERT INTO evaluators (workspace_id, name, kind, config, feedback_keys) \
         VALUES ($1, $2, 'code', '{}', ARRAY['score']) RETURNING id",
    )
    .bind(workspace)
    .bind(Uuid::new_v4().to_string())
    .fetch_one(&db.pool)
    .await
    .unwrap();
    let kind = column.trim_end_matches("_id");
    let rule: Uuid = sqlx::query_scalar(AssertSqlSafe(format!(
        "INSERT INTO evaluator_rules (workspace_id, evaluator_id, name, target_kind, {column}, \
         watermark, settle_watermark) VALUES ($1, $2, 'old', '{kind}', $3, now(), now()) \
         RETURNING id"
    )))
    .bind(workspace)
    .bind(evaluator)
    .bind(target)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO job_groups (fairness_key, workspace_id) VALUES ($1::text, $1) \
         ON CONFLICT (fairness_key) DO NOTHING",
    )
    .bind(workspace)
    .execute(&db.pool)
    .await
    .unwrap();
    let job: Uuid = sqlx::query_scalar(
        "INSERT INTO jobs (workspace_id, kind, fairness_key, idempotency_key, rule_id) \
         VALUES ($1, 'evaluate_run', $1::text, $2, $3) RETURNING id",
    )
    .bind(workspace)
    .bind(Uuid::new_v4().to_string())
    .bind(rule)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    let trigger = if table == "projects" {
        "project_deletion_fence"
    } else {
        "dataset_deletion_fence"
    };
    for statement in [
        format!("ALTER TABLE {table} DISABLE TRIGGER {trigger}"),
        format!("UPDATE {table} SET deleted_at = now() WHERE id = '{target}'"),
        format!("ALTER TABLE {table} ENABLE TRIGGER {trigger}"),
    ] {
        sqlx::query(AssertSqlSafe(statement))
            .execute(&db.pool)
            .await
            .unwrap();
    }
    (rule, job)
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn dependencies_tombstoned_before_the_fences_disable_their_rules_on_upgrade() {
    let db = TestDb::migrated_to(22).await;
    let workspace = db.workspace().await;
    let project: Uuid = sqlx::query_scalar(
        "INSERT INTO projects (workspace_id, name) VALUES ($1, 'gone') RETURNING id",
    )
    .bind(workspace)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    let dataset: Uuid = sqlx::query_scalar(
        "INSERT INTO datasets (workspace_id, name) VALUES ($1, 'gone') RETURNING id",
    )
    .bind(workspace)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    let live: Uuid = sqlx::query_scalar(
        "INSERT INTO projects (workspace_id, name) VALUES ($1, 'live') RETURNING id",
    )
    .bind(workspace)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    let of_project =
        tombstone_under_a_rule(&db, workspace, ("projects", "project_id", project)).await;
    let of_dataset =
        tombstone_under_a_rule(&db, workspace, ("datasets", "dataset_id", dataset)).await;
    // The upgrade must leave a rule of a live project alone. Its tombstone
    // step is the only one undone here, so its job stays queued.
    let of_live = tombstone_under_a_rule(&db, workspace, ("projects", "project_id", live)).await;
    sqlx::query("UPDATE projects SET deleted_at = NULL WHERE id = $1")
        .bind(live)
        .execute(&db.pool)
        .await
        .unwrap();

    MIGRATOR.run(&db.pool).await.unwrap();

    for ((rule, job), enabled, status, reason) in [
        (of_project, false, "cancelled", Some("project_deleted")),
        (of_dataset, false, "cancelled", Some("dataset_deleted")),
        (of_live, true, "queued", None),
    ] {
        let found: bool = sqlx::query_scalar("SELECT enabled FROM evaluator_rules WHERE id = $1")
            .bind(rule)
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(found, enabled);
        let state: (String, Option<String>) =
            sqlx::query_as("SELECT status, last_error FROM jobs WHERE id = $1")
                .bind(job)
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(state, (status.to_owned(), reason.map(str::to_owned)));
    }
    db.drop().await;
}

/// The scan positions of a rule: each cursor's receive time, start time
/// and run.
type ScanPositions = (
    String,
    Option<String>,
    Option<Uuid>,
    String,
    Option<String>,
    Option<Uuid>,
);

async fn scan_positions(db: &TestDb, rule: Uuid) -> ScanPositions {
    sqlx::query_as(
        "SELECT watermark::text, watermark_start_time::text, watermark_run_id, \
           settle_watermark::text, settle_start_time::text, settle_run_id \
         FROM evaluator_rules WHERE id = $1",
    )
    .bind(rule)
    .fetch_one(&db.pool)
    .await
    .unwrap()
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn every_rule_cursor_that_names_a_run_scans_its_place_again_on_upgrade() {
    let db = TestDb::migrated_to(24).await;
    let workspace = db.workspace().await;
    let project: Uuid = sqlx::query_scalar(
        "INSERT INTO projects (workspace_id, name) VALUES ($1, 'p') RETURNING id",
    )
    .bind(workspace)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    let evaluator: Uuid = sqlx::query_scalar(
        "INSERT INTO evaluators (workspace_id, name, kind, config, feedback_keys) \
         VALUES ($1, 'e', 'code', '{}', ARRAY['score']) RETURNING id",
    )
    .bind(workspace)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    let insert = "INSERT INTO evaluator_rules (workspace_id, evaluator_id, name, target_kind, \
         project_id, watermark, settle_watermark) \
         VALUES ($1, $2, $3, 'project', $4, now(), now()) RETURNING id";
    let mut rules = Vec::new();
    for name in ["stopped", "between"] {
        let rule: Uuid = sqlx::query_scalar(insert)
            .bind(workspace)
            .bind(evaluator)
            .bind(name)
            .bind(project)
            .fetch_one(&db.pool)
            .await
            .unwrap();
        rules.push(rule);
    }
    let (stopped, between) = (rules[0], rules[1]);
    sqlx::query(
        "UPDATE evaluator_rules SET watermark_start_time = now(), watermark_run_id = $2, \
           settle_start_time = now(), settle_run_id = $2 WHERE id = $1",
    )
    .bind(stopped)
    .bind(Uuid::from_u128(5))
    .execute(&db.pool)
    .await
    .unwrap();
    let before = scan_positions(&db, stopped).await;
    let idle = scan_positions(&db, between).await;

    MIGRATOR.run(&db.pool).await.unwrap();

    // Postgres cannot tell a tie: every place that names a run moves before its runs.
    assert_eq!(
        scan_positions(&db, stopped).await,
        (
            before.0,
            before.1,
            Some(Uuid::nil()),
            before.3,
            before.4,
            Some(Uuid::nil())
        )
    );
    // A cursor between ties has no place in one to lose.
    assert_eq!(scan_positions(&db, between).await, idle);
    db.drop().await;
}

const NEXT_JOB: &str = "SELECT id FROM jobs \
     WHERE status = 'queued' AND run_after <= now() AND fairness_key = $1 \
     ORDER BY priority, run_after, id \
     LIMIT 1 \
     FOR UPDATE SKIP LOCKED";

// A lease also stores its job key's hash (migration 0010; any 32 bytes
// stand in for it here) and the job's first lease (migration 0015).
const LEASE_JOB: &str = "UPDATE jobs SET status = 'leased', locked_by = $2, \
     locked_until = now() + interval '30 seconds', attempts = attempts + 1, \
     lease_key_sha256 = sha256(id::text::bytea), updated_at = now(), \
     first_leased_at = coalesce(first_leased_at, now()) \
     WHERE id = $1";

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn migrations_apply_to_a_fresh_database() {
    let db = TestDb::new().await;

    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = 'public' AND table_name <> '_sqlx_migrations' ORDER BY table_name",
    )
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert_eq!(
        tables,
        [
            "agent_replays",
            "annotation_queue_items",
            "annotation_queue_rubric_items",
            "annotation_queues",
            "api_keys",
            "archive_scrub_cursors",
            "archive_scrub_retries",
            "archive_scrub_tombstones",
            "dataset_splits",
            "dataset_version_tags",
            "dataset_versions",
            "datasets",
            "deleted_runs",
            "deleted_traces",
            "evaluator_revisions",
            "evaluator_rules",
            "evaluators",
            "example_revisions",
            "examples",
            "experiment_runner_credentials",
            "experiment_runners",
            "feedback_configs",
            "job_audit",
            "job_groups",
            "job_receipts",
            "jobs",
            "model_prices",
            "organizations",
            "project_names",
            "projects",
            "provider_credentials",
            "rate_limit_buckets",
            "trace_deletions",
            "worker_tokens",
            "workspace_keys",
            "workspace_redaction_policies",
            "workspaces",
        ]
    );

    // Every tenant-owned table carries workspace_id (worker tokens belong
    // to worker fleets, which serve every workspace).
    let without_tenant: Vec<String> = sqlx::query_scalar(
        "SELECT t.table_name::text FROM information_schema.tables t \
         WHERE t.table_schema = 'public' \
           AND t.table_name NOT IN ('_sqlx_migrations', 'organizations', 'workspaces', \
                                    'worker_tokens') \
           AND NOT EXISTS (SELECT 1 FROM information_schema.columns c \
                           WHERE c.table_schema = 'public' AND c.table_name = t.table_name \
                             AND c.column_name = 'workspace_id') \
         ORDER BY 1",
    )
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert!(without_tenant.is_empty(), "{without_tenant:?}");

    // Re-running is a no-op.
    MIGRATOR.run(&db.pool).await.unwrap();

    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn every_workspace_starts_with_a_default_project() {
    let db = TestDb::new().await;
    let ws = db.workspace().await;
    let projects: Vec<(String, String)> = sqlx::query_as(
        "SELECT name, kind FROM projects WHERE workspace_id = $1 AND deleted_at IS NULL",
    )
    .bind(ws)
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert_eq!(projects, [("default".to_owned(), "tracing".to_owned())]);

    // Its name is taken like any other.
    let err = sqlx::query("INSERT INTO projects (workspace_id, name) VALUES ($1, 'default')")
        .bind(ws)
        .execute(&db.pool)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("projects_name_idx"), "{err}");

    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn the_first_organization_and_workspace_are_the_defaults() {
    let db = TestDb::new().await;

    // Concurrent first inserts: exactly one default organization.
    let inserts = (0..8).map(|i| {
        let pool = db.pool.clone();
        tokio::spawn(async move {
            sqlx::query_as::<_, (Uuid, bool)>(
                "INSERT INTO organizations (name) VALUES ($1) RETURNING id, is_default",
            )
            .bind(format!("org-{i}"))
            .fetch_one(&pool)
            .await
            .unwrap()
        })
    });
    let mut organizations = Vec::new();
    for insert in inserts {
        organizations.push(insert.await.unwrap());
    }
    let defaults: Vec<Uuid> = organizations
        .iter()
        .filter(|(_, default)| *default)
        .map(|(id, _)| *id)
        .collect();
    assert_eq!(defaults.len(), 1, "{organizations:?}");

    // The same for the workspaces of each organization.
    for (org, _) in organizations.iter().take(2) {
        let inserts = (0..8).map(|i| {
            let pool = db.pool.clone();
            let org = *org;
            tokio::spawn(async move {
                sqlx::query_scalar::<_, bool>(
                    "INSERT INTO workspaces (organization_id, name) VALUES ($1, $2) \
                     RETURNING is_default",
                )
                .bind(org)
                .bind(format!("ws-{i}"))
                .fetch_one(&pool)
                .await
                .unwrap()
            })
        });
        let mut flags = Vec::new();
        for insert in inserts {
            flags.push(insert.await.unwrap());
        }
        assert_eq!(flags.iter().filter(|f| **f).count(), 1, "{flags:?}");
    }

    // A second default is refused even when set explicitly.
    let err = sqlx::query("UPDATE organizations SET is_default = true")
        .execute(&db.pool)
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("organizations_default_idx"),
        "{err}"
    );
    let err = sqlx::query("UPDATE workspaces SET is_default = true WHERE organization_id = $1")
        .bind(organizations[0].0)
        .execute(&db.pool)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("workspaces_default_idx"), "{err}");

    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn existing_rows_get_their_defaults_when_the_flags_arrive() {
    let db = TestDb::migrated_to(4).await;
    let mut organizations = Vec::new();
    for name in ["first", "second"] {
        let org: Uuid =
            sqlx::query_scalar("INSERT INTO organizations (name) VALUES ($1) RETURNING id")
                .bind(name)
                .fetch_one(&db.pool)
                .await
                .unwrap();
        for workspace in ["a", "b"] {
            sqlx::query("INSERT INTO workspaces (organization_id, name) VALUES ($1, $2)")
                .bind(org)
                .bind(workspace)
                .execute(&db.pool)
                .await
                .unwrap();
        }
        organizations.push(org);
    }
    MIGRATOR.run(&db.pool).await.unwrap();

    let defaults: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM organizations WHERE is_default")
        .fetch_all(&db.pool)
        .await
        .unwrap();
    assert_eq!(defaults, [organizations[0]]);
    let workspaces: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT organization_id, name FROM workspaces WHERE is_default ORDER BY name, organization_id",
    )
    .fetch_all(&db.pool)
    .await
    .unwrap();
    let mut expected = vec![
        (organizations[0], "a".to_owned()),
        (organizations[1], "a".to_owned()),
    ];
    expected.sort();
    assert_eq!(workspaces, expected);

    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn skip_locked_dequeue_hands_each_job_to_one_worker() {
    let db = TestDb::new().await;
    let ws = db.workspace().await;
    let group = ws.to_string();

    let backfill = db.enqueue(ws, "rule:r:run:1:evaluator:e", 2).await.unwrap();
    let online = db.enqueue(ws, "rule:r:run:2:evaluator:e", 0).await.unwrap();
    let experiment = db.enqueue(ws, "rule:r:run:3:evaluator:e", 1).await.unwrap();
    // Enqueueing is idempotent.
    assert_eq!(db.enqueue(ws, "rule:r:run:1:evaluator:e", 2).await, None);

    // Two workers lease concurrently; neither sees the other's locked row.
    let mut first = db.pool.begin().await.unwrap();
    let mut second = db.pool.begin().await.unwrap();
    let a: Uuid = sqlx::query_scalar(NEXT_JOB)
        .bind(&group)
        .fetch_one(&mut *first)
        .await
        .unwrap();
    let b: Uuid = sqlx::query_scalar(NEXT_JOB)
        .bind(&group)
        .fetch_one(&mut *second)
        .await
        .unwrap();
    assert_eq!(a, online, "highest priority class first");
    assert_eq!(b, experiment, "the locked job is skipped, not waited on");
    sqlx::query(LEASE_JOB)
        .bind(a)
        .bind("worker-a")
        .execute(&mut *first)
        .await
        .unwrap();
    sqlx::query(LEASE_JOB)
        .bind(b)
        .bind("worker-b")
        .execute(&mut *second)
        .await
        .unwrap();
    first.commit().await.unwrap();
    second.commit().await.unwrap();

    // The remaining job goes to the next lease; then the queue is empty.
    let mut third = db.pool.begin().await.unwrap();
    let c: Uuid = sqlx::query_scalar(NEXT_JOB)
        .bind(&group)
        .fetch_one(&mut *third)
        .await
        .unwrap();
    assert_eq!(c, backfill);
    sqlx::query(LEASE_JOB)
        .bind(c)
        .bind("worker-c")
        .execute(&mut *third)
        .await
        .unwrap();
    third.commit().await.unwrap();
    let none: Option<Uuid> = sqlx::query_scalar(NEXT_JOB)
        .bind(&group)
        .fetch_optional(&db.pool)
        .await
        .unwrap();
    assert_eq!(none, None);

    let leased = sqlx::query(
        "SELECT locked_by, attempts FROM jobs WHERE status = 'leased' ORDER BY locked_by",
    )
    .fetch_all(&db.pool)
    .await
    .unwrap();
    let owners: Vec<(String, i32)> = leased
        .iter()
        .map(|row| (row.get("locked_by"), row.get("attempts")))
        .collect();
    assert_eq!(
        owners,
        [
            ("worker-a".to_owned(), 1),
            ("worker-b".to_owned(), 1),
            ("worker-c".to_owned(), 1),
        ]
    );

    // A job cannot name a fairness group that does not exist.
    let err = sqlx::query(
        "INSERT INTO jobs (workspace_id, kind, fairness_key, idempotency_key) \
         VALUES ($1, 'evaluate_run', 'no-such-group', 'orphan')",
    )
    .bind(ws)
    .execute(&db.pool)
    .await
    .unwrap_err();
    assert!(err.to_string().contains("jobs_fairness_key_fkey"), "{err}");

    // A leased job must name its owner and lease expiry.
    let err = sqlx::query("UPDATE jobs SET locked_by = NULL WHERE id = $1")
        .bind(a)
        .execute(&db.pool)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("jobs_check"), "{err}");

    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn only_a_lease_holds_a_job_key_and_a_reservation() {
    let db = TestDb::new().await;
    let ws = db.workspace().await;
    let job = db.enqueue(ws, "keyed", 1).await.unwrap();
    // A queued job holds neither.
    let err = sqlx::query("UPDATE jobs SET lease_key_sha256 = sha256('x'::bytea) WHERE id = $1")
        .bind(job)
        .execute(&db.pool)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("jobs_lease_key_check"), "{err}");
    let err = sqlx::query("UPDATE jobs SET lease_reserved = true WHERE id = $1")
        .bind(job)
        .execute(&db.pool)
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("jobs_lease_reserved_check"),
        "{err}"
    );
    // A leased job always holds its key's hash.
    sqlx::query(LEASE_JOB)
        .bind(job)
        .bind("worker")
        .execute(&db.pool)
        .await
        .unwrap();
    let err = sqlx::query("UPDATE jobs SET lease_key_sha256 = NULL WHERE id = $1")
        .bind(job)
        .execute(&db.pool)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("jobs_lease_key_check"), "{err}");
    let hash: Vec<u8> = sqlx::query_scalar("SELECT lease_key_sha256 FROM jobs WHERE id = $1")
        .bind(job)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(hash.len(), 32);

    db.drop().await;
}

// The documented lease (0004_job_queue.sql, steps 1, 2 and 4; bucket debits
// are stood in for by a short sleep inside the transaction).
const LEASE_GROUPS: &str = "SELECT g.fairness_key FROM job_groups g \
     WHERE EXISTS (SELECT 1 FROM jobs j WHERE j.fairness_key = g.fairness_key \
                   AND j.status = 'queued' AND j.run_after <= now()) \
     ORDER BY g.last_leased_at, g.fairness_key \
     LIMIT 8";

const LEASE_JOBS: &str = "SELECT id FROM jobs \
     WHERE status = 'queued' AND run_after <= now() AND fairness_key = $1 \
     ORDER BY priority, run_after, id \
     LIMIT $2 \
     FOR UPDATE SKIP LOCKED";

const MARK_LEASED: &str = "UPDATE jobs SET status = 'leased', locked_by = $2, \
     locked_until = now() + interval '30 seconds', attempts = attempts + 1, \
     lease_key_sha256 = sha256(id::text::bytea), updated_at = now(), \
     first_leased_at = coalesce(first_leased_at, now()) \
     WHERE id = ANY($1)";

const BUMP_GROUPS: &str = "UPDATE job_groups SET last_leased_at = clock_timestamp() \
     WHERE fairness_key IN (SELECT fairness_key FROM job_groups \
                            WHERE fairness_key = ANY($1) FOR UPDATE SKIP LOCKED)";

/// Leases up to `n` jobs for `worker` with the documented algorithm.
async fn lease(pool: &PgPool, worker: &str, n: usize) -> Vec<Uuid> {
    let mut tx = pool.begin().await.unwrap();
    let groups: Vec<String> = sqlx::query_scalar(LEASE_GROUPS)
        .fetch_all(&mut *tx)
        .await
        .unwrap();
    let mut leased: Vec<Uuid> = Vec::new();
    let mut used: Vec<String> = Vec::new();
    for group in groups {
        if leased.len() >= n {
            break;
        }
        let ids: Vec<Uuid> = sqlx::query_scalar(LEASE_JOBS)
            .bind(&group)
            .bind(i64::try_from(n - leased.len()).unwrap())
            .fetch_all(&mut *tx)
            .await
            .unwrap();
        if !ids.is_empty() {
            used.push(group);
            leased.extend(ids);
        }
    }
    sqlx::query("SELECT pg_sleep(0.002)")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(MARK_LEASED)
        .bind(&leased)
        .bind(worker)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(BUMP_GROUPS)
        .bind(&used)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    leased
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn concurrent_workers_drain_one_tenant_in_parallel() {
    const WORKERS: usize = 8;
    const BATCH: usize = 4;
    let db = TestDb::new().await;
    let ws = db.workspace().await;
    db.enqueue(ws, "first", 1).await.unwrap();
    sqlx::query(
        "INSERT INTO jobs (workspace_id, kind, fairness_key, idempotency_key) \
         SELECT $1, 'evaluate_run', $1::text, 'job-' || i FROM generate_series(1, 1999) AS i",
    )
    .bind(ws)
    .execute(&db.pool)
    .await
    .unwrap();

    // One tenant's backlog, eight workers leasing four jobs at a time. With
    // the group row locked for the whole transaction, concurrent leases of
    // the only group came back empty almost every time.
    let pool = PgPoolOptions::new()
        .max_connections(u32::try_from(WORKERS).unwrap() + 2)
        .connect_with(admin_options().database(&db.name))
        .await
        .unwrap();
    let mut tasks = Vec::new();
    for worker in 0..WORKERS {
        let pool = pool.clone();
        tasks.push(tokio::spawn(async move {
            let name = format!("worker-{worker}");
            let (mut jobs, mut empty_while_backlogged) = (Vec::new(), 0_usize);
            loop {
                let leased = lease(&pool, &name, BATCH).await;
                if leased.is_empty() {
                    let queued: i64 =
                        sqlx::query_scalar("SELECT count(*) FROM jobs WHERE status = 'queued'")
                            .fetch_one(&pool)
                            .await
                            .unwrap();
                    if queued == 0 {
                        break;
                    }
                    if usize::try_from(queued).unwrap() > WORKERS * BATCH {
                        empty_while_backlogged += 1;
                    }
                }
                jobs.extend(leased);
            }
            (jobs, empty_while_backlogged)
        }));
    }
    let mut all = Vec::new();
    for task in tasks {
        let (jobs, empty) = task.await.unwrap();
        assert!(!jobs.is_empty(), "every worker gets work");
        assert_eq!(empty, 0, "no empty lease while the backlog is large");
        all.extend(jobs);
    }
    pool.close().await;

    // Every job leased exactly once.
    assert_eq!(all.len(), 2000);
    all.sort_unstable();
    all.dedup();
    assert_eq!(all.len(), 2000);
    let attempts: Vec<i32> = sqlx::query_scalar("SELECT DISTINCT attempts FROM jobs")
        .fetch_all(&db.pool)
        .await
        .unwrap();
    assert_eq!(attempts, [1]);

    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_late_completion_from_an_expired_attempt_is_fenced_off() {
    let db = TestDb::new().await;
    let ws = db.workspace().await;
    let job = db.enqueue(ws, "fenced", 1).await.unwrap();
    let complete = |attempt: i32| {
        let pool = db.pool.clone();
        async move {
            sqlx::query(
                "UPDATE jobs SET status = 'succeeded', locked_by = NULL, locked_until = NULL, \
                 lease_key_sha256 = NULL, finished_at = now(), updated_at = now() \
                 WHERE id = $1 AND status = 'leased' AND locked_by = $2 AND attempts = $3",
            )
            .bind(job)
            .bind("worker-w")
            .bind(attempt)
            .execute(&pool)
            .await
            .unwrap()
            .rows_affected()
        }
    };

    // Worker W leases the job (attempt 1); the attempt hangs, the lease
    // expires and the reaper requeues the job; W leases it again (attempt 2).
    assert_eq!(lease(&db.pool, "worker-w", 1).await, [job]);
    sqlx::query(
        "UPDATE jobs SET status = 'queued', locked_by = NULL, locked_until = NULL, \
         lease_key_sha256 = NULL WHERE id = $1",
    )
    .bind(job)
    .execute(&db.pool)
    .await
    .unwrap();
    assert_eq!(lease(&db.pool, "worker-w", 1).await, [job]);

    // The late completion of attempt 1 matches nothing; attempt 2's does.
    assert_eq!(complete(1).await, 0);
    assert_eq!(complete(2).await, 1);
    let status: String = sqlx::query_scalar("SELECT status FROM jobs WHERE id = $1")
        .bind(job)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(status, "succeeded");

    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn leases_rotate_round_robin_across_tenants() {
    let db = TestDb::new().await;
    let ws_a = db.workspace().await;
    let ws_b = db.workspace().await;
    for i in 0..3 {
        db.enqueue(ws_a, &format!("a-{i}"), 1).await.unwrap();
        db.enqueue(ws_b, &format!("b-{i}"), 1).await.unwrap();
    }
    // Single-job leases alternate between the two workspaces.
    let mut owners = Vec::new();
    for _ in 0..6 {
        let job = lease(&db.pool, "w", 1).await;
        let ws: Uuid = sqlx::query_scalar("SELECT workspace_id FROM jobs WHERE id = $1")
            .bind(job[0])
            .fetch_one(&db.pool)
            .await
            .unwrap();
        owners.push(ws);
    }
    for pair in owners.windows(2) {
        assert_ne!(pair[0], pair[1], "{owners:?}");
    }
    assert!(lease(&db.pool, "w", 1).await.is_empty());

    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn rows_cannot_reference_another_workspace() {
    let db = TestDb::new().await;
    let ws_a = db.workspace().await;
    let ws_b = db.workspace().await;

    let dataset_b: Uuid = sqlx::query_scalar(
        "INSERT INTO datasets (workspace_id, name) VALUES ($1, 'qa') RETURNING id",
    )
    .bind(ws_b)
    .fetch_one(&db.pool)
    .await
    .unwrap();

    // An experiment in workspace A cannot point at workspace B's dataset.
    let err = sqlx::query(
        "INSERT INTO projects (workspace_id, name, kind, reference_dataset_id) \
         VALUES ($1, 'exp', 'experiment', $2)",
    )
    .bind(ws_a)
    .bind(dataset_b)
    .execute(&db.pool)
    .await
    .unwrap_err();
    assert!(err.to_string().contains("foreign key"), "{err}");

    // In its own workspace it can.
    sqlx::query(
        "INSERT INTO projects (workspace_id, name, kind, reference_dataset_id) \
         VALUES ($1, 'exp', 'experiment', $2)",
    )
    .bind(ws_b)
    .bind(dataset_b)
    .execute(&db.pool)
    .await
    .unwrap();

    // Project names are unique per workspace (the LangSmith 409 on create).
    let err = sqlx::query("INSERT INTO projects (workspace_id, name) VALUES ($1, 'exp')")
        .bind(ws_b)
        .execute(&db.pool)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("projects_name_idx"), "{err}");

    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn client_supplied_ids_are_unique_per_workspace() {
    let db = TestDb::new().await;
    let ws_a = db.workspace().await;
    let ws_b = db.workspace().await;
    // A deterministic (uuid5-style) example id and a client project id, as
    // the LangSmith SDK sends them, used in two workspaces.
    let example = Uuid::parse_str("11111111-1111-4111-8111-111111111111").unwrap();
    let project = Uuid::parse_str("22222222-2222-4222-8222-222222222222").unwrap();

    let dataset = |ws: Uuid, name: &'static str| {
        let pool = db.pool.clone();
        async move {
            sqlx::query_scalar::<_, Uuid>(
                "INSERT INTO datasets (workspace_id, name) VALUES ($1, $2) RETURNING id",
            )
            .bind(ws)
            .bind(name)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    let insert_example = |ws: Uuid, dataset: Uuid| {
        let pool = db.pool.clone();
        async move {
            sqlx::query("INSERT INTO examples (id, dataset_id, workspace_id) VALUES ($1, $2, $3)")
                .bind(example)
                .bind(dataset)
                .bind(ws)
                .execute(&pool)
                .await
        }
    };
    let insert_project = |ws: Uuid, name: &'static str| {
        let pool = db.pool.clone();
        async move {
            sqlx::query("INSERT INTO projects (id, workspace_id, name) VALUES ($1, $2, $3)")
                .bind(project)
                .bind(ws)
                .bind(name)
                .execute(&pool)
                .await
        }
    };

    let dataset_a = dataset(ws_a, "qa").await;
    let dataset_b = dataset(ws_b, "qa").await;
    insert_example(ws_a, dataset_a).await.unwrap();
    insert_example(ws_b, dataset_b).await.unwrap();
    insert_project(ws_a, "p").await.unwrap();
    insert_project(ws_b, "p").await.unwrap();
    for version in [1_i64, 2] {
        for (ws, dataset) in [(ws_a, dataset_a), (ws_b, dataset_b)] {
            sqlx::query(
                "INSERT INTO dataset_versions (dataset_id, version, workspace_id) \
                 VALUES ($1, $2, $3)",
            )
            .bind(dataset)
            .bind(version)
            .bind(ws)
            .execute(&db.pool)
            .await
            .unwrap();
        }
    }
    // Both workspaces' examples have their own current revision.
    for (ws, dataset) in [(ws_a, dataset_a), (ws_b, dataset_b)] {
        sqlx::query(
            "INSERT INTO example_revisions \
             (example_id, dataset_id, workspace_id, version_from, inputs) \
             VALUES ($1, $2, $3, 1, '{}')",
        )
        .bind(example)
        .bind(dataset)
        .bind(ws)
        .execute(&db.pool)
        .await
        .unwrap();
    }

    // Within one workspace the ids stay unique: the same example id in
    // another dataset and the same project id under another name conflict.
    let dataset_a2 = dataset(ws_a, "qa-2").await;
    let err = insert_example(ws_a, dataset_a2).await.unwrap_err();
    assert!(err.to_string().contains("examples_pkey"), "{err}");
    let err = insert_project(ws_a, "other").await.unwrap_err();
    assert!(err.to_string().contains("projects_pkey"), "{err}");

    // A deleted example (its revision closed) is reopened by a new revision
    // on the same examples row.
    sqlx::query(
        "UPDATE example_revisions SET version_to = 2 \
         WHERE example_id = $1 AND dataset_id = $2 AND version_to IS NULL",
    )
    .bind(example)
    .bind(dataset_a)
    .execute(&db.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO example_revisions (example_id, dataset_id, workspace_id, version_from, inputs) \
         VALUES ($1, $2, $3, 2, '{\"again\": true}')",
    )
    .bind(example)
    .bind(dataset_a)
    .bind(ws_a)
    .execute(&db.pool)
    .await
    .unwrap();

    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
#[allow(clippy::too_many_lines)]
async fn example_revisions_answer_as_of_reads() {
    let db = TestDb::new().await;
    let ws = db.workspace().await;
    let dataset: Uuid = sqlx::query_scalar(
        "INSERT INTO datasets (workspace_id, name) VALUES ($1, 'qa') RETURNING id",
    )
    .bind(ws)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    for version in 1..=3_i64 {
        sqlx::query(
            "INSERT INTO dataset_versions (dataset_id, version, workspace_id) VALUES ($1, $2, $3)",
        )
        .bind(dataset)
        .bind(version)
        .bind(ws)
        .execute(&db.pool)
        .await
        .unwrap();
    }
    let example: Uuid = sqlx::query_scalar(
        "INSERT INTO examples (dataset_id, workspace_id) VALUES ($1, $2) RETURNING id",
    )
    .bind(dataset)
    .bind(ws)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    // v1: created; v2: updated; v3: deleted.
    sqlx::query(
        "INSERT INTO example_revisions \
         (example_id, dataset_id, workspace_id, version_from, version_to, inputs) \
         VALUES ($1, $2, $3, 1, 2, '{\"q\": \"old\"}'), ($1, $2, $3, 2, 3, '{\"q\": \"new\"}')",
    )
    .bind(example)
    .bind(dataset)
    .bind(ws)
    .execute(&db.pool)
    .await
    .unwrap();

    let as_of = |version: i64| {
        let pool = db.pool.clone();
        async move {
            sqlx::query_scalar::<_, String>(
                "SELECT inputs::json ->> 'q' FROM example_revisions \
                 WHERE dataset_id = $1 AND version_from <= $2 \
                   AND (version_to IS NULL OR version_to > $2)",
            )
            .bind(dataset)
            .bind(version)
            .fetch_optional(&pool)
            .await
            .unwrap()
        }
    };
    assert_eq!(as_of(1).await.as_deref(), Some("old"));
    assert_eq!(as_of(2).await.as_deref(), Some("new"));
    assert_eq!(as_of(3).await, None);

    // Revisions written without it carry their example's creation time.
    let carried: Vec<bool> = sqlx::query_scalar(
        "SELECT r.example_created_at = e.created_at FROM example_revisions r \
         JOIN examples e ON e.id = r.example_id WHERE r.dataset_id = $1",
    )
    .bind(dataset)
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert_eq!(carried, [true, true]);
    // Split counts are never negative.
    let err = sqlx::query(
        "INSERT INTO dataset_splits (dataset_id, split, workspace_id, example_count) \
         VALUES ($1, 'base', $2, -1)",
    )
    .bind(dataset)
    .bind(ws)
    .execute(&db.pool)
    .await
    .unwrap_err();
    assert!(
        err.to_string()
            .contains("dataset_splits_example_count_check"),
        "{err}"
    );

    // At most one current revision per example.
    sqlx::query(
        "INSERT INTO example_revisions (example_id, dataset_id, workspace_id, version_from, inputs) \
         VALUES ($1, $2, $3, 3, '{}')",
    )
    .bind(example)
    .bind(dataset)
    .bind(ws)
    .execute(&db.pool)
    .await
    .unwrap();
    let err = sqlx::query(
        "INSERT INTO example_revisions (example_id, dataset_id, workspace_id, version_from, inputs) \
         VALUES ($1, $2, $3, 2, '{}')",
    )
    .bind(example)
    .bind(dataset)
    .bind(ws)
    .execute(&db.pool)
    .await
    .unwrap_err();
    assert!(err.to_string().contains("duplicate key"), "{err}");

    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn example_payloads_keep_nul_characters() {
    let db = TestDb::new().await;
    let ws = db.workspace().await;
    let dataset: Uuid = sqlx::query_scalar(
        "INSERT INTO datasets (workspace_id, name) VALUES ($1, 'ocr') RETURNING id",
    )
    .bind(ws)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO dataset_versions (dataset_id, version, workspace_id) VALUES ($1, 1, $2)",
    )
    .bind(dataset)
    .bind(ws)
    .execute(&db.pool)
    .await
    .unwrap();
    let example: Uuid = sqlx::query_scalar(
        "INSERT INTO examples (dataset_id, workspace_id) VALUES ($1, $2) RETURNING id",
    )
    .bind(dataset)
    .bind(ws)
    .fetch_one(&db.pool)
    .await
    .unwrap();

    let insert = |inputs: &'static str, outputs: Option<&'static str>| {
        let pool = db.pool.clone();
        async move {
            sqlx::query(
                "INSERT INTO example_revisions \
                 (example_id, dataset_id, workspace_id, version_from, inputs, outputs) \
                 VALUES ($1, $2, $3, 1, $4, $5)",
            )
            .bind(example)
            .bind(dataset)
            .bind(ws)
            .bind(inputs)
            .bind(outputs)
            .execute(&pool)
            .await
        }
    };
    // jsonb rejects \u0000 ("unsupported Unicode escape sequence"); the JSON
    // text columns keep it byte for byte.
    let page = r#"{"page":"col1\u0000col2"}"#;
    insert(page, Some(r#"{"label":"a\u0000b"}"#)).await.unwrap();
    let stored: String =
        sqlx::query_scalar("SELECT inputs FROM example_revisions WHERE example_id = $1")
            .bind(example)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(stored, page);
    assert!(
        sqlx::query("SELECT $1::jsonb")
            .bind(page)
            .execute(&db.pool)
            .await
            .is_err()
    );

    // Still JSON objects only.
    sqlx::query("DELETE FROM example_revisions WHERE example_id = $1")
        .bind(example)
        .execute(&db.pool)
        .await
        .unwrap();
    for (inputs, outputs) in [
        ("[1, 2]", None),
        ("not json", None),
        ("{}", Some("\"text\"")),
    ] {
        let err = insert(inputs, outputs).await.unwrap_err();
        assert!(
            err.to_string().contains("check constraint"),
            "{inputs}: {err}"
        );
    }

    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn provider_credentials_store_only_ciphertext() {
    let db = TestDb::new().await;
    let ws = db.workspace().await;
    let key: Uuid = sqlx::query_scalar(
        "INSERT INTO workspace_keys (workspace_id, master_key_id, wrapped_key, nonce) \
         VALUES ($1, 'local-1', $2, $3) RETURNING id",
    )
    .bind(ws)
    .bind(vec![7_u8; 48])
    .bind(vec![1_u8; 12])
    .fetch_one(&db.pool)
    .await
    .unwrap();

    let insert = |nonce_len: usize| {
        let pool = db.pool.clone();
        async move {
            sqlx::query(
                "INSERT INTO provider_credentials \
                 (workspace_id, name, base_url, workspace_key_id, secret_ciphertext, secret_nonce) \
                 VALUES ($1, $2, 'https://openrouter.ai/api/v1', $3, $4, $5)",
            )
            .bind(ws)
            .bind(format!("openrouter-{nonce_len}"))
            .bind(key)
            .bind(vec![9_u8; 40])
            .bind(vec![2_u8; nonce_len])
            .execute(&pool)
            .await
        }
    };
    insert(12).await.unwrap();
    assert!(insert(16).await.is_err(), "nonces are 96 bits");

    // No column could hold a plaintext secret.
    let columns: Vec<String> = sqlx::query_scalar(
        "SELECT column_name::text FROM information_schema.columns \
         WHERE table_name = 'provider_credentials' ORDER BY ordinal_position",
    )
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert!(
        columns
            .iter()
            .all(|c| !c.contains("api_key") && c != "secret"),
        "{columns:?}"
    );

    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn the_upgrade_ends_running_backfills_of_targets_already_deleted() {
    let db = TestDb::migrated_to(24).await;
    let workspace = db.workspace().await;
    let evaluator: Uuid = sqlx::query_scalar(
        "INSERT INTO evaluators (workspace_id, name, kind, config, feedback_keys) \
         VALUES ($1, 'e', 'code', '{}', '{score}') RETURNING id",
    )
    .bind(workspace)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    let mut rules = Vec::new();
    let mut targets = Vec::new();
    for name in ["of-gone", "of-live"] {
        let project: Uuid = sqlx::query_scalar(
            "INSERT INTO projects (workspace_id, name) VALUES ($1, $2) RETURNING id",
        )
        .bind(workspace)
        .bind(name)
        .fetch_one(&db.pool)
        .await
        .unwrap();
        let rule: Uuid = sqlx::query_scalar(
            "INSERT INTO evaluator_rules (workspace_id, evaluator_id, name, target_kind,                  project_id, watermark, settle_watermark, backfill_from, backfill_to,                  backfill_status, backfill_started_at)              VALUES ($1, $2, $3, 'project', $4, now(), now(),                  now() - interval '1 hour', now(), 'running', now()) RETURNING id",
        )
        .bind(workspace)
        .bind(evaluator)
        .bind(name)
        .bind(project)
        .fetch_one(&db.pool)
        .await
        .unwrap();
        rules.push(rule);
        targets.push(project);
    }
    // The fence of that version disables the rule and leaves its backfill.
    sqlx::query("UPDATE projects SET deleted_at = now() WHERE id = $1")
        .bind(targets[0])
        .execute(&db.pool)
        .await
        .unwrap();
    MIGRATOR.run(&db.pool).await.unwrap();
    let states: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT backfill_status, backfill_stop_reason FROM evaluator_rules \
         WHERE id = ANY($1) ORDER BY name",
    )
    .bind(&rules)
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert_eq!(
        states,
        vec![
            ("done".to_owned(), Some("target_deleted".to_owned())),
            ("running".to_owned(), None),
        ]
    );
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn the_upgrade_stamps_experiments_running_when_their_dataset_was_deleted() {
    let db = TestDb::migrated_to(25).await;
    let workspace = db.workspace().await;
    let dataset: Uuid = sqlx::query_scalar(
        "INSERT INTO datasets (workspace_id, name) VALUES ($1, 'd') RETURNING id",
    )
    .bind(workspace)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO dataset_versions (dataset_id, workspace_id, version) VALUES ($1, $2, 1) \
         ON CONFLICT DO NOTHING",
    )
    .bind(dataset)
    .bind(workspace)
    .execute(&db.pool)
    .await
    .unwrap();
    let mut runners = Vec::new();
    for name in ["ended-before", "ended-after", "still-running"] {
        let project: Uuid = sqlx::query_scalar(
            "INSERT INTO projects (workspace_id, name, kind, reference_dataset_id) \
             VALUES ($1, $2, 'experiment', $3) RETURNING id",
        )
        .bind(workspace)
        .bind(name)
        .bind(dataset)
        .fetch_one(&db.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO experiment_runners (project_id, workspace_id, dataset_id, \
                 dataset_version, target, repetitions, max_concurrency, planned_runs) \
             VALUES ($1, $2, $3, 1, '{}', 1, 1, 1)",
        )
        .bind(project)
        .bind(workspace)
        .bind(dataset)
        .execute(&db.pool)
        .await
        .unwrap();
        runners.push(project);
    }
    let end = "UPDATE experiment_runners SET state = 'finished', finished_at = clock_timestamp() \
               WHERE project_id = $1";
    sqlx::query(end)
        .bind(runners[0])
        .execute(&db.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE datasets SET deleted_at = clock_timestamp() WHERE id = $1")
        .bind(dataset)
        .execute(&db.pool)
        .await
        .unwrap();
    sqlx::query(end)
        .bind(runners[1])
        .execute(&db.pool)
        .await
        .unwrap();
    MIGRATOR.run(&db.pool).await.unwrap();
    let mut reasons = Vec::new();
    for project in &runners {
        let reason: Option<String> =
            sqlx::query_scalar("SELECT stop_reason FROM experiment_runners WHERE project_id = $1")
                .bind(project)
                .fetch_one(&db.pool)
                .await
                .unwrap();
        reasons.push(reason);
    }
    let deleted = Some("dataset_deleted".to_owned());
    assert_eq!(reasons, vec![None, deleted.clone(), deleted]);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn the_upgrade_pins_the_credentials_of_running_experiments() {
    let db = TestDb::migrated_to(26).await;
    let workspace = db.workspace().await;
    let key: Uuid = sqlx::query_scalar(
        "INSERT INTO workspace_keys (workspace_id, master_key_id, wrapped_key, nonce) \
         VALUES ($1, 'k', decode(repeat('00', 48), 'hex'), decode(repeat('00', 12), 'hex')) \
         RETURNING id",
    )
    .bind(workspace)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    let credential: Uuid = sqlx::query_scalar(
        "INSERT INTO provider_credentials (workspace_id, name, base_url, secret_ciphertext, \
             secret_nonce, workspace_key_id) \
         VALUES ($1, 'kept', 'https://provider.example/v1', decode(repeat('00', 32), 'hex'), \
             decode(repeat('00', 12), 'hex'), $2) RETURNING id",
    )
    .bind(workspace)
    .bind(key)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    let evaluator: Uuid = sqlx::query_scalar(
        "INSERT INTO evaluators (workspace_id, name, kind, config, feedback_keys) \
         VALUES ($1, 'e', 'code', '{}', '{score}') RETURNING id",
    )
    .bind(workspace)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    let gone = Uuid::now_v7();
    for (revision, used) in [(1_i32, credential), (2, gone)] {
        sqlx::query(
            "INSERT INTO evaluator_revisions (evaluator_id, workspace_id, revision, name, kind, \
                 config, provider_credential_id, feedback_keys) \
             VALUES ($1, $2, $3, 'e', 'llm_judge', '{}', $4, '{score}')",
        )
        .bind(evaluator)
        .bind(workspace)
        .bind(revision)
        .bind(used)
        .execute(&db.pool)
        .await
        .unwrap();
    }
    let dataset: Uuid = sqlx::query_scalar(
        "INSERT INTO datasets (workspace_id, name) VALUES ($1, 'd') RETURNING id",
    )
    .bind(workspace)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    let pinned = serde_json::json!([
        {"evaluator_id": evaluator, "revision": 1, "name": "e", "feedback_keys": ["score"]},
        {"evaluator_id": evaluator, "revision": 2, "name": "e", "feedback_keys": ["score"]},
    ]);
    let mut runners = Vec::new();
    for (name, state) in [("running", "running"), ("finished", "finished")] {
        let project: Uuid = sqlx::query_scalar(
            "INSERT INTO projects (workspace_id, name, kind, reference_dataset_id) \
             VALUES ($1, $2, 'experiment', $3) RETURNING id",
        )
        .bind(workspace)
        .bind(name)
        .bind(dataset)
        .fetch_one(&db.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO experiment_runners (project_id, workspace_id, dataset_id, \
                 dataset_version, target, evaluators, repetitions, max_concurrency, \
                 planned_runs, state, finished_at) \
             VALUES ($1, $2, $3, 1, '{}', $4, 1, 1, 1, $5, \
                 CASE WHEN $5 = 'running' THEN NULL ELSE now() END)",
        )
        .bind(project)
        .bind(workspace)
        .bind(dataset)
        .bind(&pinned)
        .bind(state)
        .execute(&db.pool)
        .await
        .unwrap();
        runners.push(project);
    }
    MIGRATOR.run(&db.pool).await.unwrap();
    let pins: Vec<(Uuid, Uuid)> =
        sqlx::query_as("SELECT project_id, credential_id FROM experiment_runner_credentials")
            .fetch_all(&db.pool)
            .await
            .unwrap();
    // The finished runner retains nothing, and a credential already gone
    // does not fail the upgrade.
    assert_eq!(pins, vec![(runners[0], credential)]);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn connect_and_migrate_are_idempotent() {
    let name = format!("orrery_it_{}", Uuid::new_v4().simple());
    let admin = PgPool::connect_with(admin_options()).await.unwrap();
    sqlx::query(AssertSqlSafe(format!("CREATE DATABASE {name}")))
        .execute(&admin)
        .await
        .unwrap();

    let url = std::env::var("ORRERY_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://orrery:orrery-dev@127.0.0.1:15432/orrery".to_owned());
    let (base, _) = url.rsplit_once('/').unwrap();
    let config = orrery_meta::PostgresConfig {
        url: format!("{base}/{name}").into(),
        max_connections: 2,
        acquire_timeout: std::time::Duration::from_secs(5),
    };
    let pool = orrery_meta::connect(&config).await.unwrap();
    // Twice, and concurrently: every process may migrate at startup.
    let (first, second) = tokio::join!(orrery_meta::migrate(&pool), orrery_meta::migrate(&pool));
    first.unwrap();
    second.unwrap();
    orrery_meta::migrate(&pool).await.unwrap();
    let applied: i64 = sqlx::query_scalar("SELECT count(*) FROM _sqlx_migrations WHERE success")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(applied, i64::try_from(MIGRATOR.iter().count()).unwrap());
    pool.close().await;

    sqlx::query(AssertSqlSafe(format!(
        "DROP DATABASE IF EXISTS {name} WITH (FORCE)"
    )))
    .execute(&admin)
    .await
    .unwrap();
    admin.close().await;
}
