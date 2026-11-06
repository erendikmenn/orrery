//! Integration tests for the ClickHouse schema and its merge semantics.
//!
//! These run against the real ClickHouse from `deploy/docker-compose.yml`
//! (`just test-integration`). Each test applies the migrations to a fresh
//! database named `orrery_it_<uuid>` and drops it at the end.
//!
//! Connection settings: `ORRERY_CLICKHOUSE_URL`, `ORRERY_CLICKHOUSE_USER`,
//! `ORRERY_CLICKHOUSE_PASSWORD`, defaulting to `deploy/.env.example`.

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

use clickhouse::Client;
use orrery_storage::migrations::{MIGRATIONS, MigrationError, create_database, migrate};
use serde_json::{Map, Value, json};
use uuid::Uuid;

const PROJECT: &str = "0190f3a0-0000-7000-8000-000000000001";
const START: &str = "2026-10-27 10:00:00.000001";

fn env_or(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.to_owned())
}

fn base_client() -> Client {
    Client::default()
        .with_url(env_or("ORRERY_CLICKHOUSE_URL", "http://127.0.0.1:18123"))
        .with_user(env_or("ORRERY_CLICKHOUSE_USER", "orrery"))
        .with_password(env_or("ORRERY_CLICKHOUSE_PASSWORD", "orrery-dev"))
        .with_database("default")
        .with_setting("output_format_json_quote_64bit_integers", "0")
}

/// A fresh database with every migration applied.
struct TestDb {
    name: String,
    client: Client,
}

impl TestDb {
    async fn new() -> Self {
        let name = format!("orrery_it_{}", Uuid::new_v4().simple());
        create_database(&base_client(), &name).await.unwrap();
        let client = base_client().with_database(name.clone());
        let report = migrate(&client).await.unwrap();
        assert_eq!(report.applied.len(), MIGRATIONS.len());
        Self { name, client }
    }

    async fn drop(self) {
        base_client()
            .query_raw(&format!("DROP DATABASE IF EXISTS {}", self.name))
            .execute()
            .await
            .unwrap();
    }

    /// Inserts rows into `table` as one INSERT, so they form one part.
    async fn insert(&self, table: &str, rows: &[Value]) {
        let body: Vec<String> = rows.iter().map(Value::to_string).collect();
        self.client
            .query_raw(&format!(
                "INSERT INTO {table} FORMAT JSONEachRow\n{}",
                body.join("\n")
            ))
            .execute()
            .await
            .unwrap();
    }

    /// Inserts each event with its own INSERT, so each event is its own part
    /// and the merge happens across parts, as with real ingest batches.
    async fn insert_events(&self, events: &[Ev]) {
        for event in events {
            self.insert("run_events", std::slice::from_ref(&event.0))
                .await;
        }
    }

    async fn rows(&self, sql: &str, params: &[(&str, String)]) -> Vec<Value> {
        let mut query = self.client.query_raw(sql);
        for (name, value) in params {
            query = query.param(name, value);
        }
        let bytes = query
            .fetch_bytes("JSONEachRow")
            .unwrap()
            .collect()
            .await
            .unwrap();
        std::str::from_utf8(&bytes)
            .unwrap()
            .lines()
            .filter(|line| !line.is_empty())
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    /// The merged state of one run from `runs_merged`, or `None`.
    async fn run(&self, workspace: Uuid, run: Uuid) -> Option<Value> {
        let mut rows = self
            .rows(
                "SELECT name, run_type, status, is_root, parent_run_id, end_time, latency_ms, \
                 tags, metadata, thread_id, inputs_preview, outputs_preview, error_preview, \
                 total_tokens, toString(total_cost) AS total_cost, has_start, event_count, \
                 last_heartbeat_at \
                 FROM runs_merged(workspace_id = {ws:UUID}) WHERE run_id = {run:UUID}",
                &[("ws", workspace.to_string()), ("run", run.to_string())],
            )
            .await;
        assert!(rows.len() <= 1, "one run must merge to one row: {rows:?}");
        rows.pop()
    }

    /// The merged state of one run from `trace_runs` (full payloads).
    async fn trace_run(&self, workspace: Uuid, trace: Uuid, run: Uuid) -> Option<Value> {
        let mut rows = self
            .rows(
                "SELECT name, status, inputs, inputs_ref, outputs, outputs_ref, tags, \
                 event_count FROM trace_runs(workspace_id = {ws:UUID}, trace_id = {trace:UUID}) \
                 WHERE run_id = {run:UUID}",
                &[
                    ("ws", workspace.to_string()),
                    ("trace", trace.to_string()),
                    ("run", run.to_string()),
                ],
            )
            .await;
        assert!(rows.len() <= 1, "one run must merge to one row: {rows:?}");
        rows.pop()
    }
}

impl TestDb {
    /// Asserts that `runs_merged` (lists) and `trace_runs` (trace view)
    /// derive the same fields for every run of a trace.
    async fn assert_views_agree(&self, workspace: Uuid, trace: Uuid, label: &str) {
        let derived = "run_id, status, is_root, latency_ms, has_start, event_count, \
            first_event_time, last_event_time, first_received_at, last_received_at, \
            last_heartbeat_at, last_heartbeat_received_at";
        let params = [("ws", workspace.to_string()), ("trace", trace.to_string())];
        let from_lists = self
            .rows(
                &format!(
                    "SELECT {derived} FROM runs_merged(workspace_id = {{ws:UUID}}) \
                     WHERE trace_id = {{trace:UUID}} ORDER BY run_id"
                ),
                &params,
            )
            .await;
        let from_trace = self
            .rows(
                &format!(
                    "SELECT {derived} FROM trace_runs(workspace_id = {{ws:UUID}}, \
                     trace_id = {{trace:UUID}}) ORDER BY run_id"
                ),
                &params,
            )
            .await;
        assert!(!from_lists.is_empty(), "{label}: no runs in trace {trace}");
        assert_eq!(from_lists, from_trace, "{label}: workspace {workspace}");
    }
}

/// One `run_events` row under construction.
#[derive(Clone, Debug)]
struct Ev(Value);

/// An event of run `run` (which is also its trace) in `workspace`.
fn ev(workspace: Uuid, run: Uuid, kind: &str, event_time: &str, seq: u64) -> Ev {
    Ev(json!({
        "workspace_id": workspace,
        "project_id": PROJECT,
        "trace_id": run,
        "run_id": run,
        "start_time": START,
        "event_id": Uuid::new_v4(),
        "seq": seq,
        "kind": kind,
        "event_time": event_time,
        "received_at": event_time,
        "source": "langsmith",
        "request_id": Uuid::new_v4(),
    }))
}

impl Ev {
    fn set(mut self, field: &str, value: impl Into<Value>) -> Self {
        self.obj().insert(field.to_owned(), value.into());
        self
    }

    fn tags(self, tags: &[&str]) -> Self {
        self.set("tags", json!(tags)).set("tags_set", 1)
    }

    fn metadata(self, metadata: Value) -> Self {
        self.set("metadata", metadata).set("metadata_set", 1)
    }

    fn obj(&mut self) -> &mut Map<String, Value> {
        self.0.as_object_mut().unwrap()
    }
}

fn get<'a>(row: &'a Value, field: &str) -> &'a Value {
    row.get(field)
        .unwrap_or_else(|| panic!("missing {field} in {row}"))
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn migrations_apply_once_and_reject_edited_history() {
    let db = TestDb::new().await;

    let tables = db
        .rows(
            "SELECT name, engine FROM system.tables WHERE database = {db:String} ORDER BY name",
            &[("db", db.name.clone())],
        )
        .await;
    let names: Vec<&str> = tables
        .iter()
        .map(|t| get(t, "name").as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "feedback_v2",
            "orrery_schema_migrations",
            "run_attachments",
            "run_events",
            "runs",
            "runs_changed",
            "runs_changed_in",
            "runs_merged",
            "runs_mv",
            "trace_runs",
            "traces_runs",
        ]
    );

    // Re-running is a no-op.
    let again = migrate(&db.client).await.unwrap();
    assert!(again.applied.is_empty());
    assert_eq!(again.already_applied.len(), MIGRATIONS.len());

    // The text indexes exist on the payload columns.
    let indexes = db
        .rows(
            "SELECT name FROM system.data_skipping_indices \
             WHERE database = {db:String} AND table = 'run_events' AND type = 'text' ORDER BY name",
            &[("db", db.name.clone())],
        )
        .await;
    assert_eq!(
        indexes,
        [
            json!({"name": "idx_error_text"}),
            json!({"name": "idx_inputs_text"}),
            json!({"name": "idx_outputs_text"}),
        ]
    );

    // An applied migration whose recorded checksum differs is refused.
    db.client
        .query_raw(
            "INSERT INTO orrery_schema_migrations (version, name, checksum, applied_at) \
             VALUES (1, 'run_events', 'edited', now64(3) + 1)",
        )
        .execute()
        .await
        .unwrap();
    let err = migrate(&db.client).await.unwrap_err();
    assert!(
        matches!(err, MigrationError::ChecksumMismatch { version: 1, .. }),
        "{err}"
    );

    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn open_run_is_visible_and_end_before_start_merges() {
    let db = TestDb::new().await;
    let ws = Uuid::new_v4();

    // An open run (start only) is visible as pending.
    let open = Uuid::new_v4();
    db.insert_events(&[ev(ws, open, "start", START, 1)
        .set("name", "open")
        .set("run_type", "chain")])
        .await;
    let row = db.run(ws, open).await.unwrap();
    assert_eq!(get(&row, "status"), "pending");
    assert_eq!(get(&row, "end_time"), &Value::Null);
    assert_eq!(get(&row, "latency_ms"), &Value::Null);

    // The end event arrives before the start event.
    let run = Uuid::new_v4();
    let end = ev(ws, run, "end", "2026-10-27 10:00:05.000000", 20)
        .set("end_time", "2026-10-27 10:00:05.000000")
        .set("outputs", r#"{"answer":"42"}"#)
        .set("total_tokens", 7)
        .set("total_cost", "0.000123");
    db.insert_events(std::slice::from_ref(&end)).await;
    let row = db.run(ws, run).await.unwrap();
    assert_eq!(get(&row, "status"), "success");
    assert_eq!(get(&row, "has_start"), 0);
    assert_eq!(get(&row, "name"), &Value::Null);

    let start = ev(ws, run, "start", START, 10)
        .set("name", "agent")
        .set("run_type", "chain")
        .set("inputs", r#"{"question":"6*7"}"#)
        .tags(&["a"])
        .metadata(json!({"thread_id": "t-1"}))
        .set("thread_id", "t-1");
    db.insert_events(&[start]).await;

    let row = db.run(ws, run).await.unwrap();
    assert_eq!(get(&row, "name"), "agent");
    assert_eq!(get(&row, "run_type"), "chain");
    assert_eq!(get(&row, "status"), "success");
    assert_eq!(get(&row, "is_root"), 1);
    assert_eq!(get(&row, "end_time"), "2026-10-27 10:00:05.000000");
    assert_eq!(get(&row, "latency_ms"), 4999.999);
    assert_eq!(get(&row, "inputs_preview"), r#"{"question":"6*7"}"#);
    assert_eq!(get(&row, "outputs_preview"), r#"{"answer":"42"}"#);
    assert_eq!(get(&row, "tags"), &json!(["a"]));
    assert_eq!(get(&row, "thread_id"), "t-1");
    assert_eq!(get(&row, "total_tokens"), 7);
    assert_eq!(get(&row, "total_cost"), "0.000123");
    assert_eq!(get(&row, "has_start"), 1);
    assert_eq!(get(&row, "event_count"), 2);

    // The trace view merges the same way and returns full payloads.
    let detail = db.trace_run(ws, run, run).await.unwrap();
    assert_eq!(get(&detail, "name"), "agent");
    assert_eq!(get(&detail, "status"), "success");
    assert_eq!(get(&detail, "outputs"), r#"{"answer":"42"}"#);

    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn duplicates_and_retries_are_idempotent() {
    let db = TestDb::new().await;
    let ws = Uuid::new_v4();
    let run = Uuid::new_v4();

    let start = ev(ws, run, "start", START, 1)
        .set("name", "dup")
        .set("inputs", r#"{"x":1}"#)
        .tags(&["t"]);
    // The identical event delivered twice (an archive replay: same event_id
    // and seq), then a client retry of the same operation (new request, so
    // new event_id and seq, same values).
    let retry = start
        .clone()
        .set("event_id", Uuid::new_v4().to_string())
        .set("seq", 2);
    db.insert_events(&[start.clone(), start.clone(), retry])
        .await;

    let row = db.run(ws, run).await.unwrap();
    assert_eq!(get(&row, "name"), "dup");
    assert_eq!(get(&row, "inputs_preview"), r#"{"x":1}"#);
    assert_eq!(get(&row, "tags"), &json!(["t"]));
    assert_eq!(get(&row, "status"), "pending");
    assert_eq!(get(&row, "event_count"), 3);

    // Duplicates inside one insert block merge the same way.
    let run2 = Uuid::new_v4();
    let s2 = ev(ws, run2, "start", START, 1).set("name", "block");
    db.insert("run_events", &[s2.0.clone(), s2.0.clone()]).await;
    let row = db.run(ws, run2).await.unwrap();
    assert_eq!(get(&row, "name"), "block");

    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn nulls_never_overwrite_and_explicit_empty_values_do() {
    let db = TestDb::new().await;
    let ws = Uuid::new_v4();
    let run = Uuid::new_v4();

    db.insert_events(&[
        ev(ws, run, "start", START, 1)
            .set("name", "keep-me")
            .set("inputs", r#"{"q":"hi"}"#)
            .tags(&["a", "b"])
            .metadata(json!({"k": "v"}))
            .set("thread_id", "t-9")
            .set("prompt_tokens", 3),
        // A later update that provides nothing: every field NULL / unset.
        ev(ws, run, "update", "2026-10-27 10:00:01.000000", 2),
        // A later update with explicit nulls in JSON is the same as absent.
        ev(ws, run, "update", "2026-10-27 10:00:02.000000", 3)
            .set("name", Value::Null)
            .set("inputs", Value::Null)
            .set("prompt_tokens", Value::Null),
    ])
    .await;

    let row = db.run(ws, run).await.unwrap();
    assert_eq!(get(&row, "name"), "keep-me");
    assert_eq!(get(&row, "inputs_preview"), r#"{"q":"hi"}"#);
    assert_eq!(get(&row, "tags"), &json!(["a", "b"]));
    assert_eq!(get(&row, "metadata"), &json!({"k": "v"}));
    assert_eq!(get(&row, "thread_id"), "t-9");

    // An explicitly provided empty value is a value: it replaces the old one.
    db.insert_events(&[ev(ws, run, "update", "2026-10-27 10:00:03.000000", 4)
        .tags(&[])
        .metadata(json!({}))
        .set("name", "")])
        .await;
    let row = db.run(ws, run).await.unwrap();
    assert_eq!(get(&row, "tags"), &json!([]));
    assert_eq!(get(&row, "metadata"), &json!({}));
    assert_eq!(get(&row, "name"), "");
    assert_eq!(get(&row, "inputs_preview"), r#"{"q":"hi"}"#);

    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn update_after_end_applies_and_end_time_orders_corrections() {
    let db = TestDb::new().await;
    let ws = Uuid::new_v4();
    let run = Uuid::new_v4();

    db.insert_events(&[
        ev(ws, run, "start", START, 1).set("name", "llm-call"),
        ev(ws, run, "end", "2026-10-27 10:00:05.000000", 2)
            .set("end_time", "2026-10-27 10:00:05.000000")
            .set("outputs", r#"{"text":"done"}"#),
        // Late token usage after the end (an update without end_time is
        // ordered by its receive time).
        ev(ws, run, "update", "2026-10-27 10:00:09.000000", 3)
            .set("total_tokens", 120)
            .metadata(json!({"late": "yes"})),
    ])
    .await;
    let row = db.run(ws, run).await.unwrap();
    assert_eq!(get(&row, "status"), "success");
    assert_eq!(get(&row, "end_time"), "2026-10-27 10:00:05.000000");
    assert_eq!(get(&row, "total_tokens"), 120);
    assert_eq!(get(&row, "metadata"), &json!({"late": "yes"}));
    assert_eq!(get(&row, "outputs_preview"), r#"{"text":"done"}"#);

    // A second end is ordered by its own end_time (data-model 5.2): a
    // correction to a later end time wins, and an error set with it flips
    // the status after a successful end.
    db.insert_events(&[ev(ws, run, "end", "2026-10-27 10:00:06.000000", 4)
        .set("end_time", "2026-10-27 10:00:06.000000")
        .set("error", "Timeout: upstream")])
        .await;
    let row = db.run(ws, run).await.unwrap();
    assert_eq!(get(&row, "end_time"), "2026-10-27 10:00:06.000000");
    assert_eq!(get(&row, "status"), "error");
    assert_eq!(get(&row, "error_preview"), "Timeout: upstream");

    // A correction to an earlier end time loses to the stored end, even
    // with a greater seq.
    db.insert_events(&[ev(ws, run, "end", "2026-10-27 10:00:04.000000", 5)
        .set("end_time", "2026-10-27 10:00:04.000000")])
        .await;
    let row = db.run(ws, run).await.unwrap();
    assert_eq!(get(&row, "end_time"), "2026-10-27 10:00:06.000000");

    // A heartbeat is recorded without changing fields.
    db.insert_events(&[ev(ws, run, "heartbeat", "2026-10-27 10:00:11.000000", 6)])
        .await;
    let row = db.run(ws, run).await.unwrap();
    assert_eq!(get(&row, "last_heartbeat_at"), "2026-10-27 10:00:11.000000");
    assert_eq!(get(&row, "name"), "llm-call");

    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn heartbeat_snapshots_never_override_other_events() {
    let db = TestDb::new().await;
    let ws = Uuid::new_v4();
    let run = Uuid::new_v4();

    // A long-running run: heartbeats carry partial snapshots, and the
    // latest snapshot shows while nothing else provides those fields.
    db.insert_events(&[
        ev(ws, run, "start", START, 1).set("name", "worker"),
        ev(ws, run, "heartbeat", "2026-10-27 11:00:00.000000", 2)
            .set("outputs", r#"{"result":"partial 1"}"#)
            .set("total_tokens", 100),
        ev(ws, run, "heartbeat", "2026-10-27 11:30:00.000000", 3)
            .set("outputs", r#"{"result":"partial 2"}"#)
            .set("total_tokens", 300),
    ])
    .await;
    let row = db.run(ws, run).await.unwrap();
    assert_eq!(get(&row, "status"), "pending");
    assert_eq!(get(&row, "outputs_preview"), r#"{"result":"partial 2"}"#);
    assert_eq!(get(&row, "total_tokens"), 300);

    // The end, then a heartbeat stamped after it by a timer racing the end:
    // the snapshot must not replace the final outputs or usage.
    db.insert_events(&[
        ev(ws, run, "end", "2026-10-27 12:00:00.000000", 4)
            .set("end_time", "2026-10-27 12:00:00.000000")
            .set("outputs", r#"{"result":"FINAL"}"#)
            .set("total_tokens", 1000),
        ev(ws, run, "heartbeat", "2026-10-27 12:00:00.010000", 5)
            .set("outputs", r#"{"result":"partial so far"}"#)
            .set("total_tokens", 640),
    ])
    .await;
    for label in ["before merges", "after OPTIMIZE FINAL"] {
        let row = db.run(ws, run).await.unwrap();
        assert_eq!(get(&row, "status"), "success", "{label}");
        assert_eq!(
            get(&row, "outputs_preview"),
            r#"{"result":"FINAL"}"#,
            "{label}"
        );
        assert_eq!(get(&row, "total_tokens"), 1000, "{label}");
        assert_eq!(
            get(&row, "last_heartbeat_at"),
            "2026-10-27 12:00:00.010000",
            "{label}"
        );
        let detail = db.trace_run(ws, run, run).await.unwrap();
        assert_eq!(get(&detail, "outputs"), r#"{"result":"FINAL"}"#, "{label}");
        db.client
            .query_raw("OPTIMIZE TABLE runs FINAL")
            .execute()
            .await
            .unwrap();
    }

    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn zombie_detection_uses_the_heartbeat_receive_time() {
    let db = TestDb::new().await;
    let ws = Uuid::new_v4();
    let run = Uuid::new_v4();

    // A producer whose clock runs 3 minutes behind sends a heartbeat that the
    // server receives at 10:30:00. Zombie detection compares the server's
    // receive time with now(), so this run is not stale; the producer's time
    // is kept for display only.
    db.insert_events(&[
        ev(ws, run, "start", START, 1).set("name", "worker"),
        ev(ws, run, "heartbeat", "2026-10-27 10:27:00.000000", 2)
            .set("received_at", "2026-10-27 10:30:00.000000"),
        ev(ws, run, "heartbeat", "2026-10-27 10:26:00.000000", 3)
            .set("received_at", "2026-10-27 10:29:00.000000"),
    ])
    .await;
    let expected = json!({
        "last_heartbeat_at": "2026-10-27 10:27:00.000000",
        "last_heartbeat_received_at": "2026-10-27 10:30:00.000000",
    });
    let params = [("ws", ws.to_string()), ("run", run.to_string())];
    let merged = db
        .rows(
            "SELECT last_heartbeat_at, last_heartbeat_received_at \
             FROM runs_merged(workspace_id = {ws:UUID}) WHERE run_id = {run:UUID}",
            &params,
        )
        .await;
    assert_eq!(merged, std::slice::from_ref(&expected));
    let detail = db
        .rows(
            "SELECT last_heartbeat_at, last_heartbeat_received_at \
             FROM trace_runs(workspace_id = {ws:UUID}, trace_id = {run:UUID}) \
             WHERE run_id = {run:UUID}",
            &params,
        )
        .await;
    assert_eq!(detail, [expected]);

    // A run without heartbeats has neither.
    let quiet = Uuid::new_v4();
    db.insert_events(&[ev(ws, quiet, "start", START, 4)]).await;
    let rows = db
        .rows(
            "SELECT last_heartbeat_at, last_heartbeat_received_at \
             FROM runs_merged(workspace_id = {ws:UUID}) WHERE run_id = {run:UUID}",
            &[("ws", ws.to_string()), ("run", quiet.to_string())],
        )
        .await;
    assert_eq!(
        rows,
        [json!({"last_heartbeat_at": null, "last_heartbeat_received_at": null})]
    );

    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn end_wins_an_event_time_tie_with_start() {
    let db = TestDb::new().await;
    let ws = Uuid::new_v4();
    let run = Uuid::new_v4();

    // The JS SDK sends start_time with a counter as microseconds and
    // end_time in whole milliseconds, so a run that ends within the
    // millisecond it started has end_time < start_time. Its end event is
    // ordered no earlier than the start (data-model 5.2), so both events
    // have event_time = start_time; the end must win the tie for the fields
    // both send, even with a lower seq (separate requests, any order).
    let start_time = "2026-10-27 10:00:00.123001";
    let start = Ev(json!({
        "workspace_id": ws,
        "project_id": PROJECT,
        "trace_id": run,
        "run_id": run,
        "start_time": start_time,
        "event_id": Uuid::new_v4(),
        "seq": 9,
        "kind": "start",
        "event_time": start_time,
        "received_at": start_time,
        "source": "langsmith",
        "request_id": Uuid::new_v4(),
    }))
    .set("name", "js-run")
    .tags(&["start"]);
    let end = Ev(start.0.clone())
        .set("event_id", Uuid::new_v4().to_string())
        .set("seq", 3)
        .set("kind", "end")
        .set("end_time", "2026-10-27 10:00:00.123000")
        .tags(&["end"]);
    db.insert_events(&[end, start]).await;

    let row = db.run(ws, run).await.unwrap();
    assert_eq!(get(&row, "tags"), &json!(["end"]));
    assert_eq!(get(&row, "name"), "js-run");
    assert_eq!(get(&row, "status"), "success");
    // The end precedes the start by 1 µs; latency is clamped at 0.
    assert_eq!(get(&row, "latency_ms"), 0.0);

    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn same_event_time_ties_break_on_seq_then_event_id() {
    let db = TestDb::new().await;
    let ws = Uuid::new_v4();
    let t = "2026-10-27 10:00:01.000000";

    // Same event_time: the higher seq wins, whatever the insert order.
    let run = Uuid::new_v4();
    db.insert_events(&[
        ev(ws, run, "update", t, 7).set("name", "seq-7"),
        ev(ws, run, "update", t, 5).set("name", "seq-5"),
    ])
    .await;
    assert_eq!(get(&db.run(ws, run).await.unwrap(), "name"), "seq-7");

    // A later event_time beats a higher seq (seq only breaks ties).
    let run2 = Uuid::new_v4();
    db.insert_events(&[
        ev(ws, run2, "update", "2026-10-27 10:00:02.000000", 1).set("name", "later-time"),
        ev(ws, run2, "update", t, 99).set("name", "higher-seq"),
    ])
    .await;
    assert_eq!(get(&db.run(ws, run2).await.unwrap(), "name"), "later-time");

    // Same event_time and seq (two processes): the greater event_id wins.
    let run3 = Uuid::new_v4();
    let low = "00000000-0000-4000-8000-000000000001";
    let high = "ffffffff-0000-4000-8000-000000000001";
    db.insert_events(&[
        ev(ws, run3, "update", t, 3)
            .set("event_id", high)
            .set("name", "high-id"),
        ev(ws, run3, "update", t, 3)
            .set("event_id", low)
            .set("name", "low-id"),
    ])
    .await;
    assert_eq!(get(&db.run(ws, run3).await.unwrap(), "name"), "high-id");

    // Event ids compare as 16 bytes in RFC 9562 order. ClickHouse's own UUID
    // comparison orders these two the other way round.
    let run4 = Uuid::new_v4();
    let low = "00000000-0000-0000-0000-000000000002";
    let high = "00000000-0000-0001-0000-000000000001";
    for order in [[low, high], [high, low]] {
        let ws = Uuid::new_v4();
        db.insert_events(
            &order
                .iter()
                .map(|id| {
                    ev(ws, run4, "update", t, 3)
                        .set("event_id", *id)
                        .set("name", if *id == high { "high-id" } else { "low-id" })
                })
                .collect::<Vec<_>>(),
        )
        .await;
        assert_eq!(get(&db.run(ws, run4).await.unwrap(), "name"), "high-id");
        let detail = db.trace_run(ws, run4, run4).await.unwrap();
        assert_eq!(get(&detail, "name"), "high-id");
    }

    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn every_delivery_order_gives_the_same_state() {
    let db = TestDb::new().await;
    let run = Uuid::new_v4();
    let child = Uuid::new_v4();

    // A start, a partial update, an end and a late update; every permutation
    // is delivered to its own workspace, one part per event.
    let events = |ws: Uuid| {
        vec![
            ev(ws, run, "start", START, 1)
                .set("name", "root")
                .set("run_type", "chain")
                .set("inputs", r#"{"q":1}"#)
                .tags(&["v1"]),
            ev(ws, run, "update", "2026-10-27 10:00:01.000000", 2)
                .tags(&["v2"])
                .set("prompt_tokens", 10),
            ev(ws, run, "end", "2026-10-27 10:00:03.000000", 3)
                .set("end_time", "2026-10-27 10:00:03.000000")
                .set("outputs", r#"{"a":2}"#)
                .set("total_tokens", 30),
            ev(ws, run, "update", "2026-10-27 10:00:04.000000", 4)
                .metadata(json!({"score": "1"}))
                .set("total_tokens", 31),
        ]
    };
    let mut workspaces = Vec::new();
    for order in permutations(4) {
        let ws = Uuid::new_v4();
        let base = events(ws);
        let delivered: Vec<Ev> = order.iter().map(|&i| base[i].clone()).collect();
        db.insert_events(&delivered).await;
        // A child run in the same trace, so the trace view has two runs.
        db.insert_events(&[ev(ws, child, "end", "2026-10-27 10:00:02.000000", 9)
            .set("trace_id", run.to_string())
            .set("parent_run_id", run.to_string())
            .set("name", "child")
            .set("end_time", "2026-10-27 10:00:02.000000")])
            .await;
        workspaces.push(ws);
    }
    assert_eq!(workspaces.len(), 24);

    let expected = json!({
        "name": "root",
        "run_type": "chain",
        "status": "success",
        "is_root": 1,
        "parent_run_id": null,
        "end_time": "2026-10-27 10:00:03.000000",
        "latency_ms": 2999.999,
        "tags": ["v2"],
        "metadata": {"score": "1"},
        "thread_id": null,
        "inputs_preview": "{\"q\":1}",
        "outputs_preview": "{\"a\":2}",
        "error_preview": null,
        "total_tokens": 31,
        "total_cost": null,
        "has_start": 1,
        "event_count": 4,
        "last_heartbeat_at": null,
    });
    let check = |label: &'static str| {
        let db = &db;
        let workspaces = &workspaces;
        let expected = &expected;
        async move {
            for ws in workspaces {
                let row = db.run(*ws, run).await.unwrap();
                assert_eq!(&row, expected, "{label}: workspace {ws}");
                let child_row = db.run(*ws, child).await.unwrap();
                assert_eq!(get(&child_row, "is_root"), 0);
                let trace = db
                    .rows(
                        "SELECT run_id, name FROM trace_runs(workspace_id = {ws:UUID}, \
                         trace_id = {trace:UUID}) ORDER BY start_time, run_id",
                        &[("ws", ws.to_string()), ("trace", run.to_string())],
                    )
                    .await;
                assert_eq!(trace.len(), 2, "{label}: trace of workspace {ws}");
                db.assert_views_agree(*ws, run, label).await;
            }
        }
    };
    check("before background merges").await;

    // Background merges combine the aggregate states in some order; the
    // result must not change.
    db.client
        .query_raw("OPTIMIZE TABLE runs FINAL")
        .execute()
        .await
        .unwrap();
    db.client
        .query_raw("OPTIMIZE TABLE run_events FINAL")
        .execute()
        .await
        .unwrap();
    check("after OPTIMIZE FINAL").await;

    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn tenants_do_not_leak() {
    let db = TestDb::new().await;
    let ws_a = Uuid::new_v4();
    let ws_b = Uuid::new_v4();
    // The same client-supplied run id in two workspaces.
    let run = Uuid::new_v4();

    db.insert_events(&[
        ev(ws_a, run, "start", START, 1)
            .set("name", "a-run")
            .set("outputs", r#"{"secret":"alpha"}"#),
        ev(ws_b, run, "start", START, 2)
            .set("name", "b-run")
            .set("outputs", r#"{"secret":"bravo"}"#),
    ])
    .await;

    assert_eq!(get(&db.run(ws_a, run).await.unwrap(), "name"), "a-run");
    assert_eq!(get(&db.run(ws_b, run).await.unwrap(), "name"), "b-run");
    assert!(db.run(Uuid::new_v4(), run).await.is_none());

    let all_a = db
        .rows(
            "SELECT name FROM runs_merged(workspace_id = {ws:UUID})",
            &[("ws", ws_a.to_string())],
        )
        .await;
    assert_eq!(all_a, [json!({"name": "a-run"})]);

    let detail = db.trace_run(ws_a, run, run).await.unwrap();
    assert_eq!(get(&detail, "name"), "a-run");
    assert_eq!(get(&detail, "event_count"), 1);

    // Search is scoped too.
    let hits = db
        .rows(
            &format!(
                "SELECT DISTINCT run_id FROM run_events \
                 WHERE workspace_id = {{ws:UUID}} AND hasAnyTokens({}, {NEEDLE})",
                search_fold("outputs")
            ),
            &[("ws", ws_a.to_string()), ("q", "bravo".to_owned())],
        )
        .await;
    assert!(hits.is_empty(), "{hits:?}");

    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn offloaded_payloads_keep_pointer_and_preview_together() {
    let db = TestDb::new().await;
    let ws = Uuid::new_v4();
    let run = Uuid::new_v4();
    // The pointer format of docs/contracts/data-model.md section 8.2.
    let pointer = format!(
        "orrery-blob:v1:70000:{}:payloads/{ws}/2026/10/27/{run}/{}/inputs.json.zst",
        "ab".repeat(32),
        Uuid::new_v4()
    );

    db.insert_events(&[
        ev(ws, run, "start", START, 1)
            .set("inputs", r#"{"big":"aaaa"#)
            .set("inputs_ref", pointer.clone()),
        ev(ws, run, "end", "2026-10-27 10:00:01.000000", 2)
            .set("end_time", "2026-10-27 10:00:01.000000")
            .set("outputs", r#"{"small":true}"#),
    ])
    .await;
    let detail = db.trace_run(ws, run, run).await.unwrap();
    assert_eq!(get(&detail, "inputs"), r#"{"big":"aaaa"#);
    assert_eq!(get(&detail, "inputs_ref"), pointer.as_str());
    assert_eq!(get(&detail, "outputs_ref"), &Value::Null);

    // A later inline value replaces the offloaded one; its (absent) pointer
    // wins with it.
    db.insert_events(&[ev(ws, run, "update", "2026-10-27 10:00:02.000000", 3)
        .set("inputs", r#"{"big":"replaced"}"#)])
        .await;
    let detail = db.trace_run(ws, run, run).await.unwrap();
    assert_eq!(get(&detail, "inputs"), r#"{"big":"replaced"}"#);
    assert_eq!(get(&detail, "inputs_ref"), &Value::Null);

    db.drop().await;
}

/// The search fold of a payload column: the expression the text indexes on
/// `run_events` are built on (data-model 4.3). Queries must use it verbatim.
fn search_fold(column: &str) -> String {
    format!("lowerUTF8(replaceAll(replaceAll(ifNull({column}, ''), 'İ', 'I'), 'ı', 'i'))")
}

/// The search fold of the query parameter `q`, tokenized by the index's
/// tokenizer when passed to `hasAnyTokens` / `hasAllTokens` as a string.
const NEEDLE: &str = "lowerUTF8(replaceAll(replaceAll({q:String}, 'İ', 'I'), 'ı', 'i'))";

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
#[allow(
    clippy::invisible_characters,
    clippy::unicode_not_nfc,
    clippy::too_many_lines
)]
async fn full_text_search_is_case_insensitive_and_uses_the_index() {
    let db = TestDb::new().await;
    let ws = Uuid::new_v4();
    let english = Uuid::new_v4();
    let turkish = Uuid::new_v4();
    let german = Uuid::new_v4();
    let unicode = Uuid::new_v4();

    db.insert_events(&[
        ev(ws, english, "end", START, 1).set("outputs", r#"{"text":"The Quick brown Fox"}"#),
        ev(ws, turkish, "end", START, 2).set(
            "outputs",
            r#"{"q":"Müşteri ŞİKAYET raporu: İSTANBUL ÇALIŞMA, ışık"}"#,
        ),
        ev(ws, german, "end", START, 3).set("outputs", r#"{"text":"ÜBER die Straße"}"#),
        ev(ws, unicode, "end", START, 4).set(
            "outputs",
            r#"{"text":"A_b9!x–y x y 中文 😀 á Straße İı 👩‍💻 café"}"#,
        ),
    ])
    .await;
    let name = |id: Uuid| {
        if id == english {
            "english"
        } else if id == turkish {
            "turkish"
        } else if id == german {
            "german"
        } else {
            "unicode"
        }
    };

    // (needles, runs that contain all of them)
    let cases: [(&str, &[Uuid]); 29] = [
        ("quick fox", &[english]),
        ("QUICK FOX", &[english]),
        ("MÜŞTERİ şikayet", &[turkish]),
        ("müşteri ŞİKAYET RAPORU", &[turkish]),
        ("istanbul", &[turkish]),
        ("İstanbul ÇALIŞMA", &[turkish]),
        ("IŞIK", &[turkish]),
        ("über STRASSE", &[]),
        ("über straße", &[german]),
        ("a", &[unicode]),
        ("b9", &[unicode]),
        ("a_b9", &[unicode]),
        ("b", &[]),
        ("x", &[]),
        ("x y", &[]),
        ("x–y", &[unicode]),
        ("x y", &[unicode]),
        ("中文", &[unicode]),
        ("中", &[]),
        ("😀", &[unicode]),
        ("👩‍💻", &[unicode]),
        ("👩", &[]),
        ("á", &[unicode]),
        ("á", &[]),
        ("straße", &[german, unicode]),
        ("strasse", &[]),
        ("İI", &[unicode]),
        ("café", &[unicode]),
        ("cafe", &[]),
    ];
    for (needles, expected) in cases {
        let mut expected: Vec<&str> = expected.iter().map(|id| name(*id)).collect();
        expected.sort_unstable();
        // The same answer with the index, without it, and evaluated per row
        // in the SELECT list.
        for (sql, settings) in [
            (
                "SELECT run_id FROM run_events WHERE workspace_id = {ws:UUID} AND {match}",
                "",
            ),
            (
                "SELECT run_id FROM run_events WHERE workspace_id = {ws:UUID} AND {match}",
                " SETTINGS use_skip_indexes = 0",
            ),
            (
                "SELECT run_id FROM (SELECT run_id, {match} AS m FROM run_events \
                 WHERE workspace_id = {ws:UUID}) WHERE m",
                "",
            ),
        ] {
            let query = sql.replace(
                "{match}",
                &format!("hasAllTokens({}, {NEEDLE})", search_fold("outputs")),
            ) + settings;
            let rows = db
                .rows(&query, &[("ws", ws.to_string()), ("q", needles.to_owned())])
                .await;
            let mut found: Vec<&str> = rows
                .iter()
                .map(|row| name(get(row, "run_id").as_str().unwrap().parse().unwrap()))
                .collect();
            found.sort_unstable();
            assert_eq!(found, expected, "{needles:?} with {query}");
        }
    }

    for column in ["inputs", "outputs", "error"] {
        let plan = db
            .explain(
                &format!(
                    "SELECT run_id FROM run_events WHERE workspace_id = {{ws:UUID}} \
                     AND hasAnyTokens({}, {NEEDLE})",
                    search_fold(column)
                ),
                &[("ws", ws.to_string()), ("q", "Fox".to_owned())],
            )
            .await;
        assert!(
            plan.contains(&format!("Name: idx_{column}_text")),
            "the text index on {column} must be used:\n{plan}"
        );
    }

    db.drop().await;
}

/// The "Granules: selected/total" line of the skip index `index` in an
/// `EXPLAIN indexes = 1` plan.
fn skip_index_granules(plan: &str, index: &str) -> (u64, u64) {
    let section = plan
        .split_once(&format!("Name: {index}"))
        .unwrap_or_else(|| panic!("{index} is not used:\n{plan}"))
        .1;
    let line = section
        .lines()
        .find_map(|line| line.trim().strip_prefix("Granules: "))
        .unwrap_or_else(|| panic!("no granule count for {index}:\n{plan}"));
    let (selected, total) = line.split_once('/').unwrap();
    (selected.parse().unwrap(), total.parse().unwrap())
}

impl TestDb {
    async fn explain(&self, sql: &str, params: &[(&str, String)]) -> String {
        self.rows(&format!("EXPLAIN indexes = 1 {sql}"), params)
            .await
            .iter()
            .map(|line| get(line, "explain").as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn run_and_trace_lookups_prune_the_runs_table() {
    let db = TestDb::new().await;
    let ws = Uuid::new_v4();
    // 100,000 runs (about 13 granules) in one workspace and project.
    db.client
        .query_raw(
            "INSERT INTO run_events (workspace_id, project_id, trace_id, run_id, start_time, \
             event_id, seq, kind, event_time, received_at, source, request_id, name) \
             SELECT {ws:UUID}, {project:UUID}, generateUUIDv4(number), generateUUIDv4(number + 1), \
             toDateTime64('2026-10-01 00:00:00', 6, 'UTC') + number, generateUUIDv4(number + 2), \
             number, 'start', now64(6), now64(6), 'langsmith', generateUUIDv4(number + 3), \
             concat('run-', toString(number)) FROM numbers(100000)",
        )
        .param("ws", ws.to_string())
        .param("project", PROJECT)
        .execute()
        .await
        .unwrap();
    let target = db
        .rows(
            "SELECT run_id, trace_id, name FROM runs_merged(workspace_id = {ws:UUID}) \
             WHERE name = 'run-54321'",
            &[("ws", ws.to_string())],
        )
        .await
        .pop()
        .unwrap();
    let run = get(&target, "run_id").as_str().unwrap().to_owned();
    let trace = get(&target, "trace_id").as_str().unwrap().to_owned();

    for (column, id, index) in [
        ("run_id", &run, "idx_run_id"),
        ("trace_id", &trace, "idx_trace_id"),
    ] {
        let sql = format!(
            "SELECT name FROM runs_merged(workspace_id = {{ws:UUID}}) WHERE {column} = {{id:UUID}}"
        );
        let params = [("ws", ws.to_string()), ("id", id.clone())];
        assert_eq!(
            db.rows(&sql, &params).await,
            [json!({"name": "run-54321"})],
            "{column}"
        );
        let (selected, total) = skip_index_granules(&db.explain(&sql, &params).await, index);
        assert!(
            selected <= 2 && total >= 10,
            "{index} selected {selected} of {total} granules"
        );
    }

    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
#[allow(clippy::too_many_lines)]
async fn changed_runs_are_found_without_scanning_the_project() {
    let db = TestDb::new().await;
    let ws = Uuid::new_v4();
    // 100,000 runs started (and received) one every 86 s from July to
    // October, so the project spans four partitions and dozens of granules.
    db.client
        .query_raw(
            "INSERT INTO run_events (workspace_id, project_id, trace_id, run_id, start_time, \
             event_id, seq, kind, event_time, received_at, source, request_id, name) \
             SELECT {ws:UUID}, {project:UUID}, generateUUIDv4(number), generateUUIDv4(number + 1), \
             toDateTime64('2026-07-01 00:00:00', 6, 'UTC') + number * 86, generateUUIDv4(number + 2), \
             number, 'start', toDateTime64('2026-07-01 00:00:00', 6, 'UTC') + number * 86, \
             toDateTime64('2026-07-01 00:00:01', 6, 'UTC') + number * 86, 'langsmith', \
             generateUUIDv4(number + 3), concat('run-', toString(number)) FROM numbers(100000)",
        )
        .param("ws", ws.to_string())
        .param("project", PROJECT)
        .execute()
        .await
        .unwrap();
    // A run from July (a long-running worker) ends on October 8.
    let params = [("ws", ws.to_string()), ("project", PROJECT.to_owned())];
    db.client
        .query_raw(
            "INSERT INTO run_events (workspace_id, project_id, trace_id, run_id, start_time, \
             event_id, seq, kind, event_time, received_at, source, request_id, end_time) \
             SELECT workspace_id, project_id, trace_id, run_id, start_time, generateUUIDv4(), \
             1000000, 'end', toDateTime64('2026-10-08 12:00:00', 6, 'UTC'), \
             toDateTime64('2026-10-08 12:00:00', 6, 'UTC'), 'langsmith', generateUUIDv4(), \
             toDateTime64('2026-10-08 12:00:00', 6, 'UTC') \
             FROM runs_merged(workspace_id = {ws:UUID}) WHERE name = 'run-10'",
        )
        .param("ws", ws.to_string())
        .execute()
        .await
        .unwrap();
    // Merge, so the July part holds the changed run among old ones.
    db.client
        .query_raw("OPTIMIZE TABLE runs FINAL")
        .execute()
        .await
        .unwrap();

    let since = "2026-10-08 00:00:00";
    let changed = db
        .rows(
            "SELECT name, status FROM runs_changed(workspace_id = {ws:UUID}, \
             project_id = {project:UUID}, since = {since:DateTime64(6, 'UTC')}) \
             ORDER BY start_time, run_id LIMIT 2",
            &[
                ("ws", ws.to_string()),
                ("project", PROJECT.to_owned()),
                ("since", since.to_owned()),
            ],
        )
        .await;
    assert_eq!(
        changed,
        [
            json!({"name": "run-10", "status": "success"}),
            json!({"name": "run-99461", "status": "pending"}),
        ]
    );
    // Same runs as a full merge of the project.
    let [expected, found] = [
        "runs_merged(workspace_id = {ws:UUID}) WHERE project_id = {project:UUID} \
         AND last_received_at > {since:DateTime64(6, 'UTC')}",
        "runs_changed(workspace_id = {ws:UUID}, project_id = {project:UUID}, \
         since = {since:DateTime64(6, 'UTC')})",
    ]
    .map(|from| format!("SELECT count() AS n FROM {from}"));
    let with_since = [
        ("ws", ws.to_string()),
        ("project", PROJECT.to_owned()),
        ("since", since.to_owned()),
    ];
    assert_eq!(
        db.rows(&found, &with_since).await,
        db.rows(&expected, &with_since).await
    );
    // The view of several projects finds the same runs for one.
    let several = db
        .client
        .query_raw(
            "SELECT count() FROM runs_changed_in(workspace_id = {ws:UUID}, \
             project_ids = {projects:Array(UUID)}, since = {since:DateTime64(6, 'UTC')})",
        )
        .param("ws", ws.to_string())
        .param(
            "projects",
            vec![PROJECT.to_owned(), uuid::Uuid::now_v7().to_string()],
        )
        .param("since", since)
        .fetch_one::<u64>()
        .await
        .unwrap();
    assert_eq!(
        json!({"n": several}),
        db.rows(&expected, &with_since).await[0]
    );

    // The key scan reads a few granules, not the project's history.
    let plan = db
        .explain(
            &format!(
                "SELECT start_time, run_id FROM runs WHERE workspace_id = {{ws:UUID}} \
                 AND project_id = {{project:UUID}} AND last_received_at > '{since}'"
            ),
            &params,
        )
        .await;
    let (selected, total) = skip_index_granules(&plan, "idx_last_received");
    assert!(selected <= 3, "selected {selected} of {total}:\n{plan}");
    let table_granules: u64 = db
        .rows(
            "SELECT sum(marks) AS n FROM system.parts \
             WHERE database = {db:String} AND table = 'runs' AND active",
            &[("db", db.name.clone())],
        )
        .await[0]["n"]
        .as_u64()
        .unwrap();
    assert!(table_granules >= 20, "{table_granules}");

    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn search_in_a_time_range_reads_only_the_candidate_traces() {
    let db = TestDb::new().await;
    let ws = Uuid::new_v4();
    // 200,000 single-run traces of 40 projects in October, one every 13 s.
    // run_events is sorted by trace id, so a project's hour is spread over
    // the whole month partition.
    db.client
        .query_raw(
            "INSERT INTO run_events (workspace_id, project_id, trace_id, run_id, start_time, \
             event_id, seq, kind, event_time, received_at, source, request_id, outputs) \
             SELECT {ws:UUID}, toUUID(concat('0190f3a0-0000-7000-8000-0000000000', \
             leftPad(toString(number % 40), 2, '0'))), generateUUIDv4(number) AS id, id, \
             toDateTime64('2026-10-01 00:00:00', 6, 'UTC') + number * 13, generateUUIDv4(number + 1), \
             number, 'end', now64(6), now64(6), 'langsmith', generateUUIDv4(number + 2), \
             concat('{\"text\":\"', if(number % 7 = 0, 'Hello', 'bye'), ' ', toString(number), '\"}') \
             FROM numbers(200000)",
        )
        .param("ws", ws.to_string())
        .execute()
        .await
        .unwrap();
    db.client
        .query_raw("OPTIMIZE TABLE run_events FINAL")
        .execute()
        .await
        .unwrap();

    // Candidate traces come from runs (primary key on project and start
    // time); run_events is then read by its sort-key prefix
    // (workspace_id, trace_id) with the text predicate (data-model 4.3).
    let search = |restriction: &str| {
        format!(
            "SELECT DISTINCT run_id FROM run_events \
             WHERE workspace_id = {{ws:UUID}} AND project_id = {{project:UUID}} \
               AND start_time >= {{from:DateTime64(6, 'UTC')}} \
               AND start_time < {{to:DateTime64(6, 'UTC')}} {restriction} \
               AND hasAllTokens({}, {NEEDLE})",
            search_fold("outputs")
        )
    };
    let sql = search(
        "AND trace_id IN ( \
           SELECT trace_id FROM runs_merged(workspace_id = {ws:UUID}) \
           WHERE project_id = {project:UUID} \
             AND start_time >= {from:DateTime64(6, 'UTC')} \
             AND start_time < {to:DateTime64(6, 'UTC')})",
    );
    let params = [
        ("ws", ws.to_string()),
        ("project", "0190f3a0-0000-7000-8000-000000000003".to_owned()),
        ("from", "2026-10-15 00:00:00".to_owned()),
        ("to", "2026-10-15 01:00:00".to_owned()),
        ("q", "hello".to_owned()),
    ];
    // Runs of project 3 in that hour whose number is a multiple of 7.
    let expected = (0..200_000_u64)
        .filter(|n| n % 40 == 3 && n % 7 == 0)
        .filter(|n| (n * 13 >= 14 * 86_400) && (n * 13 < 14 * 86_400 + 3_600))
        .count();
    assert_eq!(db.rows(&sql, &params).await.len(), expected);
    assert!(expected > 0);

    // At most one granule per candidate trace (about 7 here), against the
    // whole month partition without the trace restriction.
    let granules_read = |plan: String| {
        plan.lines()
            .find_map(|line| line.trim().strip_prefix("Parts: "))
            .and_then(|rest| rest.split_once("| Granules: "))
            .unwrap_or_else(|| panic!("no read summary:\n{plan}"))
            .1
            .trim()
            .parse::<u64>()
            .unwrap()
    };
    let restricted = granules_read(db.explain(&sql, &params).await);
    let unrestricted = granules_read(db.explain(&search(""), &params).await);
    assert!(
        restricted * 3 <= unrestricted,
        "read {restricted} granules with the trace restriction, {unrestricted} without"
    );

    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn migration_8_files_the_current_feedback_of_the_old_table() {
    let db = TestDb::new().await;
    let execute = |statement: String| {
        let client = db.client.clone();
        async move { client.query_raw(&statement).execute().await.unwrap() }
    };
    // A database migrated before 0008: 0004's table with feedback in it.
    for statement in MIGRATIONS[3].statements() {
        execute(statement).await;
    }
    let ws = Uuid::new_v4();
    let (kept, deleted, unfiled) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let row = |id: Uuid, project: Value, start: Value, score: f64, version: u64, is_deleted: u8| {
        json!({
            // The run is the id's: rows of one id share 0004's sort key.
            "workspace_id": ws, "run_id": id, "id": id,
            "project_id": project, "target": "run", "run_start_time": start,
            "key": "q", "score": score, "source_type": "api",
            "created_at": "2026-10-27 10:00:00.000000",
            "modified_at": "2026-10-27 10:00:00.000000",
            "version": version, "is_deleted": is_deleted,
        })
    };
    db.insert(
        "feedback",
        &[row(kept, Value::Null, Value::Null, 0.0, 1, 0)],
    )
    .await;
    db.insert(
        "feedback",
        &[row(kept, json!(PROJECT), json!(START), 1.0, 2, 0)],
    )
    .await;
    db.insert(
        "feedback",
        &[row(deleted, json!(PROJECT), json!(START), 0.5, 1, 0)],
    )
    .await;
    db.insert(
        "feedback",
        &[row(deleted, json!(PROJECT), json!(START), 0.5, 2, 1)],
    )
    .await;
    db.insert(
        "feedback",
        &[row(unfiled, Value::Null, Value::Null, 0.25, 1, 0)],
    )
    .await;
    // Running the copy twice (a migration retried after a failure) writes
    // the same rows.
    for _ in 0..2 {
        for statement in MIGRATIONS[7].statements() {
            execute(statement).await;
        }
    }
    let rows = db
        .rows(
            "SELECT id, project_id, toString(run_start_time) AS start, score, version \
             FROM feedback_v2 FINAL WHERE workspace_id = {ws:UUID} ORDER BY score",
            &[("ws", ws.to_string())],
        )
        .await;
    assert_eq!(
        rows,
        [
            json!({"id": unfiled.to_string(), "project_id": "00000000-0000-0000-0000-000000000000",
                   "start": "1970-01-01 00:00:00.000000", "score": 0.25, "version": 1}),
            json!({"id": kept.to_string(), "project_id": PROJECT, "start": START,
                   "score": 1, "version": 2}),
        ]
    );
    assert_eq!(
        db.rows(
            "SELECT count() AS n FROM feedback_v2 WHERE workspace_id = {ws:UUID}",
            &[("ws", ws.to_string())],
        )
        .await,
        [json!({"n": 4})],
        "the two copies wrote the same two rows"
    );
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn feedback_and_attachments_replace_by_key() {
    let db = TestDb::new().await;
    let ws = Uuid::new_v4();
    let run = Uuid::new_v4();
    let kept = Uuid::new_v4();
    let deleted = Uuid::new_v4();
    let feedback = |id: Uuid, score: f64, version: u64, is_deleted: u8| {
        json!({
            "workspace_id": ws,
            "project_id": PROJECT,
            "run_start_time": START,
            "run_id": run,
            "id": id,
            "target": "run",
            "trace_id": run,
            "key": "correctness",
            "score": score,
            "source_type": "api",
            "created_at": "2026-10-27 10:00:00.000000",
            "modified_at": "2026-10-27 10:00:00.000000",
            "version": version,
            "is_deleted": is_deleted,
        })
    };
    db.insert("feedback_v2", &[feedback(kept, 0.0, 1, 0)]).await;
    db.insert("feedback_v2", &[feedback(kept, 1.0, 2, 0)]).await;
    // Re-sending the same version is a no-op.
    db.insert("feedback_v2", &[feedback(kept, 1.0, 2, 0)]).await;
    db.insert("feedback_v2", &[feedback(deleted, 0.5, 1, 0)])
        .await;
    db.insert("feedback_v2", &[feedback(deleted, 0.5, 2, 1)])
        .await;
    // Another workspace's feedback on the same run id stays invisible.
    let mut other = feedback(Uuid::new_v4(), 0.25, 1, 0);
    other["workspace_id"] = json!(Uuid::new_v4());
    db.insert("feedback_v2", &[other]).await;

    let rows = db
        .rows(
            "SELECT id, score FROM feedback_v2 FINAL \
             WHERE workspace_id = {ws:UUID} AND run_id = {run:UUID} ORDER BY id",
            &[("ws", ws.to_string()), ("run", run.to_string())],
        )
        .await;
    assert_eq!(rows, [json!({"id": kept.to_string(), "score": 1})]);

    let attachment = |name: &str, size: u64, seq: u64| {
        json!({
            "workspace_id": ws,
            "project_id": PROJECT,
            "trace_id": run,
            "run_id": run,
            "start_time": START,
            "name": name,
            "content_type": "image/png",
            "size_bytes": size,
            "blake3": "0".repeat(64),
            "blob_key": format!("attachments/{ws}/{run}/{name}"),
            "seq": seq,
            "received_at": START,
        })
    };
    db.insert("run_attachments", &[attachment("image", 10, 1)])
        .await;
    db.insert(
        "run_attachments",
        &[attachment("image", 20, 2), attachment("audio", 5, 3)],
    )
    .await;
    let rows = db
        .rows(
            "SELECT name, size_bytes FROM run_attachments FINAL \
             WHERE workspace_id = {ws:UUID} AND trace_id = {run:UUID} ORDER BY name",
            &[("ws", ws.to_string()), ("run", run.to_string())],
        )
        .await;
    assert_eq!(
        rows,
        [
            json!({"name": "audio", "size_bytes": 5}),
            json!({"name": "image", "size_bytes": 20}),
        ]
    );

    db.drop().await;
}

/// Every permutation of `0..n`, in lexicographic order.
fn permutations(n: usize) -> Vec<Vec<usize>> {
    fn go(prefix: &mut Vec<usize>, rest: &mut Vec<usize>, out: &mut Vec<Vec<usize>>) {
        if rest.is_empty() {
            out.push(prefix.clone());
            return;
        }
        for i in 0..rest.len() {
            let item = rest.remove(i);
            prefix.push(item);
            go(prefix, rest, out);
            prefix.pop();
            rest.insert(i, item);
        }
    }
    let mut out = Vec::new();
    go(&mut Vec::new(), &mut (0..n).collect(), &mut out);
    out
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn run_flags_apply_to_runs_stored_before_the_migration() {
    // A database at migration 6, with runs stored, then migrated to 7.
    let name = format!("orrery_it_{}", Uuid::new_v4().simple());
    create_database(&base_client(), &name).await.unwrap();
    let client = base_client().with_database(name.clone());
    let flags = MIGRATIONS
        .iter()
        .find(|m| m.name == "run_flags")
        .expect("migration 7");
    for migration in MIGRATIONS.iter().filter(|m| m.version < flags.version) {
        for statement in migration.statements() {
            client.query_raw(&statement).execute().await.unwrap();
        }
    }
    let db = TestDb {
        name: name.clone(),
        client: client.clone(),
    };
    let ws = Uuid::new_v4();
    let (ok, failed, open, child) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    let end = "2026-10-27 10:00:01.000000";
    db.insert_events(&[
        ev(ws, ok, "start", START, 1),
        ev(ws, ok, "end", end, 2).set("end_time", end),
        ev(ws, failed, "end", end, 3)
            .set("end_time", end)
            .set("error", r#""boom""#),
        ev(ws, open, "start", START, 4),
        ev(ws, child, "start", START, 5).set("parent_run_id", ok.to_string()),
    ])
    .await;
    let expected = |run: Uuid| -> (&str, u64) {
        match run {
            r if r == ok => ("success", 1),
            r if r == failed => ("error", 1),
            r if r == child => ("pending", 0),
            _ => ("pending", 1),
        }
    };
    let check = |label: &'static str| {
        let db = &db;
        async move {
            for run in [ok, failed, open, child] {
                let row = db.run(ws, run).await.unwrap();
                assert_eq!(
                    (
                        get(&row, "status").as_str().unwrap(),
                        get(&row, "is_root").as_u64().unwrap()
                    ),
                    expected(run),
                    "{label}: {run}"
                );
            }
        }
    };
    check("before").await;
    for statement in flags.statements() {
        client.query_raw(&statement).execute().await.unwrap();
    }
    // Old parts compute the flags from their states on read.
    check("defaults on read").await;
    // A row stored after the migration computes them on insert.
    db.insert_events(&[ev(ws, open, "end", end, 6)
        .set("end_time", end)
        .set("error", r#""late""#)])
        .await;
    let row = db.run(ws, open).await.unwrap();
    assert_eq!(get(&row, "status"), "error");
    // Once the mutations have written the columns, nothing changes.
    client
        .query_raw("OPTIMIZE TABLE runs FINAL")
        .execute()
        .await
        .unwrap();
    let rows = db
        .rows(
            "SELECT run_id, status, is_root FROM runs_merged(workspace_id = {ws:UUID}) \
             ORDER BY run_id",
            &[("ws", ws.to_string())],
        )
        .await;
    assert_eq!(rows.len(), 4);
    let raw = db
        .rows(
            "SELECT count() AS rows, sum(has_error) AS errors FROM runs \
             WHERE workspace_id = {ws:UUID}",
            &[("ws", ws.to_string())],
        )
        .await;
    assert_eq!(get(&raw[0], "rows"), 4);
    assert_eq!(get(&raw[0], "errors"), 2);
    db.drop().await;
}
