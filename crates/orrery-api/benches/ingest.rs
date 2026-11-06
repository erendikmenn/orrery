//! LangSmith ingest benchmark over HTTP, against the real ClickHouse and
//! Postgres from `deploy/docker-compose.yml` (see `docs/benchmarks.md`).
//!
//! The whole `/langsmith/runs/multipart` path runs as in production:
//! authentication with an API key, zstd decoding, multipart parsing,
//! project resolution, payload offload to a file blob store, the raw
//! archive and the trace store's group commits with their default
//! tuning. Clients are concurrent tasks that each send one request at a
//! time and wait for its 202, as the SDKs' background senders do, on a
//! runtime separate from the server's.
//!
//! Scenarios: requests of 100 operations (the SDK's `size_limit`; a
//! root and a child run, each with a post and a patch, per trace) with
//! small payloads at several concurrency levels, requests of 20
//! operations whose inputs and outputs sit just below and just above the
//! 64 KiB offload threshold, single operations (`POST /runs`, which
//! the SDKs send without batching, urgent in both group commits) from 64
//! and 256 clients, and multipart requests of feedback parts up to the
//! documented limit. Any answer but 202 stops the benchmark, so the 256
//! client row and the largest feedback request are gates as well.
//!
//! ```sh
//! just dev-up
//! cargo bench -p orrery-api --bench ingest
//! ```
//!
//! Settings: `ORRERY_BENCH_CONCURRENCY` (`1,16,64`), `ORRERY_BENCH_REQUESTS`
//! (requests per client, 30), `ORRERY_BENCH_ONLY` (only the scenarios
//! whose name holds this text), `ORRERY_BENCH_SERVER_THREADS` (8),
//! `ORRERY_BENCH_CLIENT_THREADS` (4), `ORRERY_BENCH_BLOB` (`file`: a
//! temporary directory with the production `fsync` of every write;
//! `memory`: an in-memory store, which isolates the cost of the
//! filesystem). Connection: `ORRERY_CLICKHOUSE_*`, `ORRERY_DATABASE_URL`.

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

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body_util::{BodyExt as _, Full};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use orrery_api::{AppParts, AppState, AuthConfig, AuthMode, Authenticator};
use orrery_blob::{ArchiveConfig, ArchiveWriter, BlobStore};
use orrery_core::ids::RunId;
use orrery_core::pricing::UsdPerMillion;
use orrery_core::time::Timestamp;
use orrery_ingest::testing::{Multipart, dotted_order, zstd};
use orrery_ingest::{Ingest, IngestConfig, IngestStores};
use orrery_meta::NewModelPrice;
use orrery_meta::testing::TestDatabase;
use orrery_storage::WriterConfig;
use orrery_storage::testing::TestClickHouse;
use serde_json::json;
use url::Url;

const WORDS: &[&str] = &[
    "agent",
    "invoice",
    "shipping",
    "delay",
    "customer",
    "order",
    "status",
    "search",
    "weather",
    "summary",
    "translate",
    "python",
    "error",
    "retry",
    "database",
    "schema",
    "deploy",
    "account",
    "billing",
    "upgrade",
    "cancel",
    "report",
    "analysis",
    "chart",
    "email",
    "draft",
    "meeting",
    "calendar",
    "travel",
    "flight",
    "hotel",
    "recipe",
    "contract",
    "review",
    "policy",
    "latency",
];

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

/// xorshift64*, so every run generates the same text.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    /// About `bytes` bytes of words.
    fn text(&mut self, bytes: usize) -> String {
        let mut text = String::with_capacity(bytes + 16);
        while text.len() < bytes {
            if !text.is_empty() {
                text.push(' ');
            }
            text.push_str(WORDS[(self.next() % WORDS.len() as u64) as usize]);
        }
        text
    }
}

#[derive(Clone, Copy)]
struct Scenario {
    name: &'static str,
    /// Traces per request (each is 4 operations); 0 for single
    /// operations (`POST /runs`).
    traces: usize,
    /// Feedback parts per multipart request, instead of traces.
    feedback: usize,
    /// Payloads are arrays of numbers instead of text.
    numbers: bool,
    /// Characters of text in each run's inputs and in its outputs.
    payload: usize,
    concurrency: usize,
    requests: usize,
}

impl Scenario {
    const fn operations_per_request(&self) -> usize {
        if self.feedback > 0 {
            self.feedback
        } else if self.traces == 0 {
            1
        } else {
            self.traces * 4
        }
    }
}

struct Body {
    path: &'static str,
    content_type: String,
    content_encoding: Option<&'static str>,
    compressed: Bytes,
    decoded_bytes: usize,
}

/// One `POST /runs` body: a root run's create, as `create_run` sends it
/// without batching.
fn single_body(rng: &mut Rng, scenario: Scenario) -> Body {
    let id = RunId::new_v7();
    let start = Timestamp::now().saturating_add_micros(-1_000_000);
    let body = json!({
        "id": id.to_string(), "name": "agent", "run_type": "chain",
        "start_time": start.to_rfc3339(), "session_name": "bench",
        "inputs": {"messages": [{"role": "user", "content": rng.text(scenario.payload)}]},
    });
    let bytes = serde_json::to_vec(&body).unwrap();
    Body {
        path: "/langsmith/runs",
        content_type: "application/json".to_owned(),
        content_encoding: None,
        decoded_bytes: bytes.len(),
        compressed: Bytes::from(bytes),
    }
}

/// A payload of about `bytes` bytes: the messages of a request, or an array
/// of integers and fractions, as metrics and embeddings send.
fn payload(rng: &mut Rng, scenario: Scenario, bytes: usize) -> serde_json::Value {
    if !scenario.numbers {
        return json!({"messages": [{"role": "user", "content": rng.text(bytes)}]});
    }
    let mut text = String::from("{\"values\":[0");
    while text.len() < bytes {
        let n = rng.next() % 1_000_000;
        write!(text, ",{n},0.{n:06}").unwrap();
    }
    text.push_str("]}");
    orrery_core::json::parse(&text).unwrap()
}

/// A multipart request of `entries` feedback parts on runs of no stored
/// identity, as `create_feedback` sends them through the batch queue.
fn feedback_body(entries: usize) -> Body {
    let mut multipart = Multipart::new();
    for _ in 0..entries {
        let id = uuid::Uuid::now_v7();
        multipart = multipart.json(
            &format!("feedback.{id}"),
            &json!({"id": id.to_string(), "run_id": RunId::new_v7().to_string(),
                    "key": "quality", "score": 0.5}),
        );
    }
    let content_type = multipart.content_type();
    let decoded = multipart.finish();
    Body {
        path: "/langsmith/runs/multipart",
        content_type,
        content_encoding: Some("zstd"),
        compressed: Bytes::from(zstd(&decoded)),
        decoded_bytes: decoded.len(),
    }
}

/// One SDK-like multipart request: `traces` traces of a chain root and an
/// llm child, every run sent as a post (with inputs) and a patch (with
/// outputs and token usage).
fn body(rng: &mut Rng, scenario: Scenario) -> Body {
    if scenario.feedback > 0 {
        return feedback_body(scenario.feedback);
    }
    if scenario.traces == 0 {
        return single_body(rng, scenario);
    }
    let mut multipart = Multipart::new();
    let now = Timestamp::now();
    for _ in 0..scenario.traces {
        let root = RunId::new_v7();
        let child = RunId::new_v7();
        let root_start = now.saturating_add_micros(-2_000_000);
        let child_start = now.saturating_add_micros(-1_500_000);
        let root_order = dotted_order(None, root_start, root);
        let child_order = dotted_order(Some(&root_order), child_start, child);
        for (id, order, parent, name, run_type, start) in [
            (root, root_order.clone(), None, "agent", "chain", root_start),
            (child, child_order, Some(root), "llm", "llm", child_start),
        ] {
            let mut main = json!({
                "id": id.to_string(), "trace_id": root.to_string(), "dotted_order": order,
                "parent_run_id": parent.map(|p: RunId| p.to_string()), "name": name,
                "run_type": run_type, "start_time": start.to_rfc3339(),
                "session_name": "bench", "tags": ["bench"],
            });
            multipart = multipart
                .json(&format!("post.{id}"), &main)
                .json(
                    &format!("post.{id}.inputs"),
                    &payload(rng, scenario, scenario.payload),
                )
                .json(
                    &format!("post.{id}.extra"),
                    &json!({"metadata": {"user": "u-1", "ls_model_name": "m"}, "runtime": {"sdk": "bench"}}),
                );
            main["end_time"] = json!(now.to_rfc3339());
            // Like the SDKs, the patch repeats `extra` (with the model
            // name) next to the outputs and their usage.
            multipart = multipart
                .json(&format!("patch.{id}"), &main)
                .json(
                    &format!("patch.{id}.outputs"),
                    &json!({
                        "content": rng.text(scenario.payload),
                        "usage_metadata": {"input_tokens": 120, "output_tokens": 40, "total_tokens": 160},
                    }),
                )
                .json(
                    &format!("patch.{id}.extra"),
                    &json!({"metadata": {"user": "u-1", "ls_model_name": "m"}, "runtime": {"sdk": "bench"}}),
                );
        }
    }
    let content_type = multipart.content_type();
    let decoded = multipart.finish();
    Body {
        path: "/langsmith/runs/multipart",
        content_type,
        content_encoding: Some("zstd"),
        compressed: Bytes::from(zstd(&decoded)),
        decoded_bytes: decoded.len(),
    }
}

fn percentile(sorted: &[Duration], p: f64) -> Duration {
    if sorted.is_empty() {
        return Duration::ZERO;
    }
    let rank = ((p / 100.0) * (sorted.len() - 1) as f64).round() as usize;
    sorted[rank.min(sorted.len() - 1)]
}

struct Report {
    elapsed: Duration,
    latencies: Vec<Duration>,
    requests: usize,
    operations: usize,
    decoded: usize,
    compressed: usize,
}

async fn run(
    client: Client<HttpConnector, Full<Bytes>>,
    url: Arc<str>,
    key: Arc<str>,
    bodies: Vec<Body>,
    scenario: Scenario,
) -> Report {
    let bodies = Arc::new(bodies);
    let next = Arc::new(AtomicUsize::new(0));
    let start = Instant::now();
    let mut tasks = Vec::new();
    for _ in 0..scenario.concurrency {
        let (client, url, key, bodies, next) = (
            client.clone(),
            Arc::clone(&url),
            Arc::clone(&key),
            Arc::clone(&bodies),
            Arc::clone(&next),
        );
        tasks.push(tokio::spawn(async move {
            let mut latencies = Vec::new();
            loop {
                let index = next.fetch_add(1, Ordering::Relaxed);
                let Some(body) = bodies.get(index) else {
                    return latencies;
                };
                let mut request = hyper::Request::post(format!("{url}{}", body.path))
                    .header("x-api-key", &*key)
                    .header("content-type", &body.content_type);
                if let Some(encoding) = body.content_encoding {
                    request = request.header("content-encoding", encoding);
                }
                let request = request.body(Full::new(body.compressed.clone())).unwrap();
                let sent = Instant::now();
                let response = client.request(request).await.unwrap();
                let status = response.status();
                let answer = response.into_body().collect().await.unwrap().to_bytes();
                assert_eq!(status, 202, "{}", String::from_utf8_lossy(&answer));
                latencies.push(sent.elapsed());
            }
        }));
    }
    let mut latencies = Vec::new();
    for task in tasks {
        latencies.extend(task.await.unwrap());
    }
    let elapsed = start.elapsed();
    latencies.sort();
    Report {
        elapsed,
        requests: bodies.len(),
        operations: bodies.len() * scenario.operations_per_request(),
        decoded: bodies.iter().map(|b| b.decoded_bytes).sum(),
        compressed: bodies.iter().map(|b| b.compressed.len()).sum(),
        latencies,
    }
}

fn main() {
    let concurrency: Vec<usize> = std::env::var("ORRERY_BENCH_CONCURRENCY")
        .unwrap_or_else(|_| "1,16,64".to_owned())
        .split(',')
        .filter_map(|c| c.trim().parse().ok())
        .collect();
    let per_client = env_u64("ORRERY_BENCH_REQUESTS", 30) as usize;
    let server = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(env_u64("ORRERY_BENCH_SERVER_THREADS", 8) as usize)
        .enable_all()
        .build()
        .unwrap();
    let clients = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(env_u64("ORRERY_BENCH_CLIENT_THREADS", 4) as usize)
        .enable_all()
        .build()
        .unwrap();

    let dir = tempfile::tempdir().unwrap();
    let (ch, pg, archive, ingest, key, addr) = server.block_on(async {
        // The production writer tuning (the tests' helper flushes faster).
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
        let blob = if std::env::var("ORRERY_BENCH_BLOB").as_deref() == Ok("memory") {
            BlobStore::in_memory()
        } else {
            BlobStore::open(&Url::from_directory_path(dir.path()).unwrap())
                .await
                .unwrap()
        };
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
        // The llm runs' model has a price, so ingest computes the cost of
        // every llm end event (data-model section 9).
        pg.meta
            .model_prices()
            .create(
                &scope,
                &NewModelPrice {
                    provider: None,
                    model_pattern: "^m$".to_owned(),
                    input: UsdPerMillion::parse("0.15").unwrap(),
                    output: UsdPerMillion::parse("0.6").unwrap(),
                    input_details: BTreeMap::new(),
                    output_details: BTreeMap::new(),
                    valid_from: None,
                    priority: 0,
                },
            )
            .await
            .unwrap();
        ingest.reload_prices().await.unwrap();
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
            api: None,
            ingest: Some(ingest.clone()),
            url_signer: None,
            public_url: None,
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await });
        (ch, pg, archive, ingest, key, addr)
    });

    let mut scenarios = Vec::new();
    for &c in &concurrency {
        scenarios.push(Scenario {
            name: "small payloads (0.5 KB text per field)",
            traces: 25,
            feedback: 0,
            numbers: false,
            payload: 512,
            concurrency: c,
            requests: c * per_client,
        });
    }
    let large = *concurrency.iter().max().unwrap_or(&16).min(&16);
    for (name, payload) in [
        (
            "payloads just below the offload threshold (60 KiB)",
            60 * 1024,
        ),
        (
            "payloads just above the offload threshold (70 KiB)",
            70 * 1024,
        ),
    ] {
        scenarios.push(Scenario {
            name,
            traces: 5,
            feedback: 0,
            numbers: false,
            payload,
            concurrency: large,
            requests: large * per_client,
        });
    }

    for clients in [64, 256] {
        scenarios.push(Scenario {
            name: "single operations (POST /runs, 0.5 KB inputs)",
            traces: 0,
            feedback: 0,
            numbers: false,
            payload: 512,
            concurrency: clients,
            requests: clients * per_client,
        });
    }

    // Numbers cost the parser more per byte than text does.
    scenarios.push(Scenario {
        name: "number-heavy payloads (multipart, 2 KB of numbers per payload)",
        traces: 5,
        feedback: 0,
        numbers: true,
        payload: 2_048,
        concurrency: 16,
        requests: 16 * per_client,
    });

    // Under the documented 100,000 operations of a request, one at a time:
    // the largest must fit the commit deadline.
    for (requests, feedback) in [(8, 1_000), (2, 5_000), (1, 50_000), (1, 99_000)] {
        scenarios.push(Scenario {
            name: "batched feedback (multipart)",
            traces: 0,
            feedback,
            numbers: false,
            payload: 0,
            concurrency: 1,
            requests,
        });
    }

    println!("## LangSmith ingest over HTTP (multipart with zstd, and POST /runs)\n");
    println!(
        "| Scenario | Clients | Ops/request | Requests | Seconds | Requests/s | Ops/s | Decoded MB/s | Sent MB/s | p50 ms | p99 ms |"
    );
    println!("| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |");
    let url: Arc<str> = format!("http://{addr}").into();
    let key: Arc<str> = key.into();
    let mut rng = Rng(0x0dd5_eed5_1234_5678);
    let only = std::env::var("ORRERY_BENCH_ONLY").unwrap_or_default();
    for scenario in scenarios.into_iter().filter(|s| s.name.contains(&only)) {
        let bodies: Vec<Body> = (0..scenario.requests)
            .map(|_| body(&mut rng, scenario))
            .collect();
        let report = clients.block_on(async {
            let client = Client::builder(TokioExecutor::new())
                .pool_max_idle_per_host(scenario.concurrency)
                .build_http();
            run(client, Arc::clone(&url), Arc::clone(&key), bodies, scenario).await
        });
        let seconds = report.elapsed.as_secs_f64();
        println!(
            "| {} | {} | {} | {} | {:.2} | {:.0} | {:.0} | {:.1} | {:.1} | {:.1} | {:.1} |",
            scenario.name,
            scenario.concurrency,
            scenario.operations_per_request(),
            report.requests,
            seconds,
            report.requests as f64 / seconds,
            report.operations as f64 / seconds,
            report.decoded as f64 / seconds / 1e6,
            report.compressed as f64 / seconds / 1e6,
            percentile(&report.latencies, 50.0).as_secs_f64() * 1e3,
            percentile(&report.latencies, 99.0).as_secs_f64() * 1e3,
        );
    }
    let counters = ingest.counters();
    println!(
        "\nAccepted {} operations, rejected {}, duplicates {}.",
        counters.accepted,
        counters.rejected_total(),
        counters.duplicates
    );
    println!(
        "Priced {} events from model prices.",
        orrery_core::metrics::metrics().ingest_priced_events.get()
    );
    server.block_on(async {
        ingest.shutdown().await;
        archive.shutdown().await;
        if std::env::var_os("ORRERY_BENCH_KEEP").is_none() {
            ch.drop().await;
            pg.drop().await;
        }
    });
}
