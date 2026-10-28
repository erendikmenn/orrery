//! Experiment reads over HTTP against the real ClickHouse and Postgres
//! from `deploy/docker-compose.yml` (see `docs/benchmarks.md`).
//!
//! Loads one dataset of 10,000 examples and 5 experiments on it, as the
//! SDK's `evaluate()` writes them: per experiment, example and repetition
//! (2), a root run (a start and an end event, both carrying the reference
//! example, as Python's post and patch do) with an LLM child (one event
//! with tokens and cost), and two feedback entries on the root (a code
//! evaluator's boolean, and a judge's score pointing at its run); plus a
//! summary score per experiment. That is 100,000 root runs, 200,000 runs,
//! 300,000 events and 200,000 feedback rows. Then serves orrery's router
//! on a local TCP port and measures the experiment reads, one request at a
//! time over a kept-alive connection: p50 and p99 of the whole exchange.
//!
//! ```sh
//! just dev-up
//! cargo bench -p orrery-api --bench experiments
//! ```
//!
//! Settings: `ORRERY_BENCH_EXAMPLES` (10,000), `ORRERY_BENCH_EXPERIMENTS`
//! (5), `ORRERY_BENCH_REPETITIONS` (2), `ORRERY_BENCH_ITERATIONS` (50 per
//! query, after one warm-up), `ORRERY_BENCH_SERVER_THREADS` (8),
//! `ORRERY_BENCH_FINAL_MERGE_ROWS` (the default read limit; 0 makes every
//! experiment read group in key order),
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
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::too_many_lines
)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body_util::{BodyExt as _, Full};
use hyper::{Method, Request, StatusCode};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use orrery_api::{ApiConfig, AppParts, AppState, AuthConfig, AuthMode, Authenticator};
use orrery_blob::{ArchiveConfig, ArchiveWriter, BlobStore, UrlSigner};
use orrery_core::feedback::{Feedback, FeedbackSourceType, FeedbackTarget, Score};
use orrery_core::ids::{
    DatasetId, EventId, ExampleId, FeedbackId, ProjectId, RequestId, RunId, TraceId, WorkspaceScope,
};
use orrery_core::run::{
    EventKind, EventSource, Payload, RunEvent, RunFields, RunIdentity, RunType, event_time,
};
use orrery_core::secret::SecretBytes;
use orrery_core::time::Timestamp;
use orrery_core::usage::{CostUsage, TokenUsage, Usd};
use orrery_meta::testing::TestDatabase;
use orrery_meta::{
    DatasetWrite, ExampleChange, ExampleValue, ExperimentDataset, MetaStore, NewDataset,
    NewExample, NewProject,
};
use orrery_storage::testing::TestClickHouse;
use orrery_storage::{FeedbackWrite, Storage as _, WriteBatch};
use serde_json::{Map, Value, json};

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

/// A small deterministic generator.
struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next_u64() % n
    }
}

/// Creates the dataset's examples in versions of 1,000.
async fn load_examples(
    meta: &MetaStore,
    scope: &WorkspaceScope,
    dataset_id: DatasetId,
    count: u64,
) -> Vec<ExampleId> {
    let mut ids = Vec::new();
    for first in (0..count).step_by(1_000) {
        let mut changes = Vec::new();
        for i in first..(first + 1_000).min(count) {
            let id = ExampleId::new_v7();
            ids.push(id);
            changes.push(ExampleChange::Create(NewExample {
                id,
                created_at: None,
                inputs: ExampleValue::Inline(
                    json!({"question": format!("question {i}: what is {i} plus {i}?")}).to_string(),
                ),
                outputs: Some(ExampleValue::Inline(
                    json!({"answer": (2 * i).to_string()}).to_string(),
                )),
                metadata: Map::new(),
                splits: vec!["base".to_owned()],
                source_run_id: None,
                attachments: BTreeMap::new(),
            }));
        }
        meta.examples()
            .write(
                scope,
                vec![DatasetWrite {
                    dataset_id,
                    changes,
                }],
            )
            .await
            .unwrap();
    }
    ids
}

/// An event as ingest stores it.
fn event(identity: RunIdentity, kind: EventKind, seq: u64, fields: RunFields) -> RunEvent {
    let received_at = fields.end_time.unwrap_or(identity.start_time);
    let request_id = RequestId::new_v7();
    RunEvent {
        event_time: event_time(
            kind,
            identity.start_time,
            fields.end_time,
            None,
            received_at,
        ),
        identity,
        event_id: EventId::derive(request_id, 0),
        seq,
        kind,
        received_at,
        source: EventSource::Langsmith,
        request_id,
        fields,
    }
}

/// The events of one target trace (a root and its LLM child) and the two
/// feedback rows on its root.
fn trace(
    scope: &WorkspaceScope,
    project: ProjectId,
    example: (usize, ExampleId),
    start: Timestamp,
    seq: u64,
    rng: &mut Rng,
) -> (Vec<RunEvent>, Vec<Feedback>) {
    let (index, example_id) = example;
    let uuid = uuid::Uuid::now_v7();
    let (trace, root) = (TraceId::from_uuid(uuid), RunId::from_uuid(uuid));
    let identity = |run, start| RunIdentity {
        workspace_id: scope.workspace_id(),
        project_id: project,
        trace_id: trace,
        run_id: run,
        start_time: start,
    };
    let latency = 300 + rng.below(3_000) as i64;
    let end = start.saturating_add_micros(latency * 1_000);
    let failed = rng.below(50) == 0;
    let answer = if rng.below(10) < 8 {
        (2 * index).to_string()
    } else {
        "unsure".to_owned()
    };
    let mut events = vec![event(
        identity(root, start),
        EventKind::Start,
        seq,
        RunFields {
            name: Some("target".to_owned()),
            run_type: Some(RunType::chain()),
            reference_example_id: Some(example_id),
            inputs: Some(Payload::inline(
                json!({"question": format!("question {index}: what is {index} plus {index}?")})
                    .to_string(),
            )),
            ..RunFields::default()
        },
    )];
    events.push(event(
        identity(root, start),
        EventKind::End,
        seq + 1,
        RunFields {
            reference_example_id: Some(example_id),
            end_time: Some(end),
            outputs: (!failed).then(|| Payload::inline(json!({"answer": answer}).to_string())),
            error: failed.then(|| Payload::inline("\"Timeout\"".to_owned())),
            ..RunFields::default()
        },
    ));
    let child_start = start.saturating_add_micros(1_000);
    let (prompt, completion) = (20 + rng.below(40), 1 + rng.below(8));
    events.push(event(
        identity(RunId::new_v7(), child_start),
        EventKind::Start,
        seq + 2,
        RunFields {
            name: Some("ChatOpenAI".to_owned()),
            run_type: Some(RunType::new(RunType::LLM)),
            parent_run_id: Some(root),
            end_time: Some(end.saturating_add_micros(-1_000)),
            model: Some("gpt-x".to_owned()),
            tokens: TokenUsage {
                prompt_tokens: Some(prompt),
                completion_tokens: Some(completion),
                total_tokens: Some(prompt + completion),
            },
            cost: CostUsage {
                prompt_cost: Some(Usd::from_nanos(prompt as i64 * 150)),
                completion_cost: Some(Usd::from_nanos(completion as i64 * 600)),
                total_cost: Some(Usd::from_nanos(
                    prompt as i64 * 150 + completion as i64 * 600,
                )),
            },
            ..RunFields::default()
        },
    ));
    let feedback = |key: &str, score: Score, source_run_id, version| Feedback {
        id: FeedbackId::new_v7(),
        target: FeedbackTarget::Run,
        run_id: Some(root),
        trace_id: Some(trace),
        run_start_time: Some(start),
        project_id: Some(project),
        thread_id: None,
        key: key.to_owned(),
        score: Some(score),
        value: None,
        comment: Some("judged".to_owned()),
        correction: None,
        source_type: FeedbackSourceType::Model,
        source_user_id: None,
        source_user_name: None,
        source_metadata: None,
        source_run_id,
        comparative_experiment_id: None,
        feedback_group_id: None,
        feedback_config: None,
        extra: None,
        is_error: false,
        created_at: end,
        modified_at: end,
        version,
    };
    let correct = answer == (2 * index).to_string();
    let rows = vec![
        feedback("exact", Score::Bool(correct), None, seq),
        feedback(
            "judge",
            Score::Number(rng.below(11) as f64 / 10.0),
            Some(RunId::new_v7()),
            seq + 1,
        ),
    ];
    (events, rows)
}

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

/// p50, p99 and the last answer of `iterations` requests, after one
/// warm-up.
async fn measure(
    client: &Client<HttpConnector, Full<Bytes>>,
    key: &str,
    (method, uri, body): Probe<'_>,
    iterations: u64,
) -> (Duration, Duration, Value) {
    let (status, answer) = call(client, method.clone(), uri, key, body).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{uri}: {}",
        String::from_utf8_lossy(&answer)
    );
    let mut samples = Vec::new();
    let mut last = answer;
    for _ in 0..iterations {
        let started = Instant::now();
        let (status, answer) = call(client, method.clone(), uri, key, body).await;
        samples.push(started.elapsed());
        assert_eq!(status, StatusCode::OK, "{uri}");
        last = answer;
    }
    samples.sort_unstable();
    (
        percentile(&samples, 50.0),
        percentile(&samples, 99.0),
        serde_json::from_slice(&last).unwrap_or(Value::Null),
    )
}

/// A request: method, URI and JSON body.
type Probe<'a> = (Method, &'a str, Option<&'a Value>);

/// What an answer holds, for the table.
fn result_of(value: &Value) -> String {
    if let Some(rows) = value.get("rows").and_then(Value::as_array) {
        let runs: usize = rows
            .iter()
            .flat_map(|row| {
                row["results"]
                    .as_object()
                    .into_iter()
                    .flat_map(|r| r.values())
            })
            .filter_map(Value::as_array)
            .map(Vec::len)
            .sum();
        return format!("{} rows, {runs} runs", rows.len());
    }
    match value.get("items").and_then(Value::as_array) {
        Some(items) => format!("{} experiments", items.len()),
        None => "1 experiment".to_owned(),
    }
}

fn main() {
    let examples = env_u64("ORRERY_BENCH_EXAMPLES", 10_000);
    let experiments = env_u64("ORRERY_BENCH_EXPERIMENTS", 5);
    let repetitions = env_u64("ORRERY_BENCH_REPETITIONS", 2);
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

    let (ch, pg, archive, key, addr, dataset, experiment_ids) = server.block_on(async {
        let ch = TestClickHouse::create().await;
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
        let dataset = pg
            .meta
            .datasets()
            .create(
                &scope,
                NewDataset {
                    name: "bench".to_owned(),
                    ..NewDataset::default()
                },
            )
            .await
            .unwrap()
            .id;
        let started = Instant::now();
        let example_ids = load_examples(&pg.meta, &scope, dataset, examples).await;
        let mut experiment_ids = Vec::new();
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        let storage = &ch.storage;
        let (mut events_written, mut feedback_written) = (0, 0);
        for e in 0..experiments {
            let mut extra = Map::new();
            extra.insert(
                "__progress".to_owned(),
                json!({"num_examples": examples, "num_repetitions": repetitions,
                       "evaluator_keys": ["exact", "judge"]}),
            );
            let project = pg
                .meta
                .projects()
                .create(
                    &scope,
                    NewProject {
                        experiment: Some(ExperimentDataset {
                            dataset_id: dataset,
                            version: None,
                        }),
                        extra,
                        ..NewProject::named(format!("bench-experiment-{e}"))
                    },
                )
                .await
                .unwrap();
            experiment_ids.push(project.id);
            // Each experiment ran for about an hour, a day apart.
            let base = Timestamp::now()
                .saturating_add_micros(-((experiments - e) as i64) * 86_400_000_000);
            let mut batch = WriteBatch::new(scope);
            let mut summary_seq = 0;
            for (i, example) in example_ids.iter().enumerate() {
                for r in 0..repetitions {
                    let offset = ((i as u64 * repetitions + r) * 360) as i64;
                    let start = base.saturating_add_micros(offset * 1_000);
                    let seq = storage.seq_clock().reserve(3).base;
                    let (events, rows) =
                        trace(&scope, project.id, (i, *example), start, seq, &mut rng);
                    batch.events.extend(events);
                    batch
                        .feedback
                        .extend(rows.into_iter().map(|feedback| FeedbackWrite {
                            feedback,
                            deleted: false,
                        }));
                    summary_seq = seq;
                }
                if batch.len() >= 20_000 {
                    events_written += batch.events.len();
                    feedback_written += batch.feedback.len();
                    storage
                        .write(std::mem::replace(&mut batch, WriteBatch::new(scope)))
                        .await
                        .unwrap();
                }
            }
            let mut summary = Feedback {
                id: FeedbackId::new_v7(),
                target: FeedbackTarget::Project,
                run_id: None,
                trace_id: None,
                run_start_time: None,
                project_id: Some(project.id),
                thread_id: None,
                key: "accuracy".to_owned(),
                score: Some(Score::Number(0.8)),
                value: None,
                comment: None,
                correction: None,
                source_type: FeedbackSourceType::Model,
                source_user_id: None,
                source_user_name: None,
                source_metadata: None,
                source_run_id: None,
                comparative_experiment_id: None,
                feedback_group_id: None,
                feedback_config: None,
                extra: None,
                is_error: false,
                created_at: Timestamp::now(),
                modified_at: Timestamp::now(),
                version: summary_seq + 2,
            };
            summary.version = storage.seq_clock().next();
            batch.feedback.push(FeedbackWrite {
                feedback: summary,
                deleted: false,
            });
            events_written += batch.events.len();
            feedback_written += batch.feedback.len();
            storage.write(batch).await.unwrap();
        }
        eprintln!(
            "loaded {examples} examples, {experiments} experiments, {events_written} events, \
             {feedback_written} feedback rows in {:.1} s into {} and {}",
            started.elapsed().as_secs_f64(),
            ch.name,
            pg.name
        );
        sqlx::query("VACUUM ANALYZE")
            .execute(pg.meta.pool())
            .await
            .unwrap();
        let blob = BlobStore::in_memory();
        let archive = Arc::new(ArchiveWriter::start(blob.clone(), ArchiveConfig::default()));
        // The router's storage reads with the benchmark's merge bound.
        let mut config = orrery_storage::testing::config(&ch.name);
        config.reads.final_merge_rows = env_u64(
            "ORRERY_BENCH_FINAL_MERGE_ROWS",
            config.reads.final_merge_rows,
        );
        let reads = orrery_storage::ClickHouseStorage::new(config).unwrap();
        let router = orrery_api::router(AppState::new(AppParts {
            storage: Arc::new(reads),
            meta: pg.meta.clone(),
            blob,
            archive: Arc::clone(&archive),
            auth: Arc::new(Authenticator::new(
                pg.meta.clone(),
                AuthMode::ApiKey,
                AuthConfig::default(),
            )),
            api: Some(ApiConfig::default()),
            ingest: None,
            url_signer: Some(UrlSigner::new(&SecretBytes::new(vec![7; 32])).unwrap()),
            public_url: None,
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await });
        (ch, pg, archive, key, addr, dataset, experiment_ids)
    });

    let base = format!("http://{addr}/api/v1");
    let ids: Vec<String> = experiment_ids.iter().map(ToString::to_string).collect();
    let client: Client<HttpConnector, Full<Bytes>> =
        Client::builder(TokioExecutor::new()).build_http();
    clients.block_on(async {
        let compare = format!("{base}/experiments/compare");
        // The cursor of the middle page of 50, reached by following the
        // cursors once.
        let mut cursor = Value::Null;
        for _ in 0..(examples / 50 / 2) {
            let body = json!({"experiment_ids": ids, "limit": 50, "cursor": cursor});
            let (_, answer) = call(&client, Method::POST, &compare, &key, Some(&body)).await;
            let page: Value = serde_json::from_slice(&answer).unwrap();
            cursor = page["next_cursor"].clone();
        }
        let first = json!({"experiment_ids": ids, "limit": 50});
        let middle = json!({"experiment_ids": ids, "limit": 50, "cursor": cursor});
        let largest = json!({"experiment_ids": ids, "limit": 200});
        let keyed = json!({"experiment_ids": ids, "limit": 50, "feedback_keys": ["judge"]});
        let two = json!({"experiment_ids": &ids[..2], "limit": 50});
        let list = format!("{base}/experiments?dataset_id={dataset}");
        let one = format!("{base}/experiments/{}", ids[0]);
        let probes: Vec<(String, Probe<'_>)> = vec![
            (
                format!("List the dataset's {experiments} experiments with aggregates"),
                (Method::GET, &list, None),
            ),
            (
                "One experiment with aggregates".to_owned(),
                (Method::GET, &one, None),
            ),
            (
                format!("Compare {experiments}: first page of 50 rows"),
                (Method::POST, &compare, Some(&first)),
            ),
            (
                format!("Compare {experiments}: middle page of 50 rows (cursor)"),
                (Method::POST, &compare, Some(&middle)),
            ),
            (
                format!("Compare {experiments}: first page of 200 rows"),
                (Method::POST, &compare, Some(&largest)),
            ),
            (
                format!("Compare {experiments}: 50 rows, one feedback key"),
                (Method::POST, &compare, Some(&keyed)),
            ),
            (
                "Compare 2: first page of 50 rows".to_owned(),
                (Method::POST, &compare, Some(&two)),
            ),
        ];
        println!("| Query | p50 ms | p99 ms | Result |");
        println!("| --- | --- | --- | --- |");
        for (label, probe) in probes {
            let (p50, p99, value) = measure(&client, &key, probe, iterations).await;
            println!(
                "| {label} | {} | {} | {} |",
                ms(p50),
                ms(p99),
                result_of(&value)
            );
        }
    });

    server.block_on(async {
        archive.shutdown().await;
        if env_u64("ORRERY_BENCH_KEEP", 0) == 1 {
            eprintln!("kept {} and {}", ch.name, pg.name);
        } else {
            ch.drop().await;
            pg.drop().await;
        }
    });
}
