//! Query API benchmark over HTTP, against the real ClickHouse and Postgres
//! from `deploy/docker-compose.yml` (see `docs/benchmarks.md`).
//!
//! Loads the storage benchmark's workload (`orrery_storage::testing::
//! workload`: 1,000,000 events, 125,000 traces over 7 days in one project)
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
//! Settings: `ORRERY_BENCH_EVENTS` (1,000,000), `ORRERY_BENCH_WRITERS`
//! (256 concurrent producers loading the data), `ORRERY_BENCH_ITERATIONS`
//! (50 per query, after one warm-up), `ORRERY_BENCH_SERVER_THREADS` (8),
//! `ORRERY_BENCH_KEEP=1` keeps the databases (their names are printed).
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
use orrery_core::ids::{ProjectId, TraceId};
use orrery_core::time::Timestamp;
use orrery_ingest::{Ingest, IngestConfig, IngestStores};
use orrery_meta::NewProject;
use orrery_meta::testing::TestDatabase;
use orrery_storage::testing::TestClickHouse;
use orrery_storage::testing::workload::{EVENTS_PER_TRACE, Rng, Workload};
use orrery_storage::{ClickHouseStorage, Storage as _, WriteBatch, WriterConfig};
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

/// Loads `events` events from `writers` producers of 100 events each;
/// returns a sample of trace ids.
async fn load(
    storage: &ClickHouseStorage,
    workload: &Arc<Workload>,
    events: u64,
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
                    storage
                        .write(WriteBatch::of_events(workload.scope, batch))
                        .await
                        .expect("write");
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
        });
        let started = Instant::now();
        let samples = load(&ch.storage, &workload, events, writers).await;
        eprintln!(
            "loaded {events} events in {:.1} s into {} / {}",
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
        let probes = vec![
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
                format!("{base}/api/v1/runs/{trace}?trace_id={trace}"),
            ),
            Probe::get(
                "Run detail without the trace id",
                format!("{base}/api/v1/runs/{trace}"),
            ),
            Probe::get("Project stats: 7 days in 1 h buckets", stats_uri),
            Probe::post(
                "Threads: last 24 h, most recent 50",
                format!("{base}/api/v1/projects/{project}/threads/query"),
                json!({"time_range": day}),
            ),
            Probe::get("Projects list (with last run start)", format!("{base}/api/v1/projects")),
            Probe::post(
                "LangSmith runs query: root runs, newest 100, full runs",
                format!("{base}/langsmith/runs/query"),
                json!({"session": [project], "is_root": true, "limit": 100}),
            ),
            Probe::get(
                "LangSmith read_run",
                format!("{base}/langsmith/runs/{trace}"),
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
