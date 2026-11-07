//! Query API benchmark over HTTP, against the real ClickHouse and Postgres
//! from `deploy/docker-compose.yml` (see `docs/benchmarks.md`).
//!
//! Loads the storage benchmark's workload (`orrery_storage::testing::
//! workload`: 1,000,000 events, 125,000 traces over 7 days in one project)
//! and feedback on every run (four keys by default: 2,000,000 entries)
//! through the trace store's group-commit writer, serves orrery's router on
//! a local TCP port, and measures the read endpoints the UI and the SDKs
//! use, one request at a time over a kept-alive connection: p50 and p99 of
//! the whole HTTP exchange (authentication with an API key, the queries,
//! JSON encoding and the body transfer).
//!
//! ```sh
//! just dev-up
//! cargo bench -p orrery-api --bench query
//! ```
//!
//! Settings: `ORRERY_BENCH_EVENTS` (1,000,000), `ORRERY_BENCH_FEEDBACK`
//! (feedback entries per run, 0 to 4; 4), `ORRERY_BENCH_WRITERS`
//! (256 concurrent producers loading the data), `ORRERY_BENCH_ITERATIONS`
//! (50 per query, after one warm-up), `ORRERY_BENCH_SERVER_THREADS` (8),
//! `ORRERY_BENCH_SETTLE_SECS` (0) waits before measuring, so the load's
//! background merges finish, `ORRERY_BENCH_ROOTLESS_PERCENT` (0) delivers
//! that share of the traces without their root runs (100: every trace is
//! rootless; a mixed live shape in between), `ORRERY_BENCH_KEEP=1` keeps
//! the databases (their names are printed).
//! Connection: `ORRERY_CLICKHOUSE_*`, `ORRERY_DATABASE_URL`.

// Benchmark code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]
#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::too_many_lines
)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body_util::{BodyExt as _, Full};
use hyper::{Method, Request, StatusCode};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use orrery_api::{ApiConfig, AppParts, AppState, AuthConfig, AuthMode, Authenticator};
use orrery_blob::{ArchiveConfig, ArchiveWriter, BlobStore};
use orrery_core::feedback::{FeedbackSourceType, NewFeedback, Score};
use orrery_core::ids::{FeedbackId, ProjectId, TraceId};
use orrery_core::run::{EventKind, RunEvent};
use orrery_core::time::Timestamp;
use orrery_ingest::{Ingest, IngestConfig, IngestStores};
use orrery_meta::NewProject;
use orrery_meta::testing::TestDatabase;
use orrery_storage::testing::TestClickHouse;
use orrery_storage::testing::workload::{EVENTS_PER_TRACE, Rng, Workload};
use orrery_storage::{ClickHouseStorage, FeedbackWrite, Storage as _, WriteBatch, WriterConfig};
use serde_json::{Value, json};

const DAY_MICROS: i64 = 86_400_000_000;

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn percentile(sorted: &[Duration], p: f64) -> Duration {
    if sorted.is_empty() {
        return Duration::ZERO;
    }
    let rank = ((p / 100.0) * (sorted.len() - 1) as f64).round() as usize;
    sorted[rank.min(sorted.len() - 1)]
}

fn ms(duration: Duration) -> String {
    format!("{:.1}", duration.as_secs_f64() * 1_000.0)
}

/// Feedback entries per write of the load.
const FEEDBACK_PER_WRITE: usize = 500;

/// The feedback keys of the benchmark, in order: a boolean score, a
/// score in [0, 1), a categorical value, a score from 1 to 5.
const FEEDBACK_KEYS: [&str; 4] = ["correctness", "helpfulness", "verdict", "user_score"];

/// `per_run` feedback entries (the first keys of [`FEEDBACK_KEYS`]) on
/// every run started by `events`, filed under the run, as the SDKs send
/// them with the run's project and start time.
fn feedback_on(
    events: &[RunEvent],
    per_run: usize,
    rng: &mut Rng,
    now: Timestamp,
) -> Vec<FeedbackWrite> {
    let mut writes = Vec::new();
    for event in events.iter().filter(|e| e.kind == EventKind::Start) {
        let identity = event.identity;
        for key in FEEDBACK_KEYS.iter().take(per_run) {
            let mut entry = NewFeedback::new(FeedbackId::new_v7(), *key);
            entry.run_id = Some(identity.run_id);
            entry.trace_id = Some(identity.trace_id);
            entry.project_id = Some(identity.project_id);
            entry.run_start_time = Some(identity.start_time);
            entry.source_type = FeedbackSourceType::Model;
            match *key {
                "correctness" => entry.score = Some(Score::Bool(rng.below(2) == 1)),
                "helpfulness" => {
                    entry.score = Some(Score::Number(rng.below(1_000) as f64 / 1_000.0));
                }
                "verdict" => {
                    entry.value = Some(json!(["good", "bad", "ugly"][rng.below(3) as usize]));
                }
                _ => entry.score = Some(Score::Number(1.0 + rng.below(5) as f64)),
            }
            let feedback = entry
                .into_feedback(now, rng.next_u64() >> 1)
                .expect("valid");
            writes.push(FeedbackWrite {
                feedback,
                deleted: false,
            });
        }
    }
    writes
}

/// Loads `events` events, and `feedback` entries per run, from `writers`
/// producers of 100 events each; returns a sample of trace ids.
async fn load(
    storage: &ClickHouseStorage,
    workload: &Arc<Workload>,
    events: u64,
    feedback: usize,
    writers: u64,
) -> Vec<TraceId> {
    let traces = events / EVENTS_PER_TRACE;
    let per_batch = 100 / EVENTS_PER_TRACE;
    let tasks: Vec<_> = (0..writers)
        .map(|writer| {
            let storage = storage.clone();
            let workload = Arc::clone(workload);
            tokio::spawn(async move {
                let mut rng = Rng(0x9e37_79b9_7f4a_7c15 ^ (writer + 1));
                // Its own generator, so the traces are the same with or
                // without feedback.
                let mut feedback_rng = Rng(0x2545_f491_4f6c_dd1d ^ (writer + 1));
                let mut pending = Vec::new();
                let mut samples = Vec::new();
                let mut index = writer;
                while index < traces {
                    let mut batch = Vec::new();
                    for _ in 0..per_batch {
                        if index >= traces {
                            break;
                        }
                        let (trace, trace_events) = workload.trace(&mut rng, index);
                        if index.is_multiple_of(997) {
                            samples.push(trace);
                        }
                        batch.extend(trace_events);
                        index += writers;
                    }
                    pending.extend(feedback_on(
                        &batch,
                        feedback,
                        &mut feedback_rng,
                        workload.now,
                    ));
                    storage
                        .write(WriteBatch::of_events(workload.scope, batch))
                        .await
                        .expect("write");
                }
                // The feedback after the runs, in requests of its own, as
                // it arrives (so the runs' inserts are those of a load
                // without feedback).
                while !pending.is_empty() {
                    let rest = pending.split_off(pending.len().saturating_sub(FEEDBACK_PER_WRITE));
                    let mut write = WriteBatch::new(workload.scope);
                    write.feedback = rest;
                    storage.write(write).await.expect("write");
                }
                samples
            })
        })
        .collect();
    let mut samples = Vec::new();
    for task in tasks {
        samples.extend(task.await.unwrap());
    }
    samples
}

/// One HTTP exchange; returns the status and the body.
async fn call(
    client: &Client<HttpConnector, Full<Bytes>>,
    method: Method,
    uri: &str,
    key: &str,
    body: Option<&Value>,
) -> (StatusCode, Bytes) {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header("x-api-key", key);
    let body = match body {
        Some(body) => {
            request = request.header("content-type", "application/json");
            Full::new(Bytes::from(serde_json::to_vec(body).unwrap()))
        }
        None => Full::new(Bytes::new()),
    };
    let response = client.request(request.body(body).unwrap()).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, bytes)
}

/// A query of the benchmark.
struct Probe {
    label: String,
    method: Method,
    uri: String,
    body: Option<Value>,
}

impl Probe {
    fn get(label: &str, uri: String) -> Self {
        Self {
            label: label.to_owned(),
            method: Method::GET,
            uri,
            body: None,
        }
    }

    fn post(label: &str, uri: String, body: Value) -> Self {
        Self {
            label: label.to_owned(),
            method: Method::POST,
            uri,
            body: Some(body),
        }
    }
}

/// p50, p99 and the last body of `iterations` runs of `probe`, after one
/// warm-up.
async fn measure(
    client: &Client<HttpConnector, Full<Bytes>>,
    key: &str,
    probe: &Probe,
    iterations: u64,
) -> (Duration, Duration, Value) {
    let (status, body) = call(
        client,
        probe.method.clone(),
        &probe.uri,
        key,
        probe.body.as_ref(),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{}: {}",
        probe.label,
        String::from_utf8_lossy(&body)
    );
    let mut samples = Vec::new();
    let mut last = body;
    for _ in 0..iterations {
        let started = Instant::now();
        let (status, body) = call(
            client,
            probe.method.clone(),
            &probe.uri,
            key,
            probe.body.as_ref(),
        )
        .await;
        samples.push(started.elapsed());
        assert_eq!(status, StatusCode::OK, "{}", probe.label);
        last = body;
    }
    samples.sort_unstable();
    let value = serde_json::from_slice(&last).unwrap_or(Value::Null);
    (
        percentile(&samples, 50.0),
        percentile(&samples, 99.0),
        value,
    )
}

/// What a response holds, for the table.
fn result_of(value: &Value) -> String {
    if let Some(items) = value.get("items").and_then(Value::as_array) {
        return format!("{} items", items.len());
    }
    if let Some(runs) = value.get("runs").and_then(Value::as_array) {
        return format!("{} runs", runs.len());
    }
    if let Some(buckets) = value.get("buckets").and_then(Value::as_array) {
        return format!("{} buckets", buckets.len());
    }
    String::new()
}

fn main() {
    let events = env_u64("ORRERY_BENCH_EVENTS", 1_000_000);
    let feedback = env_u64("ORRERY_BENCH_FEEDBACK", 4).min(4) as usize;
    let writers = env_u64("ORRERY_BENCH_WRITERS", 256);
    let iterations = env_u64("ORRERY_BENCH_ITERATIONS", 50);
    let server = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(env_u64("ORRERY_BENCH_SERVER_THREADS", 8) as usize)
        .enable_all()
        .build()
        .unwrap();
    let clients = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    let (ch, pg, archive, ingest, key, addr, workload, samples) = server.block_on(async {
        let ch = TestClickHouse::with_writer(WriterConfig::default()).await;
        let pg = TestDatabase::create().await;
        let tenant = pg.meta.ensure_local_tenant().await.unwrap();
        #[allow(clippy::disallowed_methods)]
        let scope = tenant.workspace.scope();
        let key = pg
            .meta
            .api_keys()
            .create(&scope, "bench", None)
            .await
            .unwrap()
            .key
            .expose()
            .clone();
        let project = ProjectId::new_v7();
        pg.meta
            .projects()
            .create(
                &scope,
                NewProject {
                    id: Some(project),
                    ..NewProject::named("bench")
                },
            )
            .await
            .unwrap();
        let workload = Arc::new(Workload {
            scope,
            project,
            now: Timestamp::now(),
            rootless_percent: env_u64("ORRERY_BENCH_ROOTLESS_PERCENT", 0).min(100),
        });
        let started = Instant::now();
        let samples = load(&ch.storage, &workload, events, feedback, writers).await;
        eprintln!(
            "loaded {events} events and {} feedback entries in {:.1} s into {} / {}",
            events / 2 * feedback as u64,
            started.elapsed().as_secs_f64(),
            ch.name,
            pg.name
        );
        let blob = BlobStore::in_memory();
        let archive = Arc::new(ArchiveWriter::start(blob.clone(), ArchiveConfig::default()));
        let ingest = Ingest::start(
            IngestStores {
                storage: Arc::new(ch.storage.clone()),
                meta: pg.meta.clone(),
                blob: blob.clone(),
                archive: Arc::clone(&archive),
            },
            IngestConfig::default(),
        );
        let router = orrery_api::router(AppState::new(AppParts {
            storage: Arc::new(ch.storage.clone()),
            meta: pg.meta.clone(),
            blob,
            archive: Arc::clone(&archive),
            auth: Arc::new(Authenticator::new(
                pg.meta.clone(),
                AuthMode::ApiKey,
                AuthConfig::default(),
            )),
            api: Some(ApiConfig::default()),
            ingest: Some(ingest.clone()),
            url_signer: None,
            public_url: None,
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await });
        (ch, pg, archive, ingest, key, addr, workload, samples)
    });

    // Optionally let the background merges of the load finish first.
    let settle = env_u64("ORRERY_BENCH_SETTLE_SECS", 0);
    if settle > 0 {
        std::thread::sleep(Duration::from_secs(settle));
    }
    let base = format!("http://{addr}");
    let project = workload.project;
    let now = workload.now;
    let day = json!({
        "from": now.saturating_add_micros(-DAY_MICROS).to_rfc3339(),
        "to": now.saturating_add_micros(1).to_rfc3339(),
    });
    let week = json!({
        "from": now.saturating_add_micros(-7 * DAY_MICROS).to_rfc3339(),
        "to": now.saturating_add_micros(1).to_rfc3339(),
    });
    let trace = samples[samples.len() / 2];
    let runs_uri = format!("{base}/api/v1/runs/query");
    let list = json!({"project_ids": [project], "time_range": day, "root_only": true, "limit": 50});

    clients.block_on(async {
        let client = Client::builder(TokioExecutor::new()).build_http::<Full<Bytes>>();
        // The cursor of the first page, for the second-page probe.
        let (_, first) = call(&client, Method::POST, &runs_uri, &key, Some(&list)).await;
        let first: Value = serde_json::from_slice(&first).unwrap();
        let mut second = list.clone();
        second["cursor"] = first["next_cursor"].clone();
        let stats_uri = format!(
            "{base}/api/v1/projects/{project}/stats?from={}&to={}&interval=1h",
            now.saturating_add_micros(-7 * DAY_MICROS).to_rfc3339(),
            now.saturating_add_micros(1).to_rfc3339(),
        );
        // A run that is stored in every shape: a rootless trace has no run
        // under the trace's own id.
        let tree_uri = format!("{base}/api/v1/traces/{trace}");
        let (_, tree) = call(&client, Method::GET, &tree_uri, &key, None).await;
        let tree: Value = serde_json::from_slice(&tree).unwrap();
        let run = tree["head_run_id"].as_str().unwrap().to_owned();
        let traces_uri = format!("{base}/api/v1/traces/query");
        let traces = json!({"project_ids": [project], "time_range": day, "limit": 50});
        let (_, first) = call(&client, Method::POST, &traces_uri, &key, Some(&traces)).await;
        let first: Value = serde_json::from_slice(&first).unwrap();
        let mut next_traces = traces.clone();
        next_traces["cursor"] = first["next_cursor"].clone();
        let threads_uri = format!("{base}/api/v1/projects/{project}/threads/query");
        let newest = json!({"time_range": day, "limit": 1});
        let (_, listed) = call(&client, Method::POST, &threads_uri, &key, Some(&newest)).await;
        let listed: Value = serde_json::from_slice(&listed).unwrap();
        let thread = listed["items"][0]["thread_id"].as_str().unwrap().to_owned();
        let probes = vec![
            Probe::post(
                "Traces query: last 24 h, newest 50",
                traces_uri.clone(),
                traces.clone(),
            ),
            Probe::post(
                "Traces query, second page (cursor)",
                traces_uri.clone(),
                next_traces,
            ),
            Probe::post(
                "Traces query: rootless traces, last 24 h, newest 50",
                traces_uri.clone(),
                json!({"project_ids": [project], "time_range": day, "limit": 50,
                    "root_state": ["awaiting", "absent"]}),
            ),
            Probe::post(
                "Traces query: holding an error run, last 7 days, newest 50",
                traces_uri.clone(),
                json!({"project_ids": [project], "time_range": week, "limit": 50, "filter":
                    {"op": "eq", "field": "status", "value": "error"}}),
            ),
            Probe::post(
                "Runs list: root runs, last 24 h, newest 50, with feedback stats",
                runs_uri.clone(),
                list.clone(),
            ),
            Probe::post("Runs list, second page (cursor)", runs_uri.clone(), second),
            Probe::post(
                "Filtered list: llm runs slower than 1.5 s, last 24 h",
                runs_uri.clone(),
                json!({"project_ids": [project], "time_range": day, "limit": 50, "filter":
                    {"op": "and", "filters": [
                        {"op": "eq", "field": "run_type", "value": "llm"},
                        {"op": "gt", "field": "latency_ms", "value": 1500}]}}),
            ),
            Probe::post(
                "Filtered list: metadata user = user-7, last 7 days",
                runs_uri.clone(),
                json!({"project_ids": [project], "time_range": week, "limit": 50, "filter":
                    {"op": "metadata", "key": "user", "value": "user-7"}}),
            ),
            Probe::post(
                "Full-text search \"refund\", last 24 h",
                runs_uri.clone(),
                json!({"project_ids": [project], "time_range": day, "search": "refund", "limit": 50}),
            ),
            Probe::post(
                "Full-text search \"refund\", last 7 days",
                runs_uri.clone(),
                json!({"project_ids": [project], "time_range": week, "search": "refund", "limit": 50}),
            ),
            Probe::post(
                "Filtered list: root runs over 1,500 total tokens, last 24 h",
                runs_uri.clone(),
                json!({"project_ids": [project], "time_range": day, "limit": 50, "filter":
                    {"op": "and", "filters": [
                        {"op": "eq", "field": "is_root", "value": true},
                        {"op": "gt", "field": "total_tokens", "value": 1500}]}}),
            ),
            Probe::post(
                "Filtered list: root runs over 1,500 total tokens, last 7 days",
                runs_uri.clone(),
                json!({"project_ids": [project], "time_range": week, "limit": 50, "filter":
                    {"op": "and", "filters": [
                        {"op": "eq", "field": "is_root", "value": true},
                        {"op": "gt", "field": "total_tokens", "value": 1500}]}}),
            ),
            Probe::post(
                "Sorted list: every run by total tokens, last 24 h",
                runs_uri.clone(),
                json!({"project_ids": [project], "time_range": day, "limit": 50,
                    "sort": {"field": "total_tokens", "direction": "desc"}}),
            ),
            Probe::get(
                "Trace tree (4 runs)",
                format!("{base}/api/v1/traces/{trace}"),
            ),
            Probe::get(
                "Run detail with the trace id",
                format!("{base}/api/v1/runs/{run}?trace_id={trace}"),
            ),
            Probe::get(
                "Run detail without the trace id",
                format!("{base}/api/v1/runs/{run}"),
            ),
            Probe::get("Project stats: 7 days in 1 h buckets", stats_uri),
            Probe::post(
                "Threads: last 24 h, most recent 50",
                threads_uri.clone(),
                json!({"time_range": day}),
            ),
            Probe::get(
                "Thread detail: the most recent thread",
                format!("{base}/api/v1/projects/{project}/threads/{thread}"),
            ),
            Probe::get("Projects list (with last run start)", format!("{base}/api/v1/projects")),
            Probe::post(
                "Feedback filter: helpfulness below 0.1, last 24 h",
                runs_uri.clone(),
                json!({"project_ids": [project], "time_range": day, "limit": 50, "filter":
                    {"op": "feedback", "key": "helpfulness", "score_op": "lt", "score": 0.1}}),
            ),
            Probe::post(
                "Feedback filter: root runs with verdict \"bad\", last 7 days",
                runs_uri.clone(),
                json!({"project_ids": [project], "time_range": week, "root_only": true,
                    "limit": 50, "filter": {"op": "feedback", "key": "verdict",
                        "value_op": "eq", "value": "bad"}}),
            ),
            Probe::post(
                "Feedback filter: correct and helpfulness over 0.9, last 7 days",
                runs_uri.clone(),
                json!({"project_ids": [project], "time_range": week, "limit": 50, "filter":
                    {"op": "and", "filters": [
                        {"op": "feedback", "key": "correctness", "score_op": "eq", "score": 1},
                        {"op": "feedback", "key": "helpfulness", "score_op": "gt", "score": 0.9}]}}),
            ),
            Probe::post(
                "LangSmith runs query: feedback filter, root runs, newest 100",
                format!("{base}/langsmith/runs/query"),
                json!({"session": [project], "is_root": true, "limit": 100,
                    "filter": "and(eq(feedback_key, \"user_score\"), gte(feedback_score, 5))"}),
            ),
            Probe::get(
                "Feedback of a run",
                format!("{base}/api/v1/feedback?run_id={run}"),
            ),
            Probe::get(
                "Feedback of the project, newest 50",
                format!("{base}/api/v1/feedback?project_id={project}"),
            ),
            Probe::get(
                "LangSmith session with stats (feedback stats over its history)",
                format!("{base}/langsmith/sessions/{project}?include_stats=true"),
            ),
            Probe::post(
                "LangSmith runs query: root runs, newest 100, full runs",
                format!("{base}/langsmith/runs/query"),
                json!({"session": [project], "is_root": true, "limit": 100}),
            ),
            Probe::get(
                "LangSmith read_run",
                format!("{base}/langsmith/runs/{run}"),
            ),
        ];
        println!("## Query API over HTTP ({iterations} iterations each, after one warm-up)\n");
        println!("| Query | p50 ms | p99 ms | Result |");
        println!("| --- | --- | --- | --- |");
        for probe in &probes {
            let (p50, p99, value) = measure(&client, &key, probe, iterations).await;
            println!(
                "| {} | {} | {} | {} |",
                probe.label,
                ms(p50),
                ms(p99),
                result_of(&value)
            );
        }
    });

    server.block_on(async {
        ingest.shutdown().await;
        archive.shutdown().await;
        if std::env::var_os("ORRERY_BENCH_KEEP").is_none() {
            ch.drop().await;
            pg.drop().await;
        }
    });
}
