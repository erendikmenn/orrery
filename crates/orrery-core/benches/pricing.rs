//! What computing a cost costs ingest (`docs/benchmarks.md`, "Cost
//! computation"): a price book the size of the seed rows plus an
//! OpenRouter import (about 470 rows), and events of a handful of models,
//! as ingest prices them.
//!
//! ```sh
//! cargo bench -p orrery-core --bench pricing
//! ```
//!
//! Settings: `ORRERY_BENCH_EVENTS` (1,000,000), `ORRERY_BENCH_ROWS` (470).

// Benchmark code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

use std::collections::BTreeMap;
use std::hint::black_box;
use std::time::Instant;

use orrery_core::ids::{ModelPriceId, WorkspaceId};
use orrery_core::pricing::{ModelPrice, PriceBook, PriceSource, UsdPerMillion, exact_pattern};
use orrery_core::run::{RunFields, RunType};
use orrery_core::time::Timestamp;
use orrery_core::usage::TokenUsage;

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn main() {
    let events = env_usize("ORRERY_BENCH_EVENTS", 1_000_000);
    let rows = env_usize("ORRERY_BENCH_ROWS", 470);
    let now = Timestamp::now();
    let mut cache = BTreeMap::new();
    cache.insert(
        "cache_read".to_owned(),
        UsdPerMillion::parse("0.01").unwrap(),
    );
    let prices: Vec<ModelPrice> = (0..rows)
        .map(|i| ModelPrice {
            id: ModelPriceId::new_v7(),
            workspace_id: None,
            provider: None,
            model_pattern: exact_pattern(&[
                &format!("vendor/model-{i}"),
                &format!("vendor/model-{i}-20261001"),
            ]),
            input: UsdPerMillion::parse("0.1").unwrap(),
            output: UsdPerMillion::parse("0.5").unwrap(),
            input_details: cache.clone(),
            output_details: BTreeMap::new(),
            valid_from: None,
            priority: 0,
            created_at: Timestamp::from_micros(0),
            source: PriceSource::Openrouter,
        })
        .collect();
    let started = Instant::now();
    let book = PriceBook::new(prices);
    let built = started.elapsed();

    let workspace = WorkspaceId::new_v7();
    let models: Vec<String> = (0..16)
        .map(|i| format!("vendor/model-{}", i * 29))
        .collect();
    let fields: Vec<RunFields> = models
        .iter()
        .map(|model| RunFields {
            run_type: Some(RunType::from("llm")),
            model: Some(model.clone()),
            provider: Some("openai".to_owned()),
            tokens: TokenUsage {
                prompt_tokens: Some(1_200),
                completion_tokens: Some(300),
                total_tokens: Some(1_500),
            },
            usage_details: Some(
                r#"{"input_tokens":1200,"output_tokens":300,"input_token_details":{"cache_read":200}}"#
                    .to_owned(),
            ),
            ..RunFields::default()
        })
        .collect();
    // Warm the memo, then measure.
    for f in &fields {
        let mut f = f.clone();
        book.price_fields(&mut f, workspace, now, now);
    }
    let mut hits = 0_usize;
    let started = Instant::now();
    for i in 0..events {
        let mut f = fields[i % fields.len()].clone();
        if book.price_fields(black_box(&mut f), workspace, now, now) {
            hits += 1;
        }
        black_box(&f);
    }
    let elapsed = started.elapsed();
    // The clone of the fields alone, to subtract.
    let started = Instant::now();
    for i in 0..events {
        black_box(fields[i % fields.len()].clone());
    }
    let cloning = started.elapsed();
    #[allow(clippy::cast_precision_loss)]
    let per_event = (elapsed.saturating_sub(cloning)).as_nanos() as f64 / events as f64;
    println!(
        "{rows} price rows built in {:.1} ms; priced {hits} of {events} events at {per_event:.0} ns each (breakdown details parsed from JSON)",
        built.as_secs_f64() * 1e3
    );
}
