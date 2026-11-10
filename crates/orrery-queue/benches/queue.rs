//! Job queue benchmark against the real Postgres from
//! `deploy/docker-compose.yml` (see `docs/benchmarks.md`).
//!
//! Workers are concurrent tasks of one process sharing one pool, as the
//! worker API of one `api` process does: each leases one job at a time
//! (`max_jobs` 1, no long poll unless said) and completes it at once, so
//! the numbers are the queue's own cost per job. Scenarios:
//!
//! 1. **Throughput**: 20,000 jobs over 16 workspaces, drained by 8, 32 and
//!    128 workers; jobs/s and the latency of lease and completion calls.
//! 2. **Two-tenant fairness**: a workspace with 5,000 jobs, then a second
//!    one with 200; the second's share of the leases while it has jobs.
//! 3. **Single-tenant backlog**: 10,000 jobs in one workspace, 32 and 128
//!    workers; the rate of empty leases while jobs are queued.
//! 4. **Rate-limited backlog**: 2,000 jobs limited to 120 requests a
//!    minute next to 2,000 unlimited jobs of another workspace, workers
//!    long-polling, every job making one LLM call's accounting (a job
//!    that makes no call gives its reservation back); what each workspace
//!    gets and how often leases run.
//! 5. **Strict priority**: interactive jobs arriving faster than 8 workers
//!    drain them starve the same workspace's backfill jobs; another
//!    workspace's backfill jobs are not starved.
//! 6. **Seeded retention horizon** (ADR 0033 gates G2-G4): terminal jobs
//!    finished past the 30-day horizon over 16 workspaces, and compacted
//!    receipts of one rule, seeded with SQL; table sizes after a vacuum,
//!    the lease plans, a 32-worker lease run on top, the compactor's drain
//!    rate under that lease load and alone, and `rule_stats` latency and
//!    plan over the receipts.
//!
//! ```sh
//! just dev-up
//! cargo bench -p orrery-queue --bench queue
//! ```
//!
//! Settings: `ORRERY_BENCH_POOL` (Postgres connections, 10: the default
//! of `ORRERY_DATABASE_MAX_CONNECTIONS`), `ORRERY_BENCH_THREADS` (8),
//! `ORRERY_BENCH_SCENARIOS` (`1,2,3,4,5`; 6 runs only when named),
//! `ORRERY_BENCH_HORIZON_JOBS` and `ORRERY_BENCH_HORIZON_RECEIPTS` (the
//! seeded terminal jobs and compacted receipts of scenario 6, 1,000,000
//! each), `ORRERY_BENCH_DRAIN_SECONDS` (60). Connection:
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

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use orrery_core::ids::{CredentialId, WorkspaceId, WorkspaceScope};
use orrery_core::job::{JobKind, Priority, RateLimit};
use orrery_meta::testing::TestDatabase;
use orrery_meta::{MetaStore, PostgresConfig};
use orrery_queue::{
    CallUsage, Fence, Holder, JobQueue, LeaseRequest, MAX_ENQUEUE, NewJob, QueueConfig,
};
use serde_json::json;

fn env_or<T: std::str::FromStr>(name: &str, default: T) -> T {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn kind() -> JobKind {
    JobKind::new(JobKind::CREDENTIAL_CHECK).unwrap()
}

/// A workspace of a fresh organization.
async fn workspace(meta: &MetaStore) -> WorkspaceScope {
    let name = format!("ws-{}", uuid::Uuid::now_v7().simple());
    let org = meta.organizations().create(&name).await.unwrap();
    let workspace = meta.workspaces().create(org.id, &name).await.unwrap();
    #[allow(clippy::disallowed_methods)]
    workspace.scope()
}

/// Enqueues `n` jobs into `scope`, each shaped by `shape`.
async fn fill(
    queue: &JobQueue,
    scope: &WorkspaceScope,
    n: usize,
    tag: &str,
    shape: impl Fn(&mut NewJob),
) {
    let mut start = 0;
    while start < n {
        let end = (start + MAX_ENQUEUE.min(2_000)).min(n);
        let jobs: Vec<NewJob> = (start..end)
            .map(|i| {
                let mut job = NewJob::new(kind(), format!("{tag}-{i}"));
                shape(&mut job);
                job
            })
            .collect();
        queue.enqueue(scope, &jobs).await.unwrap();
        start = end;
    }
}

/// Latencies in microseconds.
#[derive(Default)]
struct Samples(Vec<u64>);

impl Samples {
    fn add(&mut self, d: Duration) {
        self.0.push(d.as_micros() as u64);
    }

    fn quantile_ms(&mut self, q: f64) -> f64 {
        if self.0.is_empty() {
            return 0.0;
        }
        self.0.sort_unstable();
        let at = ((self.0.len() - 1) as f64 * q).round() as usize;
        self.0[at] as f64 / 1_000.0
    }
}

/// What the workers saw.
#[derive(Default)]
struct Stats {
    lease: Samples,
    complete: Samples,
    leases: usize,
    empty: usize,
    /// Completed jobs in order: (workspace, priority, when).
    done: Vec<(WorkspaceId, Priority, Duration)>,
}

/// How a worker behaves.
#[derive(Clone, Copy)]
struct Behaviour {
    wait: Duration,
    /// Make one LLM call's accounting per job (reserve, report usage), as
    /// a job that calls through the proxy does.
    call: bool,
    /// Stop after this many consecutive empty leases (0: only `stop`).
    stop_after_empty: usize,
}

/// One worker: leases one job at a time and completes it, until `stop`
/// is set or it saw `stop_after_empty` empty leases in a row.
async fn worker(
    queue: JobQueue,
    id: usize,
    behaviour: Behaviour,
    stop: Arc<AtomicBool>,
    started: Instant,
    stats: Arc<Mutex<Stats>>,
) {
    let holder = Holder::new("bench", &format!("w{id}")).unwrap();
    let request = LeaseRequest {
        holder: holder.clone(),
        kinds: vec![kind()],
        max_jobs: 1,
        lease_for: Duration::from_secs(300),
        wait: behaviour.wait,
    };
    let mut local = Stats::default();
    let mut empties = 0;
    while !stop.load(Ordering::Relaxed) {
        let t = Instant::now();
        let leased = queue.lease(&request).await.unwrap();
        local.lease.add(t.elapsed());
        local.leases += 1;
        if leased.is_empty() {
            local.empty += 1;
            empties += 1;
            if behaviour.stop_after_empty > 0 && empties >= behaviour.stop_after_empty {
                break;
            }
            continue;
        }
        empties = 0;
        for job in leased {
            let fence = Fence {
                job_id: job.job.id,
                holder: holder.clone(),
                attempt: job.job.attempts,
            };
            if behaviour.call {
                let access = queue
                    .job_access(&job.key, Some("bench"))
                    .await
                    .unwrap()
                    .unwrap();
                let reservation = queue.begin_call(&access).await.unwrap();
                let usage = CallUsage::Reported {
                    prompt_tokens: 5,
                    completion_tokens: 5,
                };
                queue.finish_call(&reservation, usage).await.unwrap();
            }
            let t = Instant::now();
            queue.complete(&fence, &json!({"ok": true})).await.unwrap();
            local.complete.add(t.elapsed());
            local
                .done
                .push((job.job.workspace_id, job.job.priority, started.elapsed()));
        }
    }
    let mut stats = stats.lock().unwrap();
    stats.lease.0.extend(local.lease.0);
    stats.complete.0.extend(local.complete.0);
    stats.leases += local.leases;
    stats.empty += local.empty;
    stats.done.extend(local.done);
}

/// Runs `workers` workers until they stop by themselves or `limit`
/// passes; the stats and the elapsed time.
async fn run(
    queue: &JobQueue,
    workers: usize,
    behaviour: Behaviour,
    limit: Duration,
) -> (Stats, Duration) {
    let stop = Arc::new(AtomicBool::new(false));
    let stats = Arc::new(Mutex::new(Stats::default()));
    let started = Instant::now();
    let tasks: Vec<_> = (0..workers)
        .map(|id| {
            tokio::spawn(worker(
                queue.clone(),
                id,
                behaviour,
                Arc::clone(&stop),
                started,
                Arc::clone(&stats),
            ))
        })
        .collect();
    let all = futures_join(tasks);
    if tokio::time::timeout(limit, all).await.is_err() {
        stop.store(true, Ordering::Relaxed);
        queue.close();
    }
    // Wait for the stragglers.
    while Arc::strong_count(&stats) > 1 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let elapsed = started.elapsed();
    let stats = Arc::try_unwrap(stats)
        .ok()
        .expect("workers done")
        .into_inner()
        .unwrap();
    (stats, elapsed)
}

async fn futures_join(tasks: Vec<tokio::task::JoinHandle<()>>) {
    for task in tasks {
        task.await.unwrap();
    }
}

/// A queue over a pool of `pool` connections to the database of `db`.
async fn queue(db: &TestDatabase, pool: u32) -> JobQueue {
    let pool = orrery_meta::connect(&PostgresConfig {
        url: db.config.url.clone(),
        max_connections: pool,
        acquire_timeout: Duration::from_secs(60),
    })
    .await
    .unwrap();
    JobQueue::new(pool, QueueConfig::default())
}

async fn throughput(db: &TestDatabase, pool: u32) {
    println!("\n## 1. Throughput (20,000 jobs over 16 workspaces, pool {pool})\n");
    println!(
        "| Workers | Jobs | Seconds | Jobs/s | Lease p50 ms | Lease p99 ms | Complete p50 ms | Complete p99 ms | Empty leases while queued |"
    );
    println!("| --- | --- | --- | --- | --- | --- | --- | --- | --- |");
    for workers in [8, 32, 128] {
        let q = queue(db, pool).await;
        let mut scopes = Vec::new();
        for _ in 0..16 {
            scopes.push(workspace(&db.meta).await);
        }
        for (i, scope) in scopes.iter().enumerate() {
            fill(&q, scope, 1_250, &format!("t{workers}-{i}"), |_| {}).await;
        }
        let behaviour = Behaviour {
            wait: Duration::ZERO,
            call: false,
            stop_after_empty: 3,
        };
        let (mut stats, elapsed) = run(&q, workers, behaviour, Duration::from_secs(600)).await;
        let jobs = stats.done.len();
        println!(
            "| {workers} | {jobs} | {:.1} | {:.0} | {:.1} | {:.1} | {:.1} | {:.1} | {} |",
            elapsed.as_secs_f64(),
            jobs as f64 / elapsed.as_secs_f64(),
            stats.lease.quantile_ms(0.5),
            stats.lease.quantile_ms(0.99),
            stats.complete.quantile_ms(0.5),
            stats.complete.quantile_ms(0.99),
            // Every worker ends with 3 empty leases once the queue drained.
            stats.empty.saturating_sub(workers * 3),
        );
    }
}

async fn fairness(db: &TestDatabase, pool: u32) {
    println!("\n## 2. Two-tenant fairness (5,000 jobs of A, then 200 of B; 32 workers)\n");
    let q = queue(db, pool).await;
    let a = workspace(&db.meta).await;
    let b = workspace(&db.meta).await;
    fill(&q, &a, 5_000, "fa", |_| {}).await;
    fill(&q, &b, 200, "fb", |_| {}).await;
    let behaviour = Behaviour {
        wait: Duration::ZERO,
        call: false,
        stop_after_empty: 3,
    };
    let (mut stats, elapsed) = run(&q, 32, behaviour, Duration::from_secs(600)).await;
    stats.done.sort_by_key(|(_, _, at)| *at);
    let b_id = b.workspace_id();
    let last_b = stats
        .done
        .iter()
        .rposition(|(ws, _, _)| *ws == b_id)
        .unwrap();
    let window = &stats.done[..=last_b];
    let b_count = window.iter().filter(|(ws, _, _)| *ws == b_id).count();
    println!(
        "Total {:.1} s. B's 200 jobs were done after {:.2} s, among the first {} completions: B had {:.0} % of the completions while it had jobs (50 % is an even split).",
        elapsed.as_secs_f64(),
        window.last().unwrap().2.as_secs_f64(),
        window.len(),
        100.0 * b_count as f64 / window.len() as f64
    );
}

async fn single_tenant(db: &TestDatabase, pool: u32) {
    println!("\n## 3. Single-tenant backlog (10,000 jobs in one workspace)\n");
    println!(
        "| Workers | Jobs/s | Lease calls | Empty while queued | Empty share | Lease p50 ms | Lease p99 ms |"
    );
    println!("| --- | --- | --- | --- | --- | --- | --- |");
    for workers in [32, 128] {
        let q = queue(db, pool).await;
        let scope = workspace(&db.meta).await;
        fill(&q, &scope, 10_000, &format!("s{workers}"), |_| {}).await;
        // Each worker stops at its first empty lease after the backlog
        // is gone; the empties counted before then are the contention's.
        let behaviour = Behaviour {
            wait: Duration::ZERO,
            call: false,
            stop_after_empty: 50,
        };
        let (mut stats, elapsed) = run(&q, workers, behaviour, Duration::from_secs(600)).await;
        // Every worker ends with 50 empties after the queue drained.
        let tail = workers * 50;
        let empty_while_queued = stats.empty.saturating_sub(tail);
        let calls = stats.leases.saturating_sub(tail);
        println!(
            "| {workers} | {:.0} | {calls} | {empty_while_queued} | {:.1} % | {:.1} | {:.1} |",
            stats.done.len() as f64 / elapsed.as_secs_f64(),
            100.0 * empty_while_queued as f64 / calls.max(1) as f64,
            stats.lease.quantile_ms(0.5),
            stats.lease.quantile_ms(0.99),
        );
    }
}

async fn rate_limited(db: &TestDatabase, pool: u32) {
    println!(
        "\n## 4. Rate-limited backlog (2,000 jobs at 120/min in A, 2,000 unlimited in B; 32 workers long-polling 5 s, 20 s)\n"
    );
    let q = queue(db, pool).await;
    let a = workspace(&db.meta).await;
    let b = workspace(&db.meta).await;
    let credential = CredentialId::new_v7();
    fill(&q, &a, 2_000, "ra", |job| {
        job.rate_limits = vec![RateLimit::requests(credential, 120)];
        job.estimated_units = 10;
    })
    .await;
    fill(&q, &b, 2_000, "rb", |_| {}).await;
    let behaviour = Behaviour {
        wait: Duration::from_secs(5),
        call: true,
        stop_after_empty: 0,
    };
    let (mut stats, elapsed) = run(&q, 32, behaviour, Duration::from_secs(20)).await;
    let a_id = a.workspace_id();
    let a_done: Vec<f64> = stats
        .done
        .iter()
        .filter(|(ws, _, _)| *ws == a_id)
        .map(|(_, _, at)| at.as_secs_f64())
        .collect();
    let b_done: Vec<f64> = stats
        .done
        .iter()
        .filter(|(ws, _, _)| *ws != a_id)
        .map(|(_, _, at)| at.as_secs_f64())
        .collect();
    let a_after_burst = a_done.iter().filter(|at| **at >= 5.0).count();
    println!(
        "In {:.1} s: A {} jobs ({} of them after the first 5 s: {:.1}/s against the 2/s refill), B {} jobs (done after {:.2} s). Lease calls {} ({:.1}/s), empty {}; lease p50 {:.1} ms, p99 {:.1} ms.",
        elapsed.as_secs_f64(),
        a_done.len(),
        a_after_burst,
        a_after_burst as f64 / (elapsed.as_secs_f64() - 5.0),
        b_done.len(),
        b_done.iter().copied().fold(0.0, f64::max),
        stats.leases,
        stats.leases as f64 / elapsed.as_secs_f64(),
        stats.empty,
        stats.lease.quantile_ms(0.5),
        stats.lease.quantile_ms(0.99),
    );
}

async fn starvation(db: &TestDatabase, pool: u32) {
    println!(
        "\n## 5. Strict priority (8 workers; interactive jobs arrive faster than they drain for 10 s)\n"
    );
    let q = queue(db, pool).await;
    let same = workspace(&db.meta).await;
    let other = workspace(&db.meta).await;
    fill(&q, &same, 100, "bf-same", |job| {
        job.priority = Priority::Backfill;
    })
    .await;
    fill(&q, &other, 100, "bf-other", |job| {
        job.priority = Priority::Backfill;
    })
    .await;
    fill(&q, &same, 2_000, "int-0", |_| {}).await;
    // A producer keeps the same workspace's interactive backlog growing.
    let produce = Arc::new(AtomicBool::new(true));
    let enqueued = Arc::new(AtomicUsize::new(2_000));
    let producer = {
        let q = q.clone();
        let produce = Arc::clone(&produce);
        let enqueued = Arc::clone(&enqueued);
        tokio::spawn(async move {
            let mut round = 1;
            while produce.load(Ordering::Relaxed) {
                fill(&q, &same, 500, &format!("int-{round}"), |_| {}).await;
                enqueued.fetch_add(500, Ordering::Relaxed);
                round += 1;
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
    };
    let stop_producing = {
        let produce = Arc::clone(&produce);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(10)).await;
            produce.store(false, Ordering::Relaxed);
        })
    };
    let behaviour = Behaviour {
        wait: Duration::ZERO,
        call: false,
        stop_after_empty: 3,
    };
    let (stats, elapsed) = run(&q, 8, behaviour, Duration::from_secs(600)).await;
    producer.await.unwrap();
    stop_producing.await.unwrap();
    let same_id = same.workspace_id();
    let mut per: HashMap<(bool, Priority), (usize, f64, f64)> = HashMap::new();
    for (ws, priority, at) in &stats.done {
        let entry = per
            .entry((*ws == same_id, *priority))
            .or_insert((0, f64::MAX, 0.0));
        entry.0 += 1;
        entry.1 = entry.1.min(at.as_secs_f64());
        entry.2 = entry.2.max(at.as_secs_f64());
    }
    let same_backfill = per[&(true, Priority::Backfill)];
    let other_backfill = per[&(false, Priority::Backfill)];
    let interactive = per[&(true, Priority::Interactive)];
    let in_first_10 = stats
        .done
        .iter()
        .filter(|(ws, p, at)| *ws == same_id && *p == Priority::Backfill && at.as_secs_f64() < 10.0)
        .count();
    println!(
        "{} interactive jobs produced, all done after {:.1} s ({:.0} jobs/s overall). Same workspace's backfill: {} done in the first 10 s, first at {:.1} s, last at {:.1} s. Other workspace's backfill: all 100 done by {:.2} s (first at {:.2} s).",
        enqueued.load(Ordering::Relaxed),
        interactive.2,
        stats.done.len() as f64 / elapsed.as_secs_f64(),
        in_first_10,
        same_backfill.1,
        same_backfill.2,
        other_backfill.2,
        other_backfill.1,
    );
}

async fn horizon(db: &TestDatabase, pool: u32) {
    let jobs: u64 = env_or("ORRERY_BENCH_HORIZON_JOBS", 1_000_000);
    let receipts: u64 = env_or("ORRERY_BENCH_HORIZON_RECEIPTS", 1_000_000);
    let drain = Duration::from_secs(env_or("ORRERY_BENCH_DRAIN_SECONDS", 60));
    let retention = Duration::from_secs(30 * 86_400);
    println!(
        "\n## 6. Seeded retention horizon ({jobs} terminal jobs past 30 days, \
         {receipts} compacted receipts of one rule, pool {pool})\n"
    );
    let q = queue(db, pool).await;
    let mut scopes = Vec::new();
    for _ in 0..16 {
        scopes.push(workspace(&db.meta).await);
    }
    let started = Instant::now();
    for (i, scope) in scopes.iter().enumerate() {
        // Creates the workspace's fairness group, then leaves no live job.
        fill(&q, scope, 1, &format!("group-{i}"), |_| {}).await;
        let id = q
            .list(scope, &orrery_queue::JobFilter::default(), 1, None)
            .await
            .unwrap()
            .items[0]
            .id;
        q.cancel(scope, id).await.unwrap();
        let share = jobs / 16 + u64::from(i < (jobs % 16) as usize);
        q.seed_finished_jobs(
            scope.workspace_id().as_uuid(),
            &format!("old-{i}"),
            share,
            31,
        )
        .await;
    }
    let rule = uuid::Uuid::now_v7();
    let ruled = scopes[0].workspace_id().as_uuid();
    q.seed_compacted_receipts(ruled, rule, "receipt", receipts)
        .await;
    println!("Seeded in {:.0} s.\n", started.elapsed().as_secs_f64());
    println!("| Table | Rows | MiB | Bytes per row |");
    println!("| --- | --- | --- | --- |");
    for table in ["jobs", "job_receipts"] {
        let (bytes, rows) = q.table_size(table).await;
        println!(
            "| `{table}` | {rows} | {:.0} | {:.0} |",
            bytes as f64 / 1_048_576.0,
            bytes as f64 / rows.max(1) as f64
        );
    }

    // G2: leases on top of the seeded table.
    let fresh = |round: &'static str| {
        let q = q.clone();
        let scopes = scopes.clone();
        async move {
            for (i, scope) in scopes.iter().enumerate() {
                fill(&q, scope, 1_250, &format!("{round}-{i}"), |_| {}).await;
            }
        }
    };
    let behaviour = Behaviour {
        wait: Duration::ZERO,
        call: false,
        stop_after_empty: 3,
    };
    fresh("leases").await;
    // The plans the lease run starts with: its jobs queued, the statistics
    // as the seeding's vacuum left them (20,000 inserts do not reach the
    // autoanalyze threshold of a table this size).
    let group: String = scopes[0].workspace_id().to_string();
    let (groups_plan, jobs_plan) = q.explain_lease(&[kind().as_str().to_owned()], &group).await;
    println!("\nLease groups plan, 20,000 jobs queued:\n\n```\n{groups_plan}\n```\n");
    println!("Lease jobs plan, 20,000 jobs queued:\n\n```\n{jobs_plan}\n```\n");
    println!("| Run | Seconds | Jobs/s | Lease p50 ms | Lease p99 ms | Compacted | Drain rows/s |");
    println!("| --- | --- | --- | --- | --- | --- | --- |");
    let workers = queue(db, pool).await;
    let (mut stats, elapsed) = run(&workers, 32, behaviour, Duration::from_secs(600)).await;
    println!(
        "| 32 workers, 20,000 jobs | {:.1} | {:.0} | {:.1} | {:.1} | | |",
        elapsed.as_secs_f64(),
        stats.done.len() as f64 / elapsed.as_secs_f64(),
        stats.lease.quantile_ms(0.5),
        stats.lease.quantile_ms(0.99),
    );

    // G3: the compactor (a process of its own, with its own connections)
    // under that lease load, then alone.
    for round in ["under load", "alone"] {
        let compactor = queue(db, 4).await;
        let loaded = round == "under load";
        let lease = async {
            if loaded {
                // Enough jobs for the drain's duration at the rate above.
                let rounds = (drain.as_secs_f64() * stats.done.len() as f64
                    / elapsed.as_secs_f64()
                    / 20_000.0)
                    .ceil() as usize
                    + 1;
                for n in 0..rounds {
                    for (i, scope) in scopes.iter().enumerate() {
                        fill(&q, scope, 1_250, &format!("load-{n}-{i}"), |_| {}).await;
                    }
                }
                let workers = queue(db, pool).await;
                Some(run(&workers, 32, behaviour, drain).await)
            } else {
                None
            }
        };
        let (report, leased) = tokio::join!(compactor.compact_backlog(retention, drain), lease);
        assert!(report.error.is_none(), "{:?}", report.error);
        let (jobs_s, p50, p99) = match leased {
            Some((mut s, e)) => (
                format!("{:.0}", s.done.len() as f64 / e.as_secs_f64()),
                format!("{:.1}", s.lease.quantile_ms(0.5)),
                format!("{:.1}", s.lease.quantile_ms(0.99)),
            ),
            None => (String::new(), String::new(), String::new()),
        };
        println!(
            "| compactor {round} ({}) | {:.1} | {jobs_s} | {p50} | {p99} | {} | {:.0} |",
            report.outcome.as_str(),
            report.duration.as_secs_f64(),
            report.compacted,
            report.compacted as f64 / report.duration.as_secs_f64(),
        );
    }

    // G4: a rule's statistics over its compacted receipts.
    let mut latency = Samples::default();
    let scope = scopes[0];
    for _ in 0..20 {
        let t = Instant::now();
        q.rule_stats(&scope, orrery_core::ids::RuleId::from_uuid(rule))
            .await
            .unwrap();
        latency.add(t.elapsed());
    }
    let (plan, _) = q.explain_stats_reads(ruled, rule, uuid::Uuid::nil()).await;
    println!(
        "\n`rule_stats` over {receipts} receipts: p50 {:.1} ms, p95 {:.1} ms (20 calls).\n\n```\n{plan}\n```",
        latency.quantile_ms(0.5),
        latency.quantile_ms(0.95),
    );
    let (bytes, rows) = q.table_size("job_receipts").await;
    println!(
        "\nAfter the drain: `job_receipts` {rows} rows, {:.0} bytes per receipt.",
        bytes as f64 / rows.max(1) as f64
    );
    let (bytes, rows) = q.table_size("jobs").await;
    println!(
        "After the drain: `jobs` {rows} rows, {:.0} MiB.",
        bytes as f64 / 1_048_576.0
    );
}

fn main() {
    let pool: u32 = env_or("ORRERY_BENCH_POOL", 10);
    let threads: usize = env_or("ORRERY_BENCH_THREADS", 8);
    let scenarios: String = env_or("ORRERY_BENCH_SCENARIOS", "1,2,3,4,5".to_owned());
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(threads)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        for scenario in scenarios.split(',').map(str::trim) {
            // A fresh database per scenario, so earlier jobs never weigh.
            let db = TestDatabase::create().await;
            match scenario {
                "1" => throughput(&db, pool).await,
                "2" => fairness(&db, pool).await,
                "3" => single_tenant(&db, pool).await,
                "4" => rate_limited(&db, pool).await,
                "5" => starvation(&db, pool).await,
                "6" => horizon(&db, pool).await,
                other => println!("unknown scenario {other}"),
            }
            db.drop().await;
        }
    });
}
