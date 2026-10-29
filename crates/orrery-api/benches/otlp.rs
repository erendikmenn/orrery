//! OTLP ingest benchmark over OTLP/HTTP (protobuf, gzip) and OTLP/gRPC
//! (gzip), against the real ClickHouse and Postgres from
//! `deploy/docker-compose.yml` (see `docs/benchmarks.md`).
//!
//! The whole path runs as in production: API key authentication, gzip
//! decoding, protobuf decoding, normalization of the `gen_ai` attributes,
//! project resolution, the raw archive and the trace store's group
//! commits with their default tuning. Clients are concurrent tasks that
//! each send one export at a time and wait for its answer, as the SDKs'
//! batch span processors do, on a runtime separate from the server's.
//!
//! Each export carries 512 spans (the batch span processor's
//! `max_export_batch_size`): 256 traces of an `invoke_agent` root and a
//! `chat` child with `gen_ai` attributes, about 0.5 KB of message text in
//! each input and output.
//!
//! ```sh
//! just dev-up
//! cargo bench -p orrery-api --bench otlp
//! ```
//!
//! With `ORRERY_BENCH_SINGLE_SPAN` set, each export carries one `chat`
//! span instead, as an SDK's simple span processor sends them (one export
//! per ended span): the cost of a request rather than of a span.
//!
//! Settings: `ORRERY_BENCH_CONCURRENCY` (`1,16,64`), `ORRERY_BENCH_REQUESTS`
//! (exports per client, 20), `ORRERY_BENCH_SERVER_THREADS` (8),
//! `ORRERY_BENCH_CLIENT_THREADS` (4). Connection: `ORRERY_CLICKHOUSE_*`,
//! `ORRERY_DATABASE_URL`.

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
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body_util::{BodyExt as _, Full};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use orrery_api::{AppParts, AppState, AuthConfig, AuthMode, Authenticator};
use orrery_blob::{ArchiveConfig, ArchiveWriter, BlobStore};
use orrery_core::time::Timestamp;
use orrery_ingest::testing::gzip;
use orrery_ingest::testing::otlp::{
    attributes, encode, grpc_frame, request, span, span_id, trace_id,
};
use orrery_ingest::{Ingest, IngestConfig, IngestStores};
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
];

/// Traces per export (two spans each).
const TRACES: usize = 256;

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

/// One export: the protobuf message and its size, gzip-compressed.
struct Export {
    message_bytes: usize,
    compressed: Bytes,
}

fn export(rng: &mut Rng, single: bool) -> Export {
    let now = Timestamp::now();
    let mut spans = Vec::with_capacity(TRACES * 2);
    for _ in 0..(if single { 1 } else { TRACES }) {
        let (trace, root, child) = (trace_id(), span_id(), span_id());
        let input =
            json!([{"role": "user", "parts": [{"type": "text", "content": rng.text(512)}]}]);
        let output = json!([{"role": "assistant", "parts": [{"type": "text", "content": rng.text(512)}],
            "finish_reason": "stop"}]);
        if !single {
            spans.push(span(
                trace,
                root,
                None,
                "invoke_agent helper",
                now.saturating_add_micros(-2_000_000),
                Some(now),
                attributes(&[
                    ("gen_ai.operation.name", json!("invoke_agent")),
                    ("gen_ai.agent.name", json!("helper")),
                    (
                        "gen_ai.conversation.id",
                        json!(format!("conv-{}", rng.next() % 1000)),
                    ),
                ]),
            ));
        }
        spans.push(span(
            trace,
            child,
            (!single).then_some(root),
            "chat bench-model",
            now.saturating_add_micros(-1_500_000),
            Some(now),
            attributes(&[
                ("gen_ai.operation.name", json!("chat")),
                ("gen_ai.provider.name", json!("openai")),
                ("gen_ai.request.model", json!("bench-model")),
                ("gen_ai.response.model", json!("bench-model-0613")),
                ("gen_ai.request.max_tokens", json!(256)),
                ("gen_ai.usage.input_tokens", json!(120)),
                ("gen_ai.usage.output_tokens", json!(40)),
                ("gen_ai.input.messages", json!(input.to_string())),
                ("gen_ai.output.messages", json!(output.to_string())),
            ]),
        ));
    }
    let message = encode(&request(
        attributes(&[
            ("service.name", json!("bench")),
            ("telemetry.sdk.language", json!("python")),
        ]),
        spans,
    ));
    Export {
        message_bytes: message.len(),
        compressed: Bytes::from(gzip(&message)),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Transport {
    Http,
    Grpc,
}

fn percentile(sorted: &[Duration], p: f64) -> Duration {
    if sorted.is_empty() {
        return Duration::ZERO;
    }
    let rank = ((p / 100.0) * (sorted.len() - 1) as f64).round() as usize;
    sorted[rank.min(sorted.len() - 1)]
}

async fn run(
    client: Client<HttpConnector, Full<Bytes>>,
    transport: Transport,
    url: Arc<str>,
    key: Arc<str>,
    exports: Arc<Vec<Export>>,
    concurrency: usize,
) -> (Duration, Vec<Duration>) {
    let next = Arc::new(AtomicUsize::new(0));
    let start = Instant::now();
    let mut tasks = Vec::new();
    for _ in 0..concurrency {
        let (client, url, key, exports, next) = (
            client.clone(),
            Arc::clone(&url),
            Arc::clone(&key),
            Arc::clone(&exports),
            Arc::clone(&next),
        );
        tasks.push(tokio::spawn(async move {
            let mut latencies = Vec::new();
            loop {
                let index = next.fetch_add(1, Ordering::Relaxed);
                let Some(export) = exports.get(index) else {
                    return latencies;
                };
                let builder = hyper::Request::post(&*url).header("x-api-key", &*key);
                let request = match transport {
                    Transport::Http => builder
                        .header("content-type", "application/x-protobuf")
                        .header("content-encoding", "gzip")
                        .body(Full::new(export.compressed.clone())),
                    Transport::Grpc => builder
                        .header("content-type", "application/grpc")
                        .header("te", "trailers")
                        .header("grpc-encoding", "gzip")
                        .body(Full::new(Bytes::from(grpc_frame(&export.compressed, true)))),
                }
                .unwrap();
                let sent = Instant::now();
                let response = client.request(request).await.unwrap();
                let status = response.status();
                let collected = response.into_body().collect().await.unwrap();
                if transport == Transport::Grpc {
                    let grpc = collected
                        .trailers()
                        .and_then(|t| t.get("grpc-status"))
                        .map(|v| v.to_str().unwrap().to_owned());
                    assert_eq!(grpc.as_deref(), Some("0"));
                }
                assert_eq!(status, 200);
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
    (elapsed, latencies)
}

fn main() {
    let concurrency: Vec<usize> = std::env::var("ORRERY_BENCH_CONCURRENCY")
        .unwrap_or_else(|_| "1,16,64".to_owned())
        .split(',')
        .filter_map(|c| c.trim().parse().ok())
        .collect();
    let per_client = env_u64("ORRERY_BENCH_REQUESTS", 20) as usize;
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
    let (ch, pg, archive, ingest, key, http_addr, grpc_addr) = server.block_on(async {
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
        let blob = BlobStore::open(&Url::from_directory_path(dir.path()).unwrap())
            .await
            .unwrap();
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
        let state = AppState::new(AppParts {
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
        });
        let http = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http_addr = http.local_addr().unwrap();
        let router = orrery_api::router(state.clone());
        tokio::spawn(async move { axum::serve(http, router).await });
        let grpc = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let grpc_addr = grpc.local_addr().unwrap();
        tokio::spawn(orrery_api::otlp::grpc::serve(
            grpc,
            state,
            std::future::pending(),
        ));
        (ch, pg, archive, ingest, key, http_addr, grpc_addr)
    });

    let single = std::env::var_os("ORRERY_BENCH_SINGLE_SPAN").is_some();
    let spans_per_export = if single { 1 } else { TRACES * 2 };
    println!("## OTLP ingest ({spans_per_export} spans per export, gzip)\n");
    println!(
        "| Transport | Clients | Exports | Seconds | Exports/s | Spans/s | Message MB/s | Sent MB/s | p50 ms | p99 ms |"
    );
    println!("| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |");
    let key: Arc<str> = key.into();
    let mut rng = Rng(0x0dd5_eed5_1234_5678);
    for transport in [Transport::Http, Transport::Grpc] {
        for &clients_n in &concurrency {
            let exports: Arc<Vec<Export>> = Arc::new(
                (0..clients_n * per_client)
                    .map(|_| export(&mut rng, single))
                    .collect(),
            );
            let (url, name) = match transport {
                Transport::Http => (
                    format!("http://{http_addr}/v1/traces"),
                    "OTLP/HTTP protobuf",
                ),
                Transport::Grpc => (
                    format!(
                        "http://{grpc_addr}/opentelemetry.proto.collector.trace.v1.TraceService/Export"
                    ),
                    "OTLP/gRPC",
                ),
            };
            let (elapsed, latencies) = clients.block_on(async {
                let client = Client::builder(TokioExecutor::new())
                    .pool_max_idle_per_host(clients_n)
                    .http2_only(transport == Transport::Grpc)
                    .build_http();
                run(
                    client,
                    transport,
                    url.into(),
                    Arc::clone(&key),
                    Arc::clone(&exports),
                    clients_n,
                )
                .await
            });
            let seconds = elapsed.as_secs_f64();
            let message: usize = exports.iter().map(|e| e.message_bytes).sum();
            let sent: usize = exports.iter().map(|e| e.compressed.len()).sum();
            println!(
                "| {name} | {clients_n} | {} | {seconds:.2} | {:.1} | {:.0} | {:.1} | {:.1} | {:.1} | {:.1} |",
                exports.len(),
                exports.len() as f64 / seconds,
                (exports.len() * spans_per_export) as f64 / seconds,
                message as f64 / seconds / 1e6,
                sent as f64 / seconds / 1e6,
                percentile(&latencies, 50.0).as_secs_f64() * 1e3,
                percentile(&latencies, 99.0).as_secs_f64() * 1e3,
            );
        }
    }
    let counters = ingest.counters();
    println!(
        "\nAccepted {} spans, rejected {}.",
        counters.accepted,
        counters.rejected_total()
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
