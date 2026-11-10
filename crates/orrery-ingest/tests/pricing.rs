//! Costs computed at ingest from model prices, over both protocols, against
//! real ClickHouse and Postgres (`docs/contracts/data-model.md` section 9).

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]
#![allow(clippy::too_many_lines)]

mod common;

use std::collections::BTreeMap;
use std::time::Duration;

use orrery_core::ids::RunId;
use orrery_core::pricing::UsdPerMillion;
use orrery_core::time::Timestamp;
use orrery_core::usage::Usd;
use orrery_ingest::otlp::OtlpFormat;
use orrery_ingest::prices::PriceCache;
use orrery_ingest::testing::dotted_order;
use orrery_ingest::testing::otlp::{attributes, encode, request, run_id, span, span_id, trace_id};
use orrery_ingest::{IngestConfig, OtlpRequest, OtlpTransport};
use orrery_meta::NewModelPrice;
use orrery_meta::testing::backdate_price;
use serde_json::{Value, json};

use crate::common::{Harness, chunked};

fn now_minus(seconds: i64) -> Timestamp {
    Timestamp::now().saturating_add_micros(-seconds * 1_000_000)
}

fn rfc(time: Timestamp) -> String {
    time.to_rfc3339()
}

fn usd(text: &str) -> UsdPerMillion {
    UsdPerMillion::parse(text).unwrap()
}

fn acme_price(pattern: &str) -> NewModelPrice {
    let mut input_details = BTreeMap::new();
    input_details.insert("cache_read".to_owned(), usd("0.5"));
    NewModelPrice {
        provider: None,
        model_pattern: pattern.to_owned(),
        input: usd("1"),
        output: usd("2"),
        input_details,
        output_details: BTreeMap::new(),
        valid_from: None,
        priority: 0,
    }
}

/// A complete LangSmith run (create with end) of `run_type` and `model`
/// with `usage`.
fn run(run_type: &str, model: &str, usage: &Value) -> (RunId, Value) {
    let id = RunId::new_v7();
    let start = now_minus(5);
    let run = json!({
        "id": id.to_string(), "trace_id": id.to_string(),
        "dotted_order": dotted_order(None, start, id),
        "start_time": rfc(start), "end_time": rfc(now_minus(4)),
        "name": run_type, "run_type": run_type,
        "inputs": {"q": "?"}, "outputs": {"a": "!", "usage_metadata": usage},
        "extra": {"metadata": {"ls_model_name": model, "ls_provider": "openai"}},
    });
    (id, run)
}

async fn batch(h: &Harness, runs: &[Value]) {
    let body = serde_json::to_vec(&json!({"post": runs, "patch": []})).unwrap();
    h.ingest
        .batch(
            h.info("/langsmith/runs/batch", Some("application/json"), None),
            chunked(&body),
        )
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn model_runs_without_reported_costs_are_priced_once_prices_load() {
    let h = Harness::new().await;
    let price_rows = h.pg.meta.model_prices();
    price_rows
        .create(&h.scope, &acme_price("^acme-1$"))
        .await
        .unwrap();
    // A price of another workspace never applies here.
    let other = h.pg.meta.organizations().create("other").await.unwrap();
    let other =
        h.pg.meta
            .workspaces()
            .create(other.id, "other")
            .await
            .unwrap();
    #[allow(clippy::disallowed_methods)]
    let other = other.scope();
    price_rows
        .create(&other, &acme_price("^acme-2$"))
        .await
        .unwrap();
    assert!(h.ingest.reload_prices().await.unwrap() >= 2);

    let usage = json!({
        "input_tokens": 1_000, "output_tokens": 2_000, "total_tokens": 3_000,
        "input_token_details": {"cache_read": 400},
    });
    let (priced, priced_run) = run("llm", "acme-1", &usage);
    let reported_usage = json!({"input_tokens": 1_000, "output_tokens": 2_000, "total_cost": 0.5});
    let (reported, reported_run) = run("llm", "acme-1", &reported_usage);
    let (chain, chain_run) = run("chain", "acme-1", &usage);
    let (unknown, unknown_run) = run("llm", "nobody-prices-this", &usage);
    let (foreign, foreign_run) = run("llm", "acme-2", &usage);
    let (embedding, embedding_run) = run("embedding", "acme-1", &json!({"input_tokens": 1_000}));
    batch(
        &h,
        &[
            priced_run,
            reported_run,
            chain_run,
            unknown_run,
            foreign_run,
            embedding_run,
        ],
    )
    .await;

    // 600 input tokens at $1/M, 400 cache reads at $0.5/M, 2,000 output
    // tokens at $2/M.
    let summary = h.run(priced).await.unwrap().summary;
    assert_eq!(summary.cost.prompt_cost, Some(Usd::from_nanos(800_000)));
    assert_eq!(
        summary.cost.completion_cost,
        Some(Usd::from_nanos(4_000_000))
    );
    assert_eq!(summary.cost.total_cost, Some(Usd::from_nanos(4_800_000)));
    // The producer's cost wins, even partial.
    let summary = h.run(reported).await.unwrap().summary;
    assert_eq!(summary.cost.total_cost, Some(Usd::from_nanos(500_000_000)));
    assert_eq!(summary.cost.prompt_cost, None);
    // Unknown costs stay unknown, never 0.
    for id in [unknown, foreign] {
        let summary = h.run(id).await.unwrap().summary;
        assert!(summary.cost.is_empty(), "{id}: {:?}", summary.cost);
        assert_eq!(summary.tokens.total_tokens, Some(3_000));
    }
    // A chain is never priced, and reads with its subtree's usage: none
    // (its own repeated usage stays in its usage details).
    let detail = h.run(chain).await.unwrap();
    assert!(detail.summary.cost.is_empty());
    assert!(detail.summary.tokens.is_empty());
    assert!(detail.usage_details.is_some());
    let summary = h.run(embedding).await.unwrap().summary;
    assert_eq!(summary.cost.total_cost, Some(Usd::from_nanos(1_000_000)));
    assert_eq!(summary.cost.completion_cost, None);
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn otlp_spans_are_priced_and_new_prices_load_in_the_background() {
    let h = Harness::with_config(IngestConfig {
        price_refresh_interval: Duration::from_millis(50),
        ..IngestConfig::default()
    })
    .await;
    // Added after ingest started: the refresh loop loads it.
    h.pg.meta
        .model_prices()
        .create(&h.scope, &acme_price("^acme-otel$"))
        .await
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let span_bytes = span_id();
    let trace_bytes = trace_id();
    loop {
        let export = request(
            attributes(&[("service.name", json!("svc"))]),
            vec![span(
                trace_bytes,
                span_bytes,
                None,
                "chat acme-otel",
                now_minus(3),
                Some(now_minus(2)),
                attributes(&[
                    ("gen_ai.operation.name", json!("chat")),
                    ("gen_ai.request.model", json!("acme-otel")),
                    ("gen_ai.provider.name", json!("openrouter")),
                    ("gen_ai.usage.input_tokens", json!(1_000)),
                    ("gen_ai.usage.output_tokens", json!(500)),
                ]),
            )],
        );
        let body = encode(&export);
        h.ingest
            .otlp(
                OtlpRequest {
                    info: h.info(
                        "/v1/traces",
                        Some(OtlpFormat::Protobuf.content_type()),
                        None,
                    ),
                    transport: OtlpTransport::Http(OtlpFormat::Protobuf),
                    project: None,
                },
                chunked(&body),
            )
            .await
            .unwrap();
        let summary = h
            .run(run_id(trace_bytes, span_bytes))
            .await
            .unwrap()
            .summary;
        // Each export is a new end event; the latest priced one wins.
        if summary.cost.total_cost.is_some() {
            assert_eq!(summary.cost.prompt_cost, Some(Usd::from_nanos(1_000_000)));
            assert_eq!(summary.cost.total_cost, Some(Usd::from_nanos(2_000_000)));
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the new price was never loaded"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers and default 30s clock: just security limits"]
async fn lim047_default_price_poll_and_lowered_interval() {
    for interval in [Duration::from_secs(30), Duration::from_millis(50)] {
        let h = Harness::with_config(IngestConfig {
            price_refresh_interval: interval,
            ..IngestConfig::default()
        })
        .await;
        tokio::time::sleep(Duration::from_millis(150)).await;
        let inserted = std::time::Instant::now();
        // Added after ingest started: the refresh loop loads it.
        h.pg.meta
            .model_prices()
            .create(&h.scope, &acme_price("^acme-otel$"))
            .await
            .unwrap();
        let deadline = std::time::Instant::now() + interval + Duration::from_secs(5);
        let span_bytes = span_id();
        let trace_bytes = trace_id();
        loop {
            let export = request(
                attributes(&[("service.name", json!("svc"))]),
                vec![span(
                    trace_bytes,
                    span_bytes,
                    None,
                    "chat acme-otel",
                    now_minus(3),
                    Some(now_minus(2)),
                    attributes(&[
                        ("gen_ai.operation.name", json!("chat")),
                        ("gen_ai.request.model", json!("acme-otel")),
                        ("gen_ai.provider.name", json!("openrouter")),
                        ("gen_ai.usage.input_tokens", json!(1_000)),
                        ("gen_ai.usage.output_tokens", json!(500)),
                    ]),
                )],
            );
            let body = encode(&export);
            h.ingest
                .otlp(
                    OtlpRequest {
                        info: h.info(
                            "/v1/traces",
                            Some(OtlpFormat::Protobuf.content_type()),
                            None,
                        ),
                        transport: OtlpTransport::Http(OtlpFormat::Protobuf),
                        project: None,
                    },
                    chunked(&body),
                )
                .await
                .unwrap();
            let summary = h
                .run(run_id(trace_bytes, span_bytes))
                .await
                .unwrap()
                .summary;
            // Each export is a new end event; the latest priced one wins.
            if summary.cost.total_cost.is_some() {
                assert_eq!(summary.cost.prompt_cost, Some(Usd::from_nanos(1_000_000)));
                assert_eq!(summary.cost.total_cost, Some(Usd::from_nanos(2_000_000)));
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the new price was never loaded"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(inserted.elapsed() >= interval.saturating_sub(Duration::from_millis(300)));
        h.drop().await;
    }
}

#[tokio::test]
#[ignore = "needs containers and default 60s clock: just security limits"]
async fn lim047_project_cache_default_and_lowered_expiry() {
    use orrery_ingest::resolve::projects::ProjectResolver;
    let h = Harness::new().await;
    // The entry's age counts from before the lookup's own Postgres round trips.
    for ttl in [Duration::from_secs(60), Duration::from_secs(1)] {
        let resolver = ProjectResolver::new(h.pg.meta.clone(), ttl);
        let name = format!("ttl-{}", uuid::Uuid::now_v7());
        let old = resolver.by_name(&h.scope, &name).await.unwrap();
        h.pg.meta.projects().delete(&h.scope, old).await.unwrap();
        assert_eq!(resolver.by_name(&h.scope, &name).await.unwrap(), old);
        tokio::time::sleep(ttl + Duration::from_millis(1)).await;
        let new = resolver.by_name(&h.scope, &name).await.unwrap();
        assert_ne!(new, old);
        assert!(
            h.pg.meta
                .projects()
                .get(&h.scope, old)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            h.pg.meta
                .projects()
                .get(&h.scope, new)
                .await
                .unwrap()
                .is_some()
        );
    }
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_price_committed_outside_the_overlap_is_read_with_every_row() {
    let h = Harness::new().await;
    let cache = PriceCache::new(h.pg.meta.clone());
    let prices = h.pg.meta.model_prices();
    prices
        .create(&h.scope, &acme_price("^acme-held$"))
        .await
        .unwrap();
    assert!(cache.refresh().await.unwrap());

    // Its transaction started an hour ago: a reload's overlap does not reach
    // it, and only the row count shows that the book holds too few.
    let late = prices
        .create(&h.scope, &acme_price("^acme-late$"))
        .await
        .unwrap();
    backdate_price(&h.pg.meta, late.id, 3_600.0).await;
    assert!(cache.refresh().await.unwrap());
    assert!(cache.book().contains(late.id));
    h.drop().await;
}
