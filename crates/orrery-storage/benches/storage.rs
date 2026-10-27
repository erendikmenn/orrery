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

#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::too_many_lines
)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use orrery_core::dotted_order::DottedOrder;
use orrery_core::filter::RunFilter;
use orrery_core::ids::{
    EventId, ProjectId, RequestId, RunId, TraceId, WorkspaceId, WorkspaceScope,
};
use orrery_core::query::{RunQuery, TimeRange};
use orrery_core::run::{
    EventKind, EventSource, Payload, RunEvent, RunFields, RunIdentity, RunType, event_time,
};
use orrery_core::stats::{StatsInterval, StatsQuery};
use orrery_core::thread::ThreadQuery;
use orrery_core::time::Timestamp;
use orrery_core::usage::{CostUsage, TokenUsage, Usd};
use orrery_storage::{ClickHouseConfig, ClickHouseStorage, Storage, WriteBatch, WriterConfig};
use uuid::Uuid;

const EVENTS_PER_TRACE: u64 = 8;
const DAY_MICROS: i64 = 86_400_000_000;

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
    "password",
    "billing",
    "subscription",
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
    "workout",
    "contract",
    "review",
    "policy",
    "privacy",
    "security",
    "latency",
    "throughput",
    "cluster",
];

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn env_or(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.to_owned())
}

/// xorshift64*, so every run generates the same data.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn words(&mut self, n: usize) -> String {
        (0..n)
            .map(|_| WORDS[self.below(WORDS.len() as u64) as usize])
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// The benchmark's synthetic workload: traces of a chain root with an
/// llm, a tool and another llm child; every run sends a start and an end
/// (8 events per trace), spread over the last 7 days.
struct Workload {
    scope: WorkspaceScope,
    project: ProjectId,
    now: Timestamp,
}

impl Workload {
    fn trace(&self, rng: &mut Rng, index: u64) -> (TraceId, Vec<RunEvent>) {
        let start = self
            .now
            .saturating_add_micros(-(rng.below(7 * DAY_MICROS as u64) as i64));
        let root_id = RunId::new_v7();
        let trace = TraceId::from_uuid(root_id.as_uuid());
        let root_order = DottedOrder::root(start, root_id);
        let thread = index
            .is_multiple_of(4)
            .then(|| format!("thread-{}", rng.below(2_000)));
        let user = format!("user-{}", rng.below(500));
        let mut question = rng.words(30);
        if rng.below(100) == 0 {
            question.push_str(" refund");
        }
        let mut events = Vec::with_capacity(EVENTS_PER_TRACE as usize);
        let request = RequestId::new_v7();
        let mut op = 0_u32;
        let mut push = |identity: RunIdentity, kind: EventKind, fields: RunFields| {
            let received = self.now;
            events.push(RunEvent {
                event_time: event_time(kind, identity.start_time, fields.end_time, None, received),
                identity,
                event_id: EventId::derive(request, op),
                seq: u64::from(op),
                kind,
                received_at: received,
                source: EventSource::Langsmith,
                request_id: request,
                fields,
            });
            op += 1;
        };
        let identity = |run: RunId, start: Timestamp| RunIdentity {
            workspace_id: self.scope.workspace_id(),
            project_id: self.project,
            trace_id: trace,
            run_id: run,
            start_time: start,
        };
        let metadata = Some(
            [("user".to_owned(), user)]
                .into_iter()
                .chain(thread.clone().map(|t| ("thread_id".to_owned(), t)))
                .collect(),
        );

        let mut cursor = start;
        let mut child_ends = start;
        for (position, run_type) in ["llm", "tool", "llm"].iter().enumerate() {
            let child_start = cursor.saturating_add_micros(1_000);
            let latency = 50_000 + rng.below(2_000_000) as i64;
            let child_end = child_start.saturating_add_micros(latency);
            cursor = child_end;
            child_ends = child_end;
            let child = RunId::new_v7();
            let order = root_order.child(child_start, child);
            let base = RunFields {
                name: Some(format!("{run_type}-{position}")),
                run_type: Some(RunType::new(*run_type)),
                parent_run_id: Some(root_id),
                dotted_order: Some(order.to_text()),
                thread_id: thread.clone(),
                model: (*run_type == "llm").then(|| "claude-haiku".to_owned()),
                metadata: metadata.clone(),
                tags: Some(vec!["bench".to_owned()]),
                ..RunFields::default()
            };
            push(
                identity(child, child_start),
                EventKind::Start,
                RunFields {
                    inputs: Some(Payload::inline(format!(
                        "{{\"messages\":[{{\"role\":\"user\",\"content\":\"{}\"}}]}}",
                        rng.words(20)
                    ))),
                    ..base.clone()
                },
            );
            let tokens = 50 + rng.below(1_000);
            push(
                identity(child, child_start),
                EventKind::End,
                RunFields {
                    end_time: Some(child_end),
                    outputs: Some(Payload::inline(format!(
                        "{{\"content\":\"{}\"}}",
                        rng.words(25)
                    ))),
                    tokens: TokenUsage {
                        prompt_tokens: (*run_type == "llm").then_some(tokens * 3 / 4),
                        completion_tokens: (*run_type == "llm").then_some(tokens / 4),
                        total_tokens: (*run_type == "llm").then_some(tokens),
                    },
                    cost: CostUsage {
                        total_cost: (*run_type == "llm")
                            .then(|| Usd::from_nanos(tokens as i64 * 1_000)),
                        ..CostUsage::default()
                    },
                    ..base
                },
            );
        }
        let root_fields = RunFields {
            name: Some("agent".to_owned()),
            run_type: Some(RunType::chain()),
            dotted_order: Some(root_order.to_text()),
            thread_id: thread,
            metadata,
            tags: Some(vec!["bench".to_owned(), "prod".to_owned()]),
            ..RunFields::default()
        };
        push(
            identity(root_id, start),
            EventKind::Start,
            RunFields {
                inputs: Some(Payload::inline(format!("{{\"question\":\"{question}\"}}"))),
                ..root_fields.clone()
            },
        );
        let failed = rng.below(100) == 0;
        push(
            identity(root_id, start),
            EventKind::End,
            RunFields {
                end_time: Some(child_ends.saturating_add_micros(500)),
                outputs: Some(Payload::inline(format!(
                    "{{\"answer\":\"{}\"}}",
                    rng.words(40)
                ))),
                error: failed.then(|| Payload::inline("\"tool timeout exceeded\"")),
                ..root_fields
            },
        );
        (trace, events)
    }
}

#[derive(Clone, Copy)]
enum Mode {
    GroupCommit,
    AsyncInsert,
    SyncPerRequest,
}

impl Mode {
    fn name(self) -> &'static str {
        match self {
            Self::GroupCommit => "group-commit writer",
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
    events: u64,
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
                    let batch = WriteBatch::of_events(workload.scope, events);
                    let sent = Instant::now();
                    let result = match mode {
                        Mode::GroupCommit => storage.write(batch).await,
                        Mode::AsyncInsert => storage.insert_unbatched(&batch, true).await,
                        Mode::SyncPerRequest => storage.insert_unbatched(&batch, false).await,
                    };
                    if let Err(err) = result {
                        panic!("write failed: {err} {:?}", err.diagnostic());
                    }
                    latencies.push(sent.elapsed());
                }
                (latencies, samples)
            })
        })
        .collect();
    let mut latencies = Vec::new();
    let mut sample_traces = Vec::new();
    for task in tasks {
        let (mut l, mut s) = task.await.unwrap();
        latencies.append(&mut l);
        sample_traces.append(&mut s);
    }
    let elapsed = started.elapsed();
    latencies.sort_unstable();
    IngestReport {
        events: traces_total * EVENTS_PER_TRACE,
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
    })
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
        "| Producers | Strategy | Events | Seconds | Events/s | Request p50 ms | Request p99 ms | Active parts after |"
    );
    println!("| --- | --- | --- | --- | --- | --- | --- | --- |");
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
            println!(
                "| {producers} | {} | {} | {:.2} | {:.0} | {} | {} | {} |",
                mode.name(),
                report.events,
                report.elapsed.as_secs_f64(),
                report.events as f64 / report.elapsed.as_secs_f64(),
                ms(percentile(&report.latencies, 50.0)),
                ms(percentile(&report.latencies, 99.0)),
                active_parts(&name).await,
            );
            drop_database(&name).await;
        }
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
