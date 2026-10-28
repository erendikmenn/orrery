//! Dataset and example reads over HTTP, against the real Postgres (and
//! ClickHouse) from `deploy/docker-compose.yml` (see `docs/benchmarks.md`).
//!
//! Loads one dataset with 100,000 examples over 1,000 versions through the
//! metadata store's write path: 100 versions of 1,000 creates each, then
//! 900 versions that each update 100 examples (every tenth also deletes
//! 10 and creates 10), so the examples have about 190,000 revisions. Splits:
//! 70 % `train`, 20 % `test`, 10 % `validation`, every 50th also `hard`.
//! Then serves orrery's router on a local TCP port and measures the reads
//! of both APIs, one request at a time over a kept-alive connection: p50
//! and p99 of the whole HTTP exchange.
//!
//! ```sh
//! just dev-up
//! cargo bench -p orrery-api --bench datasets
//! ```
//!
//! Settings: `ORRERY_BENCH_EXAMPLES` (100,000), `ORRERY_BENCH_VERSIONS`
//! (1,000), `ORRERY_BENCH_ITERATIONS` (50 per query, after one warm-up),
//! `ORRERY_BENCH_SERVER_THREADS` (8), `ORRERY_BENCH_KEEP=1` keeps the
//! databases (their names are printed). Connection:
//! `ORRERY_CLICKHOUSE_*`, `ORRERY_DATABASE_URL`.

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
use orrery_core::ids::{DatasetId, ExampleId, WorkspaceScope};
use orrery_core::secret::SecretBytes;
use orrery_core::time::Timestamp;
use orrery_meta::testing::TestDatabase;
use orrery_meta::{
    DatasetWrite, ExampleChange, ExampleUpdate, ExampleValue, MetaStore, NewDataset, NewExample,
    WrittenVersion,
};
use orrery_storage::testing::TestClickHouse;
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

fn splits_of(i: u64) -> Vec<String> {
    let mut splits = vec![
        match i % 10 {
            0..=6 => "train",
            7 | 8 => "test",
            _ => "validation",
        }
        .to_owned(),
    ];
    if i.is_multiple_of(50) {
        splits.push("hard".to_owned());
    }
    splits
}

fn example(id: ExampleId, i: u64) -> NewExample {
    let inputs = json!({
        "question": format!("question {i}: what is the capital of country {}?", i % 197),
        "context": format!("{} {}", "Some retrieved context for the question.", i),
    });
    let mut metadata = Map::new();
    metadata.insert("source".to_owned(), json!("bench"));
    metadata.insert("bucket".to_owned(), json!(i % 10));
    NewExample {
        id,
        created_at: None,
        inputs: ExampleValue::Inline(inputs.to_string()),
        outputs: Some(ExampleValue::Inline(
            json!({"answer": format!("capital {}", i % 197)}).to_string(),
        )),
        metadata,
        splits: splits_of(i),
        source_run_id: None,
        attachments: BTreeMap::new(),
    }
}

async fn write(
    meta: &MetaStore,
    scope: &WorkspaceScope,
    dataset_id: DatasetId,
    changes: Vec<ExampleChange>,
) -> WrittenVersion {
    meta.examples()
        .write(
            scope,
            vec![DatasetWrite {
                dataset_id,
                changes,
            }],
        )
        .await
        .unwrap()
        .remove(0)
}

/// Loads the dataset; returns the versions written and the live ids.
async fn load(
    meta: &MetaStore,
    scope: &WorkspaceScope,
    dataset_id: DatasetId,
    examples: u64,
    versions: u64,
) -> (Vec<WrittenVersion>, Vec<ExampleId>) {
    let create_versions = (versions / 10).max(1);
    let per_version = examples.div_ceil(create_versions);
    let mut written = Vec::new();
    let mut live: Vec<ExampleId> = Vec::new();
    let mut next = 0_u64;
    for _ in 0..create_versions {
        let mut changes = Vec::new();
        for _ in 0..per_version.min(examples - next) {
            let id = ExampleId::new_v7();
            changes.push(ExampleChange::Create(example(id, next)));
            live.push(id);
            next += 1;
        }
        written.push(write(meta, scope, dataset_id, changes).await);
    }
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    for v in create_versions..versions {
        let mut changes = Vec::new();
        let mut touched = std::collections::HashSet::new();
        while changes.len() < 100 {
            let id = live[rng.below(live.len() as u64) as usize];
            if !touched.insert(id) {
                continue;
            }
            let mut metadata = Map::new();
            metadata.insert("source".to_owned(), json!("bench"));
            metadata.insert("revision".to_owned(), json!(v));
            changes.push(ExampleChange::Update(ExampleUpdate {
                metadata: Some(metadata),
                ..ExampleUpdate::of(id)
            }));
        }
        if v.is_multiple_of(10) {
            for _ in 0..10 {
                let index = rng.below(live.len() as u64) as usize;
                let id = live[index];
                if touched.insert(id) {
                    live.swap_remove(index);
                    changes.push(ExampleChange::Delete(id));
                }
            }
            for _ in 0..10 {
                let id = ExampleId::new_v7();
                changes.push(ExampleChange::Create(example(id, next)));
                live.push(id);
                next += 1;
            }
        }
        written.push(write(meta, scope, dataset_id, changes).await);
    }
    (written, live)
}

async fn call(
    client: &Client<HttpConnector, Full<Bytes>>,
    method: Method,
    uri: &str,
    key: &str,
    body: Option<(&str, Bytes)>,
) -> (StatusCode, Bytes) {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header("x-api-key", key);
    let body = match body {
        Some((content_type, bytes)) => {
            request = request.header("content-type", content_type);
            Full::new(bytes)
        }
        None => Full::new(Bytes::new()),
    };
    let response = client.request(request.body(body).unwrap()).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, bytes)
}

/// p50, p99 and the last body of `iterations` GETs of `uri`, after one
/// warm-up.
async fn measure(
    client: &Client<HttpConnector, Full<Bytes>>,
    key: &str,
    uri: &str,
    iterations: u64,
) -> (Duration, Duration, Value) {
    let (status, body) = call(client, Method::GET, uri, key, None).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{uri}: {}",
        String::from_utf8_lossy(&body)
    );
    let mut samples = Vec::new();
    let mut last = body;
    for _ in 0..iterations {
        let started = Instant::now();
        let (status, body) = call(client, Method::GET, uri, key, None).await;
        samples.push(started.elapsed());
        assert_eq!(status, StatusCode::OK, "{uri}");
        last = body;
    }
    samples.sort_unstable();
    (
        percentile(&samples, 50.0),
        percentile(&samples, 99.0),
        serde_json::from_slice(&last).unwrap_or(Value::Null),
    )
}

/// What a response holds, for the table.
fn result_of(value: &Value) -> String {
    let items = value
        .as_array()
        .or_else(|| value.get("items").and_then(Value::as_array));
    match items {
        Some(items) => format!("{} items", items.len()),
        None => "1 object".to_owned(),
    }
}

fn encode(text: &str) -> String {
    form_urlencoded::byte_serialize(text.as_bytes()).collect()
}

/// A multipart body creating `count` examples (Python's shape).
fn multipart(count: usize) -> (String, Bytes) {
    let boundary = format!("bench-{}", uuid::Uuid::new_v4().simple());
    let mut body = Vec::new();
    for i in 0..count {
        let id = ExampleId::new_v7();
        let parts = [
            (
                id.to_string(),
                json!({"created_at": Timestamp::now(), "split": "train"}),
            ),
            (
                format!("{id}.inputs"),
                json!({"question": format!("new {i}")}),
            ),
            (format!("{id}.outputs"), json!({"answer": i})),
        ];
        for (name, value) in parts {
            body.extend_from_slice(
                format!(
                    "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\
                     Content-Type: application/json\r\n\r\n{value}\r\n"
                )
                .as_bytes(),
            );
        }
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (
        format!("multipart/form-data; boundary={boundary}"),
        Bytes::from(body),
    )
}

fn main() {
    let examples = env_u64("ORRERY_BENCH_EXAMPLES", 100_000);
    let versions = env_u64("ORRERY_BENCH_VERSIONS", 1_000);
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

    let (ch, pg, archive, key, addr, dataset, written, live) = server.block_on(async {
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
        let (written, live) = load(&pg.meta, &scope, dataset, examples, versions).await;
        let revisions: (i64,) = sqlx::query_as("SELECT count(*) FROM example_revisions")
            .fetch_one(pg.meta.pool())
            .await
            .unwrap();
        eprintln!(
            "loaded {} live examples, {} revisions over {} versions in {:.1} s into {}",
            live.len(),
            revisions.0,
            written.len(),
            started.elapsed().as_secs_f64(),
            pg.name
        );
        sqlx::query("VACUUM ANALYZE")
            .execute(pg.meta.pool())
            .await
            .unwrap();
        let blob = BlobStore::in_memory();
        let archive = Arc::new(ArchiveWriter::start(blob.clone(), ArchiveConfig::default()));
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
            ingest: None,
            url_signer: Some(UrlSigner::new(&SecretBytes::new(vec![7; 32])).unwrap()),
            public_url: None,
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await });
        (ch, pg, archive, key, addr, dataset, written, live)
    });

    let base = format!("http://{addr}");
    let version_at = |n: usize| encode(&written[n - 1].created_at.to_rfc3339());
    let early = version_at(written.len() / 20);
    let middle = version_at(written.len() / 2);
    let one = live[live.len() / 2];
    let ls = format!("{base}/langsmith");
    let v1 = format!("{base}/api/v1/datasets/{dataset}");
    let probes: Vec<(&str, String)> = vec![
        (
            "LangSmith: examples at the latest version, first 100",
            format!("{ls}/examples?dataset={dataset}&limit=100"),
        ),
        (
            "LangSmith: latest, offset 50,000",
            format!("{ls}/examples?dataset={dataset}&limit=100&offset=50000"),
        ),
        (
            "LangSmith: latest, offset 99,900",
            format!("{ls}/examples?dataset={dataset}&limit=100&offset=99900"),
        ),
        (
            "LangSmith: as of an early version (5 %), first 100",
            format!("{ls}/examples?dataset={dataset}&limit=100&as_of={early}"),
        ),
        (
            "LangSmith: as of the middle version, first 100",
            format!("{ls}/examples?dataset={dataset}&limit=100&as_of={middle}"),
        ),
        (
            "LangSmith: as of the middle version, offset 50,000",
            format!("{ls}/examples?dataset={dataset}&limit=100&offset=50000&as_of={middle}"),
        ),
        (
            "LangSmith: split validation (10 %), latest",
            format!("{ls}/examples?dataset={dataset}&limit=100&splits=validation"),
        ),
        (
            "LangSmith: split hard (2 %), as of the middle version",
            format!("{ls}/examples?dataset={dataset}&limit=100&splits=hard&as_of={middle}"),
        ),
        (
            "LangSmith: metadata bucket = 3, latest",
            format!(
                "{ls}/examples?dataset={dataset}&limit=100&metadata={}",
                encode(r#"{"bucket":3}"#)
            ),
        ),
        (
            "LangSmith: one example by id",
            format!("{ls}/examples/{one}"),
        ),
        ("LangSmith: dataset", format!("{ls}/datasets/{dataset}")),
        (
            "LangSmith: versions, newest 100",
            format!("{ls}/datasets/{dataset}/versions?limit=100"),
        ),
        (
            "API: examples, first page of 100",
            format!("{v1}/examples?limit=100"),
        ),
        (
            "API: split test at version 500",
            format!(
                "{v1}/examples?limit=100&split=test&version={}",
                written.len() / 2
            ),
        ),
        ("API: dataset (counts and splits)", v1.clone()),
    ];
    let client: Client<HttpConnector, Full<Bytes>> =
        Client::builder(TokioExecutor::new()).build_http();
    clients.block_on(async {
        println!("| Query | p50 ms | p99 ms | Result |");
        println!("| --- | --- | --- | --- |");
        for (label, uri) in &probes {
            let (p50, p99, value) = measure(&client, &key, uri, iterations).await;
            println!(
                "| {label} | {} | {} | {} |",
                ms(p50),
                ms(p99),
                result_of(&value)
            );
        }
        // The API's cursor pages: the 500th page of 100 (or the last),
        // reached by following the cursors once.
        let mut cursor: Option<String> = None;
        let mut page = 1;
        while page < 500 {
            let uri = match &cursor {
                Some(cursor) => format!("{v1}/examples?limit=100&cursor={cursor}"),
                None => format!("{v1}/examples?limit=100"),
            };
            let (_, body) = call(&client, Method::GET, &uri, &key, None).await;
            let value: Value = serde_json::from_slice(&body).unwrap();
            match value["next_cursor"].as_str() {
                Some(next) => cursor = Some(next.to_owned()),
                None => break,
            }
            page += 1;
        }
        let deep = match &cursor {
            Some(cursor) => format!("{v1}/examples?limit=100&cursor={cursor}"),
            None => format!("{v1}/examples?limit=100"),
        };
        let (p50, p99, value) = measure(&client, &key, &deep, iterations).await;
        println!(
            "| API: page {page} of 100 (cursor) | {} | {} | {} |",
            ms(p50),
            ms(p99),
            result_of(&value)
        );
        // Writes: one multipart request of 100 creates, a new version each.
        let mut samples = Vec::new();
        for _ in 0..iterations.min(20) {
            let (content_type, body) = multipart(100);
            let started = Instant::now();
            let (status, answer) = call(
                &client,
                Method::POST,
                &format!("{base}/langsmith/v1/platform/datasets/{dataset}/examples"),
                &key,
                Some((&content_type, body)),
            )
            .await;
            samples.push(started.elapsed());
            assert_eq!(
                status,
                StatusCode::OK,
                "{}",
                String::from_utf8_lossy(&answer)
            );
        }
        samples.sort_unstable();
        println!(
            "| LangSmith: multipart create of 100 examples (a new version) | {} | {} | |",
            ms(percentile(&samples, 50.0)),
            ms(percentile(&samples, 99.0)),
        );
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
