//! F-20: usage extraction and pricing: a cost is never negative, it is
//! finite as a number, and more tokens never cost less.

use std::collections::BTreeMap;

use arbitrary::{Result, Unstructured};
use orrery_core::ids::ModelPriceId;
use orrery_core::pricing::{
    ModelPrice, PriceSource, UsdPerMillion, compile_pattern, cost, cost_with_count_policy,
};
use orrery_core::time::Timestamp;
use orrery_core::usage::{
    CostUsage, CountPolicy, TokenUsage, Usd, usage_from_langsmith, usage_from_langsmith_with,
    usage_from_otel,
};
use serde_json::Value;

fn price_text(u: &mut Unstructured<'_>) -> Result<UsdPerMillion> {
    let nanos = u.int_in_range(0..=1_000_000_000_000_000_i128)?;
    Ok(UsdPerMillion::from_nanos(nanos))
}

fn price(u: &mut Unstructured<'_>) -> Result<ModelPrice> {
    let mut input_details = BTreeMap::new();
    let mut output_details = BTreeMap::new();
    for name in ["cache_read", "cache_creation", "audio"] {
        if u.arbitrary()? {
            input_details.insert(name.to_owned(), price_text(u)?);
        }
    }
    for name in ["reasoning", "audio"] {
        if u.arbitrary()? {
            output_details.insert(name.to_owned(), price_text(u)?);
        }
    }
    Ok(ModelPrice {
        id: ModelPriceId::from_uuid(uuid::Uuid::nil()),
        workspace_id: None,
        provider: None,
        model_pattern: "m".to_owned(),
        input: price_text(u)?,
        output: price_text(u)?,
        input_details,
        output_details,
        valid_from: None,
        priority: 0,
        created_at: Timestamp::UNIX_EPOCH,
        source: PriceSource::Seed,
    })
}

fn sound(usd: Option<Usd>) {
    if let Some(usd) = usd {
        assert!(!usd.is_negative(), "{usd:?}");
        assert!(usd.to_dollars().is_finite());
    }
}

fn nanos(usd: Option<Usd>) -> i64 {
    usd.map_or(0, Usd::as_nanos)
}

fn sound_costs(costs: &CostUsage) {
    sound(costs.prompt_cost);
    sound(costs.completion_cost);
    sound(costs.total_cost);
}

fn details(u: &mut Unstructured<'_>) -> Result<Option<Value>> {
    if !u.arbitrary()? {
        return Ok(None);
    }
    let count = |u: &mut Unstructured<'_>| -> Result<u64> { u.arbitrary::<u64>() };
    Ok(Some(serde_json::json!({
        "input_token_details": {
            "cache_read": count(u)?,
            "audio": count(u)?,
        },
        "output_token_details": {"reasoning": count(u)?},
    })))
}

fn priced(data: &[u8]) -> Result<()> {
    let mut u = Unstructured::new(data);
    let price = price(&mut u)?;
    let details = details(&mut u)?;
    let prompt = u.arbitrary::<Option<u64>>()?;
    let completion = u.arbitrary::<Option<u64>>()?;
    let tokens = TokenUsage {
        prompt_tokens: prompt,
        completion_tokens: completion,
        total_tokens: None,
    }
    .normalized();
    let base = cost(&price, &tokens, details.as_ref());
    sound_costs(&base);
    assert_eq!(base.prompt_cost.is_some(), prompt.is_some());
    assert_eq!(base.completion_cost.is_some(), completion.is_some());
    if prompt.is_some() || completion.is_some() {
        let parts = i128::from(nanos(base.prompt_cost)) + i128::from(nanos(base.completion_cost));
        let total = i128::from(nanos(base.total_cost));
        // Parts saturate one by one; a sum past `i64` stays at the top.
        assert!(total == parts || total == i128::from(i64::MAX) || (total - parts).abs() <= 1);
    }

    // Monotone in tokens, for both counts and every detail breakdown.
    let more: u32 = u.arbitrary()?;
    let grown = TokenUsage {
        prompt_tokens: prompt.map(|n| n.saturating_add(u64::from(more))),
        completion_tokens: completion.map(|n| n.saturating_add(u64::from(more))),
        total_tokens: None,
    };
    let after = cost(&price, &grown, details.as_ref());
    assert!(nanos(after.prompt_cost) >= nanos(base.prompt_cost));
    assert!(nanos(after.completion_cost) >= nanos(base.completion_cost));
    assert!(nanos(after.total_cost) >= nanos(base.total_cost));

    for policy in [CountPolicy::Exact, CountPolicy::Legacy] {
        sound_costs(&cost_with_count_policy(&price, &tokens, details.as_ref(), policy));
    }
    Ok(())
}

fn parsed_prices(text: &str) {
    for price in [UsdPerMillion::parse(text), UsdPerMillion::parse_per_token(text)]
        .into_iter()
        .flatten()
    {
        assert!(price.as_nanos() >= 0);
        assert!(price.to_f64().is_finite());
        assert_eq!(UsdPerMillion::parse(&price.to_string()), Some(price));
    }
    if let Some(dollars) = text.trim().parse::<f64>().ok()
        && let Some(price) = UsdPerMillion::from_f64(dollars)
    {
        assert!(price.as_nanos() >= 0);
    }
    if text.len() < 256 {
        let _ = compile_pattern(text);
    }
}

fn extracted(value: &Value) {
    for extracted in [
        usage_from_langsmith(Some(value), None),
        usage_from_langsmith(None, Some(value)),
        usage_from_langsmith_with(Some(value), Some(value), CountPolicy::Legacy),
        usage_from_otel(|name| value.get(name)),
    ] {
        sound_costs(&extracted.cost);
        // A missing total is the sum of both parts, when it fits.
        let tokens = extracted.tokens;
        if let (Some(prompt), Some(completion)) = (tokens.prompt_tokens, tokens.completion_tokens) {
            let sum = prompt.checked_add(completion);
            assert!(tokens.total_tokens.is_some() || sum.is_none());
        }
    }
}

pub fn run(data: &[u8]) {
    let _ = priced(data);
    parsed_prices(&String::from_utf8_lossy(data));
    if let Ok(value) = orrery_ingest::json::parse(data) {
        extracted(&value);
    }
}
