//! Storage benchmark against the real ClickHouse from
//! `deploy/docker-compose.yml` (see `docs/benchmarks.md`).
//!
//! 1. Compares write strategies on the same workload: the group-commit
//!    writer, ClickHouse asynchronous inserts (`async_insert=1`,
//!    `wait_for_async_insert=1`) and one synchronous insert per request.
//! 2. Ingests `ORRERY_BENCH_EVENTS` (default 1,000,000) events through the
//!    group-commit writer from concurrent producers and reports events/s.
//! 3. Measures p50/p99 latencies of the read paths on that data.
//!
//! ```sh
//! just dev-up
//! cargo bench -p orrery-storage --bench storage
//! ```
//!
//! Settings: `ORRERY_BENCH_EVENTS`, `ORRERY_BENCH_COMPARE_EVENTS`
//! (200,000), `ORRERY_BENCH_COMPARE_WRITERS` (`64,512,2048` producer
//! counts compared), `ORRERY_BENCH_WRITERS` (2,048 concurrent producers for
//! the main ingest),
//! `ORRERY_BENCH_BATCH` (100 events per request), `ORRERY_BENCH_ITERATIONS`
//! (50 per query), `ORRERY_BENCH_KEEP=1` keeps the databases; writer
//! tuning: `ORRERY_BENCH_CONCURRENCY` (8 inserts at once),
//! `ORRERY_BENCH_MAX_BATCH_BYTES` (8 MiB), `ORRERY_BENCH_FLUSH_MS` (250).
//! Connection:
//! `ORRERY_CLICKHOUSE_URL`, `ORRERY_CLICKHOUSE_USER`,
//! `ORRERY_CLICKHOUSE_PASSWORD`.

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
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::too_many_lines
)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use orrery_core::filter::RunFilter;
use orrery_core::ids::{ProjectId, RunId, TraceId, WorkspaceId, WorkspaceScope};
use orrery_core::query::{RunQuery, TimeRange};
use orrery_core::stats::{StatsInterval, StatsQuery};
use orrery_core::thread::ThreadQuery;
use orrery_core::time::Timestamp;
use orrery_storage::testing::workload::{EVENTS_PER_TRACE, Rng, Workload};
use orrery_storage::{ClickHouseConfig, ClickHouseStorage, Storage, WriteBatch, WriterConfig};
use uuid::Uuid;

const DAY_MICROS: i64 = 86_400_000_000;

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn env_or(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.to_owned())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    GroupCommit,
    /// The group-commit writer with every write urgent, as single
    /// operations (`POST /runs`, one-span OTLP exports) are.
    Urgent,
    AsyncInsert,
    SyncPerRequest,
}

impl Mode {
    fn name(self) -> &'static str {
        match self {
            Self::GroupCommit => "group-commit writer",
            Self::Urgent => "group-commit writer, urgent writes",
            Self::AsyncInsert => "ClickHouse async_insert (wait)",
            Self::SyncPerRequest => "one INSERT per request",
        }
    }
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

struct IngestReport {
    /// Events stored.
    events: u64,
    /// Requests that failed (not retried).
    failed: u64,
    elapsed: Duration,
    latencies: Vec<Duration>,
    sample_traces: Vec<TraceId>,
}

/// Ingests `events` events from `writers` concurrent producers sending
/// `batch` events per request.
async fn ingest(
    storage: &ClickHouseStorage,
    workload: &Arc<Workload>,
    mode: Mode,
    events: u64,
    writers: u64,
    batch: u64,
) -> IngestReport {
    let traces_total = events / EVENTS_PER_TRACE;
    let traces_per_batch = (batch / EVENTS_PER_TRACE).max(1);
    let started = Instant::now();
    let tasks: Vec<_> = (0..writers)
        .map(|writer| {
            let storage = storage.clone();
            let workload = Arc::clone(workload);
            tokio::spawn(async move {
                let mut rng = Rng(0x9e37_79b9_7f4a_7c15 ^ (writer + 1));
                let mut latencies = Vec::new();
                let mut samples = Vec::new();
                let mut failed: (u64, u64) = (0, 0);
                let mut index = writer;
                while index < traces_total {
                    let mut events =
                        Vec::with_capacity((traces_per_batch * EVENTS_PER_TRACE) as usize);
                    for _ in 0..traces_per_batch {
                        if index >= traces_total {
                            break;
                        }
                        let (trace, trace_events) = workload.trace(&mut rng, index);
                        if index.is_multiple_of(997) {
                            samples.push(trace);
                        }
                        events.extend(trace_events);
                        index += writers;
                    }
                    // Requests of `batch` events (fewer than a trace's
                    // events: each event alone).
                    for chunk in events.chunks(batch.max(1) as usize) {
                        let count = chunk.len() as u64;
                        let mut batch = WriteBatch::of_events(workload.scope, chunk.to_vec());
                        batch.urgent = mode == Mode::Urgent;
                        let sent = Instant::now();
                        let result = match mode {
                            Mode::GroupCommit | Mode::Urgent => storage.write(batch).await,
                            Mode::AsyncInsert => storage.insert_unbatched(&batch, true).await,
                            Mode::SyncPerRequest => storage.insert_unbatched(&batch, false).await,
                        };
                        match result {
                            Ok(()) => latencies.push(sent.elapsed()),
                            Err(err) => {
                                if failed.0 == 0 {
                                    eprintln!("write failed: {err} {:?}", err.diagnostic());
                                }
                                failed = (failed.0 + 1, failed.1 + count);
                            }
                        }
                    }
                }
                (latencies, samples, failed)
            })
        })
        .collect();
    let mut latencies = Vec::new();
    let mut sample_traces = Vec::new();
    let (mut failed, mut failed_events) = (0, 0);
    for task in tasks {
        let (mut l, mut s, (requests, events)) = task.await.unwrap();
        latencies.append(&mut l);
        sample_traces.append(&mut s);
        failed += requests;
        failed_events += events;
    }
    let elapsed = started.elapsed();
    latencies.sort_unstable();
    IngestReport {
        events: traces_total * EVENTS_PER_TRACE - failed_events,
        failed,
        elapsed,
        latencies,
        sample_traces,
    }
}

fn client(database: &str) -> clickhouse::Client {
    clickhouse::Client::default()
        .with_url(env_or("ORRERY_CLICKHOUSE_URL", "http://127.0.0.1:18123"))
        .with_user(env_or("ORRERY_CLICKHOUSE_USER", "orrery"))
        .with_password(env_or("ORRERY_CLICKHOUSE_PASSWORD", "orrery-dev"))
        .with_database(database)
}

async fn active_parts(database: &str) -> u64 {
    client(database)
        .query_raw(
            "SELECT count() FROM system.parts WHERE database = currentDatabase() \
             AND table IN ('run_events', 'runs') AND active",
        )
        .fetch_one()
        .await
        .unwrap()
}

async fn fresh_storage() -> (String, ClickHouseStorage) {
    let name = format!("orrery_bench_{}", Uuid::new_v4().simple());
    let config = ClickHouseConfig {
        url: env_or("ORRERY_CLICKHOUSE_URL", "http://127.0.0.1:18123"),
        user: env_or("ORRERY_CLICKHOUSE_USER", "orrery"),
        password: env_or("ORRERY_CLICKHOUSE_PASSWORD", "orrery-dev").into(),
        database: name.clone(),
        reads: orrery_storage::ReadLimits::default(),
        query_timeout: Duration::from_secs(120),
        writer: WriterConfig {
            max_concurrent_inserts: env_u64("ORRERY_BENCH_CONCURRENCY", 8) as usize,
            max_batch_bytes: env_u64("ORRERY_BENCH_MAX_BATCH_BYTES", 8 * 1024 * 1024) as usize,
            flush_interval: Duration::from_millis(env_u64("ORRERY_BENCH_FLUSH_MS", 250)),
            ..WriterConfig::default()
        },
    };
    let storage = ClickHouseStorage::new(config).unwrap();
    storage.migrate().await.unwrap();
    (name, storage)
}

async fn drop_database(name: &str) {
    if std::env::var_os("ORRERY_BENCH_KEEP").is_none() {
        client("default")
            .query_raw(&format!("DROP DATABASE IF EXISTS {name}"))
            .execute()
            .await
            .unwrap();
    }
}

fn workload() -> Arc<Workload> {
    Arc::new(Workload {
        scope: WorkspaceScope::new(WorkspaceId::new_v7()),
        project: ProjectId::new_v7(),
        now: Timestamp::now(),
        rootless_percent: 0,
    })
}

fn print_row(producers: u64, mode: Mode, report: &IngestReport, parts: u64) {
    println!(
        "| {producers} | {} | {} | {:.2} | {:.0} | {} | {} | {} | {parts} |",
        mode.name(),
        report.events,
        report.elapsed.as_secs_f64(),
        report.events as f64 / report.elapsed.as_secs_f64(),
        ms(percentile(&report.latencies, 50.0)),
        ms(percentile(&report.latencies, 99.0)),
        report.failed,
    );
}

async fn timed<F, Fut, T>(iterations: u64, mut f: F) -> (Duration, Duration)
where
    F: FnMut(u64) -> Fut,
    Fut: std::future::Future<Output = T>,
{
    // One warm-up call.
    let _ = f(0).await;
    let mut samples = Vec::with_capacity(iterations as usize);
    for i in 0..iterations {
        let started = Instant::now();
        let _ = f(i + 1).await;
        samples.push(started.elapsed());
    }
    samples.sort_unstable();
    (percentile(&samples, 50.0), percentile(&samples, 99.0))
}

#[tokio::main]
async fn main() {
    let events = env_u64("ORRERY_BENCH_EVENTS", 1_000_000);
    let compare_events = env_u64("ORRERY_BENCH_COMPARE_EVENTS", 200_000);
    let writers = env_u64("ORRERY_BENCH_WRITERS", 2_048);
    let batch = env_u64("ORRERY_BENCH_BATCH", 100);
    let iterations = env_u64("ORRERY_BENCH_ITERATIONS", 50);

    println!("## Write strategies ({compare_events} events, {batch} events per request)\n");
    println!(
        "| Producers | Strategy | Events | Seconds | Events/s | Request p50 ms | Request p99 ms | Failed requests | Active parts after |"
    );
    println!("| --- | --- | --- | --- | --- | --- | --- | --- | --- |");
    let compare_writers: Vec<u64> = env_or("ORRERY_BENCH_COMPARE_WRITERS", "64,512,2048")
        .split(',')
        .filter_map(|w| w.trim().parse().ok())
        .collect();
    for producers in compare_writers {
        for mode in [Mode::GroupCommit, Mode::AsyncInsert, Mode::SyncPerRequest] {
            // One INSERT per request creates two parts per request; keep
            // it small enough not to hit ClickHouse's too-many-parts limit.
            let count = match mode {
                Mode::SyncPerRequest => compare_events.min(40_000),
                _ => compare_events,
            };
            let (name, storage) = fresh_storage().await;
            let report = ingest(&storage, &workload(), mode, count, producers, batch).await;
            storage.shutdown().await;
            print_row(producers, mode, &report, active_parts(&name).await);
            drop_database(&name).await;
        }
    }

    // Single operations: one-event urgent writes, as `POST /runs` and
    // one-span OTLP exports send them.
    println!("\n## Single-operation writes ({compare_events} events, one per request)\n");
    println!(
        "| Producers | Strategy | Events | Seconds | Events/s | Request p50 ms | Request p99 ms | Failed requests | Active parts after |"
    );
    println!("| --- | --- | --- | --- | --- | --- | --- | --- | --- |");
    for producers in [64, 256] {
        let (name, storage) = fresh_storage().await;
        let count = compare_events.min(20_000);
        let report = ingest(&storage, &workload(), Mode::Urgent, count, producers, 1).await;
        storage.shutdown().await;
        print_row(producers, Mode::Urgent, &report, active_parts(&name).await);
        drop_database(&name).await;
    }

    let (name, storage) = fresh_storage().await;
    let load = workload();
    let report = ingest(&storage, &load, Mode::GroupCommit, events, writers, batch).await;
    println!(
        "\n## Ingest through the group-commit writer ({writers} producers, {batch} events per request)\n"
    );
    println!(
        "{} events ({} runs, {} traces) in {:.2} s: **{:.0} events/s**; request latency p50 {} ms, p99 {} ms; {} active parts in run_events and runs after ingest.\n",
        report.events,
        report.events / 2,
        report.events / EVENTS_PER_TRACE,
        report.elapsed.as_secs_f64(),
        report.events as f64 / report.elapsed.as_secs_f64(),
        ms(percentile(&report.latencies, 50.0)),
        ms(percentile(&report.latencies, 99.0)),
        active_parts(&name).await,
    );

    let scope = load.scope;
    let last_day = TimeRange {
        from: load.now.saturating_add_micros(-DAY_MICROS),
        to: load.now.saturating_add_micros(1),
    };
    let week = TimeRange {
        from: load.now.saturating_add_micros(-7 * DAY_MICROS),
        to: load.now.saturating_add_micros(1),
    };
    let list = {
        let mut q = RunQuery::new(vec![load.project], last_day);
        q.root_only = true;
        q
    };
    let filtered = {
        let mut q = RunQuery::new(vec![load.project], last_day);
        q.filter = Some(
            serde_json::from_value::<RunFilter>(serde_json::json!({
                "op": "and",
                "filters": [
                    {"op": "eq", "field": "run_type", "value": "llm"},
                    {"op": "gt", "field": "latency_ms", "value": 1500}
                ]
            }))
            .unwrap(),
        );
        q
    };
    let search_day = {
        let mut q = RunQuery::new(vec![load.project], last_day);
        q.search = Some("refund".to_owned());
        q
    };
    let search_week = RunQuery {
        time_range: week,
        ..search_day.clone()
    };
    let stats = StatsQuery {
        from: week.from,
        to: week.to,
        interval: StatsInterval::OneHour,
        root_only: true,
    };
    let traces = report.sample_traces.clone();

    println!("## Query latency ({iterations} iterations each, after one warm-up)\n");
    println!("| Query | p50 ms | p99 ms | Result |");
    println!("| --- | --- | --- | --- |");
    let page = storage.query_runs(&scope, &list).await.unwrap();
    let (p50, p99) = timed(iterations, |_| storage.query_runs(&scope, &list)).await;
    println!(
        "| Runs list: root runs, last 24 h, newest 50, with feedback stats | {} | {} | {} runs |",
        ms(p50),
        ms(p99),
        page.items.len()
    );
    let page = storage.query_runs(&scope, &list).await.unwrap();
    let deep = RunQuery {
        cursor: page.next_cursor.clone(),
        ..list.clone()
    };
    let (p50, p99) = timed(iterations, |_| storage.query_runs(&scope, &deep)).await;
    println!(
        "| Runs list, second page (cursor) | {} | {} | |",
        ms(p50),
        ms(p99)
    );
    let page = storage.query_runs(&scope, &filtered).await.unwrap();
    let (p50, p99) = timed(iterations, |_| storage.query_runs(&scope, &filtered)).await;
    println!(
        "| Filtered list: llm runs slower than 1.5 s, last 24 h | {} | {} | {} runs |",
        ms(p50),
        ms(p99),
        page.items.len()
    );
    let page = storage.query_runs(&scope, &search_day).await.unwrap();
    let (p50, p99) = timed(iterations, |_| storage.query_runs(&scope, &search_day)).await;
    println!(
        "| Full-text search \"refund\", last 24 h | {} | {} | {} runs |",
        ms(p50),
        ms(p99),
        page.items.len()
    );
    let page = storage.query_runs(&scope, &search_week).await.unwrap();
    let (p50, p99) = timed(iterations, |_| storage.query_runs(&scope, &search_week)).await;
    println!(
        "| Full-text search \"refund\", last 7 days | {} | {} | {} runs |",
        ms(p50),
        ms(p99),
        page.items.len()
    );
    let (p50, p99) = timed(iterations, |i| {
        let trace = traces[(i as usize) % traces.len()];
        let storage = storage.clone();
        async move { storage.get_trace(&scope, trace).await.unwrap() }
    })
    .await;
    println!("| Trace tree load (4 runs) | {} | {} | |", ms(p50), ms(p99));
    let (p50, p99) = timed(iterations, |i| {
        let trace = traces[(i as usize) % traces.len()];
        let storage = storage.clone();
        async move {
            storage
                .get_run(&scope, RunId::from_uuid(trace.as_uuid()), Some(trace))
                .await
                .unwrap()
        }
    })
    .await;
    println!(
        "| Run detail by id with trace hint | {} | {} | |",
        ms(p50),
        ms(p99)
    );
    let (p50, p99) = timed(iterations, |i| {
        let trace = traces[(i as usize) % traces.len()];
        let storage = storage.clone();
        async move {
            storage
                .get_run(&scope, RunId::from_uuid(trace.as_uuid()), None)
                .await
                .unwrap()
        }
    })
    .await;
    println!(
        "| Run detail by id without trace hint | {} | {} | |",
        ms(p50),
        ms(p99)
    );
    let (p50, p99) = timed(iterations, |_| {
        storage.project_stats(&scope, load.project, &stats)
    })
    .await;
    println!(
        "| Project stats: 7 days in 1 h buckets | {} | {} | 169 buckets |",
        ms(p50),
        ms(p99)
    );
    let threads = ThreadQuery::new(last_day);
    let page = storage
        .query_threads(&scope, load.project, &threads)
        .await
        .unwrap();
    let (p50, p99) = timed(iterations, |_| {
        storage.query_threads(&scope, load.project, &threads)
    })
    .await;
    println!(
        "| Threads: last 24 h, most recent 50 | {} | {} | {} threads |",
        ms(p50),
        ms(p99),
        page.items.len()
    );

    storage.shutdown().await;
    drop_database(&name).await;
}
