//! Crash points around deletion (data model 12.1): the real `orrery` binary
//! killed with SIGKILL at each point, against real Postgres and ClickHouse,
//! then started again, with a replay of the archive after each.
//!
//! Each point is reached with a row lock of the test: the server's work waits
//! on it, so the kill lands inside that work and not beside it.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::too_many_lines
)]

use std::collections::BTreeMap;
use std::net::TcpListener;
use std::process::Stdio;
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::{Duration, Instant};

use orrery_core::crypto::{LocalKeyWrapper, MasterKey};
use orrery_core::ids::{ProjectId, RunId, WorkspaceScope};
use orrery_core::job::{JobGrants, JobKind};
use orrery_core::time::Timestamp;
use orrery_meta::NewCredential;
use orrery_meta::testing::TestDatabase;
use orrery_queue::{Holder, JobQueue, LeaseRequest, NewJob, QueueConfig};
use orrery_storage::Storage as _;
use orrery_storage::testing::{TestClickHouse, config as clickhouse_config};
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio::process::{Child, Command};

const BINARY: &str = env!("CARGO_BIN_EXE_orrery");

/// The next port to try, unique among this binary's tests.
static NEXT_PORT: AtomicU16 = AtomicU16::new(27600);

/// A free port below the ephemeral range, where any outbound connection can
/// take one between two runs of the server.
fn free_port() -> u16 {
    loop {
        let port = NEXT_PORT.fetch_add(1, Ordering::Relaxed);
        assert!(port < 27999, "no free port");
        if TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
}

struct World {
    ch: TestClickHouse,
    pg: TestDatabase,
    scope: WorkspaceScope,
    blob: tempfile::TempDir,
    port: u16,
    grpc_port: u16,
}

impl World {
    async fn new() -> Self {
        let ch = TestClickHouse::create().await;
        let pg = TestDatabase::create().await;
        let tenant = pg.meta.ensure_local_tenant().await.unwrap();
        #[allow(clippy::disallowed_methods)]
        let scope = tenant.workspace.scope();
        Self {
            ch,
            pg,
            scope,
            blob: tempfile::tempdir().unwrap(),
            port: free_port(),
            grpc_port: free_port(),
        }
    }

    fn command(&self, database: &str) -> Command {
        let clickhouse = clickhouse_config(database);
        let mut command = Command::new(BINARY);
        command
            .env("ORRERY_DATABASE_URL", self.pg.config.url.expose())
            .env("ORRERY_CLICKHOUSE_URL", &clickhouse.url)
            .env("ORRERY_CLICKHOUSE_USER", &clickhouse.user)
            .env("ORRERY_CLICKHOUSE_PASSWORD", clickhouse.password.expose())
            .env("ORRERY_CLICKHOUSE_DATABASE", database)
            .env(
                "ORRERY_BLOB_URL",
                format!("file://{}/", self.blob.path().display()),
            )
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        command
    }

    async fn start(&self) -> Child {
        self.serve(self.command(&self.ch.name)).await
    }

    /// Starts a server that archives as node `node`: within a receive hour,
    /// replay reads the nodes in name order.
    async fn start_as(&self, node: &str) -> Child {
        let mut command = self.command(&self.ch.name);
        command.env("HOSTNAME", node);
        self.serve(command).await
    }

    async fn serve(&self, mut command: Command) -> Child {
        command.args([
            "--role",
            "all",
            "--listen",
            &format!("127.0.0.1:{}", self.port),
            "--otlp-grpc-listen",
            &format!("127.0.0.1:{}", self.grpc_port),
        ]);
        let child = command.spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            if call(self.port, "GET", "/healthz", None).await.is_ok() {
                return child;
            }
            assert!(Instant::now() < deadline, "orrery did not start");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    fn pool(&self) -> &PgPool {
        self.pg.meta.pool()
    }

    /// A LangSmith batch; waits for its acknowledgement.
    async fn batch(&self, body: &Value) {
        let (status, answer) = call(self.port, "POST", "/langsmith/runs/batch", Some(body))
            .await
            .unwrap();
        assert_eq!(status, 202, "{answer}");
    }

    /// An open run of project `name`.
    async fn open_run(&self, name: &str) -> (RunId, ProjectId) {
        let id = RunId::new_v7();
        let start = Timestamp::now().saturating_add_micros(-5_000_000);
        let run = json!({"id": id, "trace_id": id, "name": "open", "run_type": "chain",
            "start_time": start, "session_name": name});
        self.batch(&json!({"post": [run]})).await;
        let projects = self.pg.meta.projects();
        let project = projects.get_by_name(&self.scope, name).await.unwrap();
        (id, project.unwrap().id)
    }

    /// Replays the archive into a fresh database: what it reports.
    async fn replay(&self) -> Value {
        let (fresh, report) = self.replay_into_fresh().await;
        fresh.drop().await;
        report
    }

    /// Replays the archive into a fresh database: that database, to read
    /// what the replay wrote, and what it reports.
    async fn replay_into_fresh(&self) -> (TestClickHouse, Value) {
        let fresh = TestClickHouse::create().await;
        let output = self
            .command(&fresh.name)
            .arg("replay")
            .stdout(Stdio::piped())
            .output()
            .await
            .unwrap();
        assert!(output.status.success());
        let summary: Value = serde_json::from_slice(&output.stdout).unwrap();
        let workspace = self.scope.workspace_id().to_string();
        let report = summary["workspaces"][&workspace].clone();
        // A workspace without an archive has nothing to report.
        assert!(
            report.is_null() || report["failed"] == json!({}),
            "{summary}"
        );
        (fresh, report)
    }

    async fn drop(self) {
        self.ch.drop().await;
        self.pg.drop().await;
    }
}

/// One HTTP/1.1 exchange: the status and the JSON answer (`null` without one).
async fn call(
    port: u16,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> std::io::Result<(u16, Value)> {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await?;
    let payload = body.map_or_else(String::new, Value::to_string);
    let head = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}",
        payload.len()
    );
    stream.write_all(head.as_bytes()).await?;
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).await?;
    let text = String::from_utf8_lossy(&answer);
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .ok_or_else(|| std::io::Error::other("no status line"))?;
    let json = text
        .split_once("\r\n\r\n")
        .and_then(|(_, body)| serde_json::from_str(body).ok())
        .unwrap_or(Value::Null);
    Ok((status, json))
}

/// Waits until a backend of `pool`'s database waits for a lock, running a
/// statement that contains `needle`.
async fn blocked_on(pool: &PgPool, needle: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() \
             AND wait_event_type = 'Lock' AND query LIKE '%' || $1 || '%'",
        )
        .bind(needle)
        .fetch_one(pool)
        .await
        .unwrap();
        if waiting > 0 {
            return;
        }
        assert!(Instant::now() < deadline, "nothing waits on {needle}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A code evaluator and a rule of it on `project`, with a running backfill.
async fn rule_with_backfill(w: &World, project: ProjectId) -> String {
    let body = json!({"name": "kill-point", "kind": "code", "feedback_keys": ["score"],
        "config": {"source": "def evaluate(run, example):\n    return {'score': 1}\n"}});
    let (status, evaluator) = call(w.port, "POST", "/api/v1/evaluators", Some(&body))
        .await
        .unwrap();
    assert_eq!(status, 201, "{evaluator}");
    let body = json!({"name": "kill-point", "evaluator_id": evaluator["id"],
        "target_kind": "project", "project_id": project});
    let (status, rule) = call(w.port, "POST", "/api/v1/evaluator-rules", Some(&body))
        .await
        .unwrap();
    assert_eq!(status, 201, "{rule}");
    let id = rule["id"].as_str().unwrap().to_owned();
    let range = json!({"start_time": Timestamp::now().saturating_add_micros(-3_600_000_000)});
    let uri = format!("/api/v1/evaluator-rules/{id}/backfill");
    let (status, started) = call(w.port, "POST", &uri, Some(&range)).await.unwrap();
    assert_eq!(status, 202, "{started}");
    id
}

/// The rule's state as a client reads it.
async fn rule_state(w: &World, id: &str) -> Value {
    let uri = format!("/api/v1/evaluator-rules/{id}");
    call(w.port, "GET", &uri, None).await.unwrap().1
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_server_killed_inside_a_delete_leaves_the_deletion_whole_or_absent() {
    let w = World::new().await;
    let mut server = w.start().await;
    let (_, project) = w.open_run("killed-delete").await;
    let rule = rule_with_backfill(&w, project).await;

    // The server's UPDATE waits on the test's lock: that is inside the
    // deletion, before its commit.
    let mut lock = w.pool().begin().await.unwrap();
    sqlx::query("SELECT 1 FROM projects WHERE id = $1 FOR UPDATE")
        .bind(project.as_uuid())
        .execute(&mut *lock)
        .await
        .unwrap();
    let (port, uri) = (w.port, format!("/api/v1/projects/{project}"));
    let deleting = {
        let uri = uri.clone();
        tokio::spawn(async move { call(port, "DELETE", &uri, None).await })
    };
    blocked_on(w.pool(), "UPDATE projects").await;
    server.kill().await.unwrap();
    assert!(
        deleting.await.unwrap().is_err(),
        "an answer from a dead server"
    );
    lock.rollback().await.unwrap();

    // The client never got an answer, so it asks again.
    let _server = w.start().await;
    let (status, _) = call(w.port, "DELETE", &uri, None).await.unwrap();
    assert!(matches!(status, 204 | 404), "{status}");
    let state = rule_state(&w, &rule).await;
    assert_eq!(state["enabled"], false, "{state}");
    assert_eq!(state["backfill"]["status"], "done", "{state}");
    assert_eq!(
        state["backfill"]["stop_reason"], "target_deleted",
        "{state}"
    );
    w.replay().await;
    w.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_delete_whose_acknowledgement_was_lost_repeats_without_a_second_effect() {
    let w = World::new().await;
    let mut server = w.start().await;
    let (run, project) = w.open_run("lost-ack").await;
    let rule = rule_with_backfill(&w, project).await;
    let uri = format!("/api/v1/projects/{project}");
    assert_eq!(call(w.port, "DELETE", &uri, None).await.unwrap().0, 204);
    let once = rule_state(&w, &rule).await;
    // The answer never reached the client, and the server dies.
    server.kill().await.unwrap();

    let _server = w.start().await;
    assert_eq!(call(w.port, "DELETE", &uri, None).await.unwrap().0, 404);
    assert_eq!(rule_state(&w, &rule).await, once);
    let (status, _) = call(w.port, "GET", &format!("/api/v1/runs/{run}"), None)
        .await
        .unwrap();
    assert_eq!(status, 200, "the run stays readable by id");
    w.replay().await;
    w.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_patch_after_the_server_restarts_still_finds_its_tombstone() {
    let w = World::new().await;
    let mut server = w.start_as("zzz-create").await;
    let (run, project) = w.open_run("restarted").await;
    let read = format!("/api/v1/runs/{run}");
    let (_, open) = call(w.port, "GET", &read, None).await.unwrap();
    let uri = format!("/api/v1/projects/{project}");
    assert_eq!(call(w.port, "DELETE", &uri, None).await.unwrap().0, 204);
    server.kill().await.unwrap();

    // Neither the identity nor the name is cached in the new process.
    let _server = w.start_as("aaa-patch").await;
    let patch = json!({"patch": [{"id": run, "trace_id": open["trace_id"],
        "dotted_order": open["dotted_order"], "session_name": "restarted",
        "end_time": Timestamp::now(), "outputs": {"late": true}}]});
    w.batch(&patch).await;
    let projects = w.pg.meta.projects();
    let found = projects.get_by_name(&w.scope, "restarted").await.unwrap();
    assert!(found.is_none(), "the name came back");
    let (_, stored) = call(w.port, "GET", &read, None).await.unwrap();
    assert_eq!(stored["status"], "success", "{stored}");
    assert_eq!(stored["project_id"], json!(project));

    // The name lives again. Two processes wrote the archive and the patch's
    // replays first, where it resolves to this project: the refused create
    // must still take it along.
    let (reborn_run, reborn) = w.open_run("restarted").await;
    assert_ne!(reborn, project);
    let (fresh, report) = w.replay_into_fresh().await;
    assert_eq!(report["records"], 3, "{report}");
    assert_eq!(report["skipped"]["project deleted since"], 1, "{report}");
    let replayed = fresh.storage.get_run(&w.scope, run, None).await.unwrap();
    assert_eq!(replayed, None, "{report}");
    let replayed = fresh.storage.get_run(&w.scope, reborn_run, None).await;
    assert_eq!(replayed.unwrap().unwrap().summary.project_id, reborn);
    fresh.drop().await;
    w.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_worker_killed_between_lease_and_complete_ends_by_the_fence() {
    let w = World::new().await;
    let _server = w.start().await;
    let (run, project) = w.open_run("killed-worker").await;
    let rule = rule_with_backfill(&w, project).await;
    let queue = JobQueue::new(w.pool().clone(), QueueConfig::default());
    let mut job = NewJob::new(JobKind::new("evaluate_run").unwrap(), "killed-worker");
    job.rule_id = Some(rule.parse().unwrap());
    job.grants = JobGrants {
        runs: vec![run],
        feedback_runs: vec![run],
        ..JobGrants::default()
    };
    queue.enqueue(&w.scope, &[job]).await.unwrap();
    let leased = queue
        .lease(&LeaseRequest {
            holder: Holder::new("token", "worker").unwrap(),
            kinds: vec![JobKind::new("evaluate_run").unwrap()],
            max_jobs: 1,
            lease_for: Duration::from_secs(60),
            wait: Duration::ZERO,
        })
        .await
        .unwrap();
    let id = leased[0].job.id;

    // The worker is gone: it never reports, and its lease runs out.
    let uri = format!("/api/v1/projects/{project}");
    assert_eq!(call(w.port, "DELETE", &uri, None).await.unwrap().0, 204);
    queue.expire_lease(id).await;
    let deadline = Instant::now() + Duration::from_secs(30);
    let job = loop {
        let job = queue.get(&w.scope, id).await.unwrap().unwrap();
        if job.finished_at.is_some() {
            break job;
        }
        assert!(Instant::now() < deadline, "the reaper left {job:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    // Terminal, not retried: its dependency is deleted.
    assert_eq!(job.status, orrery_core::job::JobStatus::Failed);
    assert_eq!(job.last_error.as_deref(), Some("project_deleted"));
    w.replay().await;
    w.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_runner_tick_killed_mid_transaction_leaves_the_experiment_to_the_next_one() {
    let w = World::new().await;
    let workspace = w.scope.workspace_id().as_uuid();
    let dataset: uuid::Uuid = sqlx::query_scalar(
        "INSERT INTO datasets (workspace_id, name) VALUES ($1, 'd') RETURNING id",
    )
    .bind(workspace)
    .fetch_one(w.pool())
    .await
    .unwrap();
    let project: uuid::Uuid = sqlx::query_scalar(
        "INSERT INTO projects (workspace_id, name, kind, reference_dataset_id) \
         VALUES ($1, 'ticked', 'experiment', $2) RETURNING id",
    )
    .bind(workspace)
    .bind(dataset)
    .fetch_one(w.pool())
    .await
    .unwrap();
    let keys = LocalKeyWrapper::new(MasterKey::new(&[1; 32]).unwrap(), Vec::new());
    let credential =
        w.pg.meta
            .provider_credentials()
            .create(
                &w.scope,
                NewCredential {
                    name: "ticked".to_owned(),
                    base_url: "https://provider.example/v1".to_owned(),
                    default_model: None,
                    extra_headers: BTreeMap::new(),
                    requests_per_minute: None,
                    tokens_per_minute: None,
                    api_key: "fake-local-test-key".to_owned().into(),
                },
                &keys,
            )
            .await
            .unwrap();
    let target = json!({"kind": "chat_completion", "provider_credential_id": credential.id,
        "model": "fake", "messages": [{"role": "user", "content": "{{inputs.q}}"}]});
    sqlx::query(
        "INSERT INTO experiment_runners (project_id, workspace_id, dataset_id, dataset_version, \
             target, repetitions, max_concurrency, planned_runs) \
         VALUES ($1, $2, $3, 1, $4, 1, 1, 1)",
    )
    .bind(project)
    .bind(workspace)
    .bind(dataset)
    .bind(target.to_string())
    .execute(w.pool())
    .await
    .unwrap();
    // A tick locks the runner, then share-locks its dataset: the test's lock
    // stops the server's first tick there, inside the refill's transaction.
    let mut lock = w.pool().begin().await.unwrap();
    sqlx::query("SELECT 1 FROM datasets WHERE id = $1 FOR UPDATE")
        .bind(dataset)
        .execute(&mut *lock)
        .await
        .unwrap();
    let mut server = w.start().await;
    blocked_on(w.pool(), "FROM datasets").await;
    server.kill().await.unwrap();
    lock.rollback().await.unwrap();

    // The killed tick left nothing: the deletion and the next tick end it.
    let _server = w.start().await;
    let uri = format!("/api/v1/datasets/{dataset}");
    assert_eq!(call(w.port, "DELETE", &uri, None).await.unwrap().0, 204);
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let (state, reason): (String, Option<String>) = sqlx::query_as(
            "SELECT state, stop_reason FROM experiment_runners WHERE project_id = $1",
        )
        .bind(project)
        .fetch_one(w.pool())
        .await
        .unwrap();
        assert_eq!(reason.as_deref(), Some("dataset_deleted"));
        if state == "finished" {
            break;
        }
        assert!(Instant::now() < deadline, "the runner stayed {state}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    w.replay().await;
    w.drop().await;
}
