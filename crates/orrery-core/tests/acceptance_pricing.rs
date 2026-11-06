//! B-2 price selection and unknown/reported cost controls.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;

use orrery_core::ids::{ModelPriceId, WorkspaceId};
use orrery_core::pricing::{ModelPrice, PriceBook, PriceQuery, PriceSource, UsdPerMillion};
use orrery_core::run::RunFields;
use orrery_core::time::Timestamp;
use orrery_core::usage::{CostUsage, TokenUsage, Usd};

fn time(seconds: u64) -> Timestamp {
    Timestamp::from_unix_nanos(seconds * 1_000_000_000)
}

fn row(id: u128, workspace: Option<WorkspaceId>) -> ModelPrice {
    ModelPrice {
        id: ModelPriceId::from_uuid(uuid::Uuid::from_u128(id)),
        workspace_id: workspace,
        provider: None,
        model_pattern: "^acceptance-model$".into(),
        input: UsdPerMillion::parse("1").unwrap(),
        output: UsdPerMillion::parse("2").unwrap(),
        input_details: BTreeMap::new(),
        output_details: BTreeMap::new(),
        valid_from: Some(time(1)),
        priority: 0,
        created_at: time(2),
        source: PriceSource::Api,
    }
}

fn fields() -> RunFields {
    RunFields {
        run_type: Some("llm".into()),
        model: Some("acceptance-model".into()),
        tokens: TokenUsage {
            prompt_tokens: Some(1000),
            completion_tokens: Some(2000),
            total_tokens: Some(3000),
        },
        ..RunFields::default()
    }
}

#[test]
fn acceptance_price_precedence_cannot_be_reversed_by_lower_ranked_rows() {
    let workspace = WorkspaceId::new_v7();
    let mut global = row(99, None);
    global.priority = i32::MAX;
    global.created_at = time(9);
    let local = row(1, Some(workspace));
    let mut priority = row(2, Some(workspace));
    priority.priority = 1;
    let mut valid = priority.clone();
    valid.id = row(3, None).id;
    valid.valid_from = Some(time(3));
    let mut created = valid.clone();
    created.id = row(4, None).id;
    created.created_at = time(4);
    let mut id = created.clone();
    id.id = row(5, None).id;
    let ordered = [global, local, priority, valid, created, id];
    let query = PriceQuery {
        workspace_id: workspace,
        model: "acceptance-model",
        provider: None,
        start_time: time(10),
        received_at: time(10),
    };
    for end in 1..=ordered.len() {
        let candidates = ordered[..end].to_vec();
        let expected = candidates.last().unwrap().id;
        let mut reversed = candidates.clone();
        reversed.reverse();
        for rows in [candidates, reversed] {
            let book = PriceBook::new(rows);
            assert_eq!(book.find(&query).unwrap().id, expected);
        }
    }
    let foreign = PriceBook::new(vec![row(1, Some(WorkspaceId::new_v7()))]);
    assert!(foreign.find(&query).is_none());
}

#[test]
fn acceptance_reported_and_unknown_costs_cannot_be_filled_by_pricing() {
    let workspace = WorkspaceId::new_v7();
    let book = PriceBook::new(vec![row(1, Some(workspace))]);
    let mut accepted = fields();
    assert!(book.price_fields(&mut accepted, workspace, time(10), time(10)));
    assert_eq!(accepted.cost.total_cost, Some(Usd::from_nanos(5_000_000)));
    for cost in [
        CostUsage {
            prompt_cost: Some(Usd::from_nanos(0)),
            ..CostUsage::default()
        },
        CostUsage {
            completion_cost: Some(Usd::from_nanos(17)),
            ..CostUsage::default()
        },
        CostUsage {
            total_cost: Some(Usd::from_nanos(19)),
            ..CostUsage::default()
        },
    ] {
        let mut reported = fields();
        reported.cost = cost;
        assert!(!book.price_fields(&mut reported, workspace, time(10), time(10)));
        assert_eq!(reported.cost, cost);
    }
    for model in ["", "acceptance-model-suffix", "unknown"] {
        let mut unknown = fields();
        unknown.model = Some(model.into());
        assert!(!book.price_fields(&mut unknown, workspace, time(10), time(10)));
        assert_eq!(unknown.cost, CostUsage::default());
        assert_eq!(unknown.tokens.total_tokens, Some(3000));
    }
}
