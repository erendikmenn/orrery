//! B-2 cost refusal cases read back from real stores.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

mod common;

use std::collections::BTreeMap;

use common::{Harness, chunked};
use orrery_core::ids::RunId;
use orrery_core::pricing::UsdPerMillion;
use orrery_core::time::Timestamp;
use orrery_core::usage::Usd;
use orrery_ingest::testing::dotted_order;
use orrery_meta::NewModelPrice;
use serde_json::{Value, json};

async fn harness() -> Harness {
    let h = Harness::new().await;
    h.pg.meta
        .model_prices()
        .create(
            &h.scope,
            &NewModelPrice {
                provider: None,
                model_pattern: "^acceptance-model$".into(),
                input: UsdPerMillion::parse("1").unwrap(),
                output: UsdPerMillion::parse("2").unwrap(),
                input_details: BTreeMap::new(),
                output_details: BTreeMap::new(),
                valid_from: None,
                priority: 0,
            },
        )
        .await
        .unwrap();
    h.ingest.reload_prices().await.unwrap();
    h
}

fn run() -> (RunId, Value) {
    let id = RunId::new_v7();
    let start = Timestamp::now().saturating_add_micros(-5_000_000);
    (
        id,
        json!({
            "id": id, "trace_id": id, "dotted_order": dotted_order(None, start, id),
            "start_time": start.to_rfc3339(), "name": "cost acceptance", "run_type": "llm",
            "extra": {"metadata": {"ls_model_name": "acceptance-model"}},
            "outputs": {"usage_metadata": {"input_tokens": 1000, "output_tokens": 2000}}
        }),
    )
}

async fn batch(h: &Harness, body: Value) {
    h.ingest
        .batch(
            h.info("/runs/batch", Some("application/json"), None),
            chunked(&serde_json::to_vec(&body).unwrap()),
        )
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_partial_reported_cost_prevents_all_computed_parts() {
    let h = harness().await;
    for (key, value, nanos) in [
        ("input_cost", 0.0, 0),
        ("output_cost", 0.017, 17_000_000),
        ("total_cost", 0.019, 19_000_000),
    ] {
        let (id, mut body) = run();
        body["outputs"]["usage_metadata"][key] = json!(value);
        batch(&h, json!({"post": [body]})).await;
        let stored = h.run(id).await.unwrap().summary;
        let expected = Some(Usd::from_nanos(nanos));
        assert_eq!(
            stored.cost.prompt_cost,
            if key == "input_cost" { expected } else { None }
        );
        assert_eq!(
            stored.cost.completion_cost,
            if key == "output_cost" { expected } else { None }
        );
        assert_eq!(
            stored.cost.total_cost,
            if key == "total_cost" { expected } else { None }
        );
        assert_eq!(stored.tokens.total_tokens, Some(3000));
    }
    let (unknown, mut body) = run();
    body["extra"]["metadata"]["ls_model_name"] = json!("unpriced-acceptance-model");
    batch(&h, json!({"post": [body]})).await;
    let stored = h.run(unknown).await.unwrap().summary;
    assert_eq!(stored.cost.prompt_cost, None);
    assert_eq!(stored.cost.completion_cost, None);
    assert_eq!(stored.cost.total_cost, None);
    assert_eq!(stored.tokens.total_tokens, Some(3000));
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_pricing_cannot_borrow_type_model_or_usage_from_another_event() {
    let h = harness().await;
    for missing in ["run_type", "extra", "outputs"] {
        let (id, mut start) = run();
        start.as_object_mut().unwrap().remove("outputs");
        batch(&h, json!({"post": [start]})).await;
        let (_, mut patch) = run();
        patch["id"] = json!(id);
        patch.as_object_mut().unwrap().remove("trace_id");
        patch.as_object_mut().unwrap().remove("dotted_order");
        patch.as_object_mut().unwrap().remove("start_time");
        patch.as_object_mut().unwrap().remove(missing);
        patch["end_time"] = json!(Timestamp::now().to_rfc3339());
        batch(&h, json!({"patch": [patch]})).await;
        let stored = h.run(id).await.unwrap().summary;
        assert!(stored.cost.is_empty(), "event missing {missing}");
        assert_eq!(stored.model.as_deref(), Some("acceptance-model"));
        assert_eq!(
            stored
                .run_type
                .as_ref()
                .map(orrery_core::run::RunType::as_str),
            Some("llm")
        );
        assert_eq!(
            stored.tokens.total_tokens,
            if missing == "outputs" {
                None
            } else {
                Some(3000)
            }
        );
    }
    let (priced, body) = run();
    batch(&h, json!({"post": [body]})).await;
    assert_eq!(
        h.run(priced).await.unwrap().summary.cost.total_cost,
        Some(Usd::from_nanos(5_000_000))
    );
    h.drop().await;
}
