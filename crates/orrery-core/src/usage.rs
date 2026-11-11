//! Token usage and cost (`docs/contracts/data-model.md` section 9).
//!
//! Costs are USD in fixed point with nine decimal places, the ClickHouse
//! `Decimal(18, 9)` columns, so sums are exact. Token and cost totals of
//! traces, threads, projects, experiments and stats count only model runs
//! (`llm` and `embedding`): parent runs often repeat their child's usage.

mod count;
pub use count::CountPolicy;

/// How a reported OTLP cost reaches `usage_details`, recorded in the mapping
/// version. The Decimal columns take [`Usd`] under either policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CostPolicy {
    /// Versions 1 to 5: the cost rounded to 1e-9 USD, Langfuse text parsed
    /// by `serde_json`.
    Rounded,
    /// Version 6: the source number, Langfuse text parsed as a payload.
    Source,
}

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

/// An amount in US dollars with nine decimal places.
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Usd(i64);

impl Usd {
    /// Units per dollar.
    pub const SCALE: i64 = 1_000_000_000;
    /// Zero dollars.
    pub const ZERO: Self = Self(0);

    /// An amount of `nanos` billionths of a dollar.
    pub const fn from_nanos(nanos: i64) -> Self {
        Self(nanos)
    }

    /// Billionths of a dollar.
    pub const fn as_nanos(self) -> i64 {
        self.0
    }

    /// The nearest representable amount, or `None` when `dollars` is not
    /// finite or does not fit (about ±9.2 billion dollars).
    pub fn from_dollars(dollars: f64) -> Option<Self> {
        // i64::MAX as f64 rounds up to 2^63, so compare strictly below it.
        const LIMIT: f64 = 9_223_372_036.0;
        if !dollars.is_finite() || dollars.abs() >= LIMIT {
            return None;
        }
        #[allow(clippy::cast_possible_truncation)]
        let nanos = (dollars * 1e9).round() as i64;
        Some(Self(nanos))
    }

    /// The amount as a float (for JSON).
    #[allow(clippy::cast_precision_loss)]
    pub fn to_dollars(self) -> f64 {
        self.0 as f64 / 1e9
    }

    /// The sum, saturating at the bounds.
    #[must_use]
    pub const fn saturating_add(self, other: Self) -> Self {
        Self(self.0.saturating_add(other.0))
    }

    /// Whether the amount is below zero.
    pub const fn is_negative(self) -> bool {
        self.0 < 0
    }
}

impl fmt::Display for Usd {
    /// Exact decimal text with trailing zeros removed (`0.000123`, `2`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let sign = if self.0 < 0 { "-" } else { "" };
        let abs = self.0.unsigned_abs();
        let scale = Self::SCALE.unsigned_abs();
        let (whole, frac) = (abs / scale, abs % scale);
        if frac == 0 {
            write!(f, "{sign}{whole}")
        } else {
            let digits = format!("{frac:09}");
            write!(f, "{sign}{whole}.{}", digits.trim_end_matches('0'))
        }
    }
}

impl fmt::Debug for Usd {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Usd({self})")
    }
}

impl Serialize for Usd {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_f64(self.to_dollars())
    }
}

impl<'de> Deserialize<'de> for Usd {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let dollars = f64::deserialize(deserializer)?;
        Self::from_dollars(dollars).ok_or_else(|| serde::de::Error::custom("cost out of range"))
    }
}

/// Token counts of one run. `None` means "not reported".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsage {
    /// Input (prompt) tokens.
    pub prompt_tokens: Option<u64>,
    /// Output (completion) tokens.
    pub completion_tokens: Option<u64>,
    /// Total tokens.
    pub total_tokens: Option<u64>,
}

impl TokenUsage {
    /// Fills a missing total with the sum of both parts when both are
    /// present.
    #[must_use]
    pub fn normalized(mut self) -> Self {
        if self.total_tokens.is_none()
            && let (Some(prompt), Some(completion)) = (self.prompt_tokens, self.completion_tokens)
        {
            self.total_tokens = prompt.checked_add(completion);
        }
        self
    }

    /// Whether no count is reported.
    pub const fn is_empty(&self) -> bool {
        self.prompt_tokens.is_none()
            && self.completion_tokens.is_none()
            && self.total_tokens.is_none()
    }
}

/// Costs of one run in USD. `None` means "not reported".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CostUsage {
    /// Cost of the input tokens.
    pub prompt_cost: Option<Usd>,
    /// Cost of the output tokens.
    pub completion_cost: Option<Usd>,
    /// Total cost.
    pub total_cost: Option<Usd>,
}

impl CostUsage {
    /// Fills a missing total with the sum of both parts when both are
    /// present.
    #[must_use]
    pub fn normalized(mut self) -> Self {
        if self.total_cost.is_none()
            && let (Some(prompt), Some(completion)) = (self.prompt_cost, self.completion_cost)
        {
            self.total_cost = Some(prompt.saturating_add(completion));
        }
        self
    }

    /// Whether no cost is reported.
    pub const fn is_empty(&self) -> bool {
        self.prompt_cost.is_none() && self.completion_cost.is_none() && self.total_cost.is_none()
    }
}

/// Usage extracted from one LangSmith run operation.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ExtractedUsage {
    /// Token counts.
    pub tokens: TokenUsage,
    /// Reported costs.
    pub cost: CostUsage,
    /// The whole `usage_metadata` object (token and cost details), when one
    /// was found.
    pub details: Option<Value>,
}

/// Whether a run of `run_type` counts toward token and cost totals: only
/// model runs (`llm`, `embedding`) do.
pub fn counts_toward_totals(run_type: &str) -> bool {
    matches!(run_type, "llm" | "embedding")
}

/// Extracts usage from a LangSmith run's `outputs` and `extra`
/// (`docs/contracts/data-model.md` section 9): `outputs.usage_metadata`,
/// else `extra.metadata.usage_metadata`, else the legacy `LangChain`
/// `outputs.llm_output.token_usage`. Negative or non-integer counts and
/// negative or non-finite costs are dropped.
pub fn usage_from_langsmith(outputs: Option<&Value>, extra: Option<&Value>) -> ExtractedUsage {
    usage_from_langsmith_with(outputs, extra, CountPolicy::Exact)
}

/// Extract usage under the count conversion recorded by an archive mapping.
pub fn usage_from_langsmith_with(
    outputs: Option<&Value>,
    extra: Option<&Value>,
    policy: CountPolicy,
) -> ExtractedUsage {
    let count = |value| policy.langsmith(value);
    let usage_metadata = outputs
        .and_then(|o| o.get("usage_metadata"))
        .filter(|v| v.is_object())
        .or_else(|| {
            extra
                .and_then(|e| e.get("metadata"))
                .and_then(|m| m.get("usage_metadata"))
                .filter(|v| v.is_object())
        });
    if let Some(usage) = usage_metadata {
        return ExtractedUsage {
            tokens: TokenUsage {
                prompt_tokens: count(usage.get("input_tokens")),
                completion_tokens: count(usage.get("output_tokens")),
                total_tokens: count(usage.get("total_tokens")),
            }
            .normalized(),
            cost: CostUsage {
                prompt_cost: cost(usage.get("input_cost")),
                completion_cost: cost(usage.get("output_cost")),
                total_cost: cost(usage.get("total_cost")),
            }
            .normalized(),
            details: Some(usage.clone()),
        };
    }
    let token_usage = outputs
        .and_then(|o| o.get("llm_output"))
        .and_then(|l| l.get("token_usage"))
        .filter(|v| v.is_object());
    match token_usage {
        Some(usage) => ExtractedUsage {
            tokens: TokenUsage {
                prompt_tokens: count(usage.get("prompt_tokens")),
                completion_tokens: count(usage.get("completion_tokens")),
                total_tokens: count(usage.get("total_tokens")),
            }
            .normalized(),
            cost: CostUsage::default(),
            details: None,
        },
        None => ExtractedUsage::default(),
    }
}

/// A cost: a non-negative, finite JSON number.
fn cost(value: Option<&Value>) -> Option<Usd> {
    value
        .and_then(Value::as_f64)
        .and_then(Usd::from_dollars)
        .filter(|usd| !usd.is_negative())
}

/// An accepted cost and the number it came from.
fn reported(value: Option<&Value>) -> Option<(Usd, &Value)> {
    Some((cost(value)?, value?))
}

/// The OTLP attributes of each token count, in order of preference
/// (`docs/contracts/data-model.md` section 9): the current OpenTelemetry
/// generative-AI names, their deprecated predecessors, Traceloop's and
/// OpenInference's.
pub mod otel_names {
    /// Input (prompt) tokens.
    pub const INPUT_TOKENS: [&str; 3] = [
        "gen_ai.usage.input_tokens",
        "gen_ai.usage.prompt_tokens",
        "llm.token_count.prompt",
    ];
    /// Output (completion) tokens.
    pub const OUTPUT_TOKENS: [&str; 3] = [
        "gen_ai.usage.output_tokens",
        "gen_ai.usage.completion_tokens",
        "llm.token_count.completion",
    ];
    /// Total tokens.
    pub const TOTAL_TOKENS: [&str; 3] = [
        "gen_ai.usage.total_tokens",
        "llm.usage.total_tokens",
        "llm.token_count.total",
    ];
    /// Input tokens read from a prompt cache
    /// (`input_token_details.cache_read`).
    pub const CACHE_READ_TOKENS: [&str; 3] = [
        "gen_ai.usage.cache_read.input_tokens",
        "gen_ai.usage.cache_read_input_tokens",
        "llm.token_count.prompt_details.cache_read",
    ];
    /// Input tokens written to a prompt cache
    /// (`input_token_details.cache_creation`).
    pub const CACHE_WRITE_TOKENS: [&str; 4] = [
        "gen_ai.usage.cache_write.input_tokens",
        "gen_ai.usage.cache_creation.input_tokens",
        "gen_ai.usage.cache_creation_input_tokens",
        "llm.token_count.prompt_details.cache_write",
    ];
    /// Audio input tokens (`input_token_details.audio`).
    pub const AUDIO_INPUT_TOKENS: [&str; 2] = [
        "gen_ai.usage.audio.input_tokens",
        "llm.token_count.prompt_details.audio",
    ];
    /// Reasoning output tokens (`output_token_details.reasoning`).
    pub const REASONING_TOKENS: [&str; 4] = [
        "gen_ai.usage.reasoning.output_tokens",
        "gen_ai.usage.reasoning_tokens",
        "llm.usage.reasoning_tokens",
        "llm.token_count.completion_details.reasoning",
    ];
    /// Audio output tokens (`output_token_details.audio`).
    pub const AUDIO_OUTPUT_TOKENS: [&str; 2] = [
        "gen_ai.usage.audio.output_tokens",
        "llm.token_count.completion_details.audio",
    ];
    /// Cost of the input tokens (USD).
    pub const INPUT_COST: [&str; 1] = ["llm.cost.prompt"];
    /// Cost of the output tokens (USD).
    pub const OUTPUT_COST: [&str; 1] = ["llm.cost.completion"];
    /// Total cost (USD).
    pub const TOTAL_COST: [&str; 1] = ["llm.cost.total"];
    /// Langfuse's usage object (a JSON object as text).
    pub const LANGFUSE_USAGE: &str = "langfuse.observation.usage_details";
    /// Langfuse's cost object (a JSON object as text).
    pub const LANGFUSE_COST: &str = "langfuse.observation.cost_details";
}

/// The keys of Langfuse's usage and cost objects, in order of preference:
/// its own names, then the usage names of `OpenAI` that its `OpenAI` wrapper
/// sends.
const LANGFUSE_INPUT: [&str; 3] = ["input", "prompt_tokens", "input_tokens"];
const LANGFUSE_OUTPUT: [&str; 3] = ["output", "completion_tokens", "output_tokens"];
const LANGFUSE_TOTAL: [&str; 2] = ["total", "total_tokens"];

/// Extracts usage from the attributes of an OTLP span
/// (`docs/contracts/data-model.md` section 9). `attribute(name)` returns
/// an attribute's value as JSON.
///
/// Each count takes the first of its attributes ([`otel_names`]) that
/// holds a non-negative integer (a float without fraction counts too:
/// JavaScript numbers), else the matching key of Langfuse's
/// `usage_details`; costs take OpenInference's `llm.cost.*`, else
/// Langfuse's `cost_details`. A missing total is the sum of both parts.
/// `details` is the usage in LangSmith's `usage_metadata` shape
/// (`input_tokens`, `output_tokens`, `total_tokens`,
/// `input_token_details` with `cache_read`, `cache_creation` and
/// `audio`, `output_token_details` with `reasoning` and `audio`, and
/// `input_cost`, `output_cost`, `total_cost`), so both protocols read the
/// same; it is `None` when the span reports no usage. A reported cost keeps
/// its source number there ([`CostPolicy`]); a derived total is the typed sum.
pub fn usage_from_otel<'a>(attribute: impl Fn(&str) -> Option<&'a Value>) -> ExtractedUsage {
    usage_from_otel_with(attribute, CountPolicy::Exact, CostPolicy::Source)
}

/// Extract OTLP usage with the recorded historical or current policies.
pub fn usage_from_otel_with<'a>(
    attribute: impl Fn(&str) -> Option<&'a Value>,
    policy: CountPolicy,
    cost_policy: CostPolicy,
) -> ExtractedUsage {
    usage_from_otel_profiled(attribute, policy, cost_policy, &ProfileCounts::default())
}

/// The counts a producer profile supplies for one span
/// (`docs/contracts/data-model.md` section 9, mapping rules 7 on). Each is
/// used only where the attributes of [`otel_names`] and Langfuse's objects
/// give none.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProfileCounts {
    /// Input (prompt) tokens.
    pub input: Option<u64>,
    /// Output (completion) tokens.
    pub output: Option<u64>,
    /// Input tokens read from a prompt cache.
    pub cache_read: Option<u64>,
    /// Input tokens written to a prompt cache.
    pub cache_creation: Option<u64>,
    /// Reasoning output tokens.
    pub reasoning: Option<u64>,
}

/// Like [`usage_from_otel_with`], with the counts of a producer profile
/// ranked after every other source of the same count.
pub fn usage_from_otel_profiled<'a>(
    attribute: impl Fn(&str) -> Option<&'a Value>,
    policy: CountPolicy,
    cost_policy: CostPolicy,
    profile: &ProfileCounts,
) -> ExtractedUsage {
    let lenient_count = |value| policy.otel(value);
    let first_count = |names: &[&str]| names.iter().find_map(|name| lenient_count(attribute(name)));
    let first_cost = |names: &[&str]| names.iter().find_map(|name| reported(attribute(name)));
    let langfuse_usage = json_object(attribute(otel_names::LANGFUSE_USAGE), cost_policy);
    let langfuse_cost = json_object(attribute(otel_names::LANGFUSE_COST), cost_policy);
    let langfuse_count = |keys: &[&str]| {
        langfuse_usage
            .as_ref()
            .and_then(|usage| keys.iter().find_map(|key| lenient_count(usage.get(*key))))
    };
    let langfuse_cost_of = |key: &str| langfuse_cost.as_ref().and_then(|c| reported(c.get(key)));

    let tokens = TokenUsage {
        prompt_tokens: first_count(&otel_names::INPUT_TOKENS)
            .or_else(|| langfuse_count(&LANGFUSE_INPUT))
            .or(profile.input),
        completion_tokens: first_count(&otel_names::OUTPUT_TOKENS)
            .or_else(|| langfuse_count(&LANGFUSE_OUTPUT))
            .or(profile.output),
        total_tokens: first_count(&otel_names::TOTAL_TOKENS)
            .or_else(|| langfuse_count(&LANGFUSE_TOTAL)),
    }
    .normalized();
    let input_cost = first_cost(&otel_names::INPUT_COST).or_else(|| langfuse_cost_of("input"));
    let output_cost = first_cost(&otel_names::OUTPUT_COST).or_else(|| langfuse_cost_of("output"));
    let total_cost = first_cost(&otel_names::TOTAL_COST).or_else(|| langfuse_cost_of("total"));
    let costs = CostUsage {
        prompt_cost: input_cost.map(|(amount, _)| amount),
        completion_cost: output_cost.map(|(amount, _)| amount),
        total_cost: total_cost.map(|(amount, _)| amount),
    }
    .normalized();

    let langfuse_detail = |group: &str, key: &str| {
        langfuse_usage
            .as_ref()
            .and_then(|usage| usage.get(group))
            .and_then(|group| lenient_count(group.get(key)))
    };
    let mut input_details = serde_json::Map::new();
    let mut output_details = serde_json::Map::new();
    let put = |map: &mut serde_json::Map<String, Value>, key: &str, value: Option<u64>| {
        if let Some(value) = value {
            map.insert(key.to_owned(), Value::from(value));
        }
    };
    put(
        &mut input_details,
        "cache_read",
        first_count(&otel_names::CACHE_READ_TOKENS)
            .or_else(|| langfuse_detail("prompt_tokens_details", "cached_tokens"))
            .or(profile.cache_read),
    );
    put(
        &mut input_details,
        "cache_creation",
        first_count(&otel_names::CACHE_WRITE_TOKENS).or(profile.cache_creation),
    );
    put(
        &mut input_details,
        "audio",
        first_count(&otel_names::AUDIO_INPUT_TOKENS)
            .or_else(|| langfuse_detail("prompt_tokens_details", "audio_tokens")),
    );
    put(
        &mut output_details,
        "reasoning",
        first_count(&otel_names::REASONING_TOKENS)
            .or_else(|| langfuse_detail("completion_tokens_details", "reasoning_tokens"))
            .or(profile.reasoning),
    );
    put(
        &mut output_details,
        "audio",
        first_count(&otel_names::AUDIO_OUTPUT_TOKENS)
            .or_else(|| langfuse_detail("completion_tokens_details", "audio_tokens")),
    );

    let mut details = token_details(&tokens, input_details, output_details);
    for (key, amount, source) in [
        ("input_cost", costs.prompt_cost, input_cost),
        ("output_cost", costs.completion_cost, output_cost),
        ("total_cost", costs.total_cost, total_cost),
    ] {
        let source = source.filter(|_| cost_policy == CostPolicy::Source);
        if let Some((_, number)) = source {
            details.insert(key.to_owned(), number.clone());
        } else if let Some(amount) = amount {
            details.insert(key.to_owned(), Value::from(amount.to_dollars()));
        }
    }
    ExtractedUsage {
        tokens,
        cost: costs,
        details: (!details.is_empty()).then_some(Value::Object(details)),
    }
}

/// The token counts of `usage_details`, with the detail objects that hold any.
fn token_details(
    tokens: &TokenUsage,
    input_details: serde_json::Map<String, Value>,
    output_details: serde_json::Map<String, Value>,
) -> serde_json::Map<String, Value> {
    let mut details = serde_json::Map::new();
    for (key, count) in [
        ("input_tokens", tokens.prompt_tokens),
        ("output_tokens", tokens.completion_tokens),
        ("total_tokens", tokens.total_tokens),
    ] {
        if let Some(count) = count {
            details.insert(key.to_owned(), Value::from(count));
        }
    }
    for (key, map) in [
        ("input_token_details", input_details),
        ("output_token_details", output_details),
    ] {
        if !map.is_empty() {
            details.insert(key.to_owned(), Value::Object(map));
        }
    }
    details
}

/// A JSON object given as an object or as JSON text.
fn json_object(
    value: Option<&Value>,
    policy: CostPolicy,
) -> Option<serde_json::Map<String, Value>> {
    match value? {
        Value::Object(map) => Some(map.clone()),
        Value::String(text) => {
            let parsed = match policy {
                CostPolicy::Rounded => serde_json::from_str(text).ok(),
                CostPolicy::Source => crate::json::parse(text).ok(),
            };
            match parsed {
                Some(Value::Object(map)) => Some(map),
                _ => None,
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn count_overflow_keeps_parts_and_a_valid_explicit_total() {
        for total in [None, Some(9)] {
            let mut usage = json!({"usage_metadata":{"input_tokens":u64::MAX,"output_tokens":1}});
            if let Some(n) = total {
                usage["usage_metadata"]["total_tokens"] = json!(n);
            }
            let found = usage_from_langsmith(Some(&usage), None).tokens;
            assert_eq!(found.prompt_tokens, Some(u64::MAX));
            assert_eq!(found.completion_tokens, Some(1));
            assert_eq!(found.total_tokens, total);
        }
        let usage =
            crate::json::parse(r#"{"usage_metadata":{"input_tokens":3.0,"output_tokens":2e0}}"#)
                .unwrap();
        assert_eq!(
            usage_from_langsmith(Some(&usage), None).tokens.total_tokens,
            Some(5)
        );
    }

    #[test]
    fn usd_is_exact_fixed_point() {
        assert_eq!(Usd::from_dollars(0.000_123), Some(Usd::from_nanos(123_000)));
        assert_eq!(Usd::from_dollars(1.5).unwrap().to_string(), "1.5");
        assert_eq!(Usd::from_nanos(2_000_000_000).to_string(), "2");
        assert_eq!(Usd::from_nanos(-1).to_string(), "-0.000000001");
        assert_eq!(Usd::from_nanos(123_000).to_string(), "0.000123");
        assert_eq!(Usd::from_dollars(f64::NAN), None);
        assert_eq!(Usd::from_dollars(1e10), None);
        assert_eq!(
            Usd::from_nanos(i64::MAX).saturating_add(Usd::from_nanos(1)),
            Usd::from_nanos(i64::MAX)
        );
        assert_eq!(
            serde_json::to_string(&Usd::from_nanos(1_500_000)).unwrap(),
            "0.0015"
        );
        assert_eq!(
            serde_json::from_str::<Usd>("0.0015").unwrap(),
            Usd::from_nanos(1_500_000)
        );
        assert!(serde_json::from_str::<Usd>("1e300").is_err());
    }

    /// The binary64 product is rounded, not the exact value of the double:
    /// 884.1079958715 lies just below a half nanodollar, its product on it.
    #[test]
    fn a_cost_rounds_its_binary64_product() {
        assert_eq!(
            Usd::from_dollars(884.107_995_871_5),
            Some(Usd::from_nanos(884_107_995_872))
        );
        assert_eq!(Usd::from_dollars(4e-10), Some(Usd::ZERO));
        assert_eq!(Usd::from_dollars(-1e-10), Some(Usd::ZERO));
    }

    #[test]
    fn totals_are_filled_from_parts() {
        let tokens = TokenUsage {
            prompt_tokens: Some(3),
            completion_tokens: Some(4),
            total_tokens: None,
        };
        assert_eq!(tokens.normalized().total_tokens, Some(7));
        let reported = TokenUsage {
            total_tokens: Some(10),
            ..tokens
        };
        assert_eq!(reported.normalized().total_tokens, Some(10));
        assert!(TokenUsage::default().is_empty());
        let cost = CostUsage {
            prompt_cost: Usd::from_dollars(0.1),
            completion_cost: Usd::from_dollars(0.2),
            total_cost: None,
        };
        assert_eq!(cost.normalized().total_cost, Usd::from_dollars(0.3));
    }

    #[test]
    fn extracts_usage_metadata_from_outputs_first() {
        let outputs = json!({"usage_metadata": {
            "input_tokens": 12, "output_tokens": 5,
            "input_token_details": {"cache_read": 2},
            "input_cost": 0.000_012, "output_cost": 0.000_01
        }});
        let extra = json!({"metadata": {"usage_metadata": {"input_tokens": 999}}});
        let usage = usage_from_langsmith(Some(&outputs), Some(&extra));
        assert_eq!(usage.tokens.prompt_tokens, Some(12));
        assert_eq!(usage.tokens.total_tokens, Some(17));
        assert_eq!(usage.cost.prompt_cost, Some(Usd::from_nanos(12_000)));
        assert_eq!(usage.cost.total_cost, Some(Usd::from_nanos(22_000)));
        assert_eq!(usage.details.as_ref(), outputs.get("usage_metadata"));
    }

    #[test]
    fn falls_back_to_extra_then_llm_output() {
        let extra = json!({"metadata": {"usage_metadata": {"input_tokens": 1, "output_tokens": 2, "total_tokens": 3}}});
        let usage = usage_from_langsmith(Some(&json!({})), Some(&extra));
        assert_eq!(usage.tokens.total_tokens, Some(3));

        let outputs =
            json!({"llm_output": {"token_usage": {"prompt_tokens": 4, "completion_tokens": 6}}});
        let usage = usage_from_langsmith(Some(&outputs), None);
        assert_eq!(usage.tokens.total_tokens, Some(10));
        assert_eq!(usage.details, None);

        assert_eq!(usage_from_langsmith(None, None), ExtractedUsage::default());
    }

    #[test]
    fn invalid_counts_and_costs_are_dropped() {
        let outputs = json!({"usage_metadata": {
            "input_tokens": -1, "output_tokens": 2.5, "total_tokens": "7",
            "input_cost": -0.1, "output_cost": "x"
        }});
        let usage = usage_from_langsmith(Some(&outputs), None);
        assert!(usage.tokens.is_empty());
        assert!(usage.cost.is_empty());
    }

    fn otel(attributes: &Value) -> ExtractedUsage {
        usage_from_otel(|name| attributes.get(name))
    }

    #[test]
    fn otel_usage_takes_the_first_present_name() {
        let usage = otel(&json!({
            "gen_ai.usage.input_tokens": 20,
            "gen_ai.usage.prompt_tokens": 99,
            "gen_ai.usage.output_tokens": 5.0,
            "gen_ai.usage.cache_read.input_tokens": 3,
            "gen_ai.usage.cache_creation.input_tokens": 1,
            "gen_ai.usage.reasoning_tokens": 2,
        }));
        assert_eq!(
            usage.tokens,
            TokenUsage {
                prompt_tokens: Some(20),
                completion_tokens: Some(5),
                total_tokens: Some(25),
            }
        );
        assert_eq!(
            usage.details,
            Some(json!({
                "input_tokens": 20, "output_tokens": 5, "total_tokens": 25,
                "input_token_details": {"cache_read": 3, "cache_creation": 1},
                "output_token_details": {"reasoning": 2},
            }))
        );
        assert!(usage.cost.is_empty());
    }

    #[test]
    fn otel_usage_reads_deprecated_and_openinference_names() {
        let usage = otel(&json!({
            "gen_ai.usage.prompt_tokens": 7,
            "gen_ai.usage.completion_tokens": 3,
            "llm.usage.total_tokens": 11,
        }));
        assert_eq!(usage.tokens.total_tokens, Some(11));
        let usage = otel(&json!({
            "llm.token_count.prompt": 4,
            "llm.token_count.completion": 6,
            "llm.token_count.total": 10,
            "llm.token_count.prompt_details.audio": 1,
            "llm.token_count.completion_details.reasoning": 2,
            "llm.cost.prompt": 0.000_01,
            "llm.cost.completion": 0.000_02,
        }));
        assert_eq!(usage.tokens.prompt_tokens, Some(4));
        assert_eq!(usage.cost.total_cost, Some(Usd::from_nanos(30_000)));
        let details = usage.details.unwrap();
        assert_eq!(details["input_token_details"], json!({"audio": 1}));
        assert_eq!(details["output_token_details"], json!({"reasoning": 2}));
        assert_eq!(details["input_cost"], json!(0.000_01));
    }

    #[test]
    fn profile_counts_rank_after_every_other_source() {
        let profile = ProfileCounts {
            input: Some(100),
            output: Some(10),
            cache_read: Some(60),
            cache_creation: Some(30),
            reasoning: Some(4),
        };
        let profiled = |attributes: &Value| {
            usage_from_otel_profiled(
                |name| attributes.get(name),
                CountPolicy::Exact,
                CostPolicy::Source,
                &profile,
            )
        };
        // Alone, the profile fills every count, and the total is derived.
        let alone = profiled(&json!({}));
        assert_eq!(
            alone.tokens,
            TokenUsage {
                prompt_tokens: Some(100),
                completion_tokens: Some(10),
                total_tokens: Some(110),
            }
        );
        assert_eq!(
            alone.details,
            Some(json!({
                "input_tokens": 100, "output_tokens": 10, "total_tokens": 110,
                "input_token_details": {"cache_read": 60, "cache_creation": 30},
                "output_token_details": {"reasoning": 4},
            }))
        );
        // A standard name, or Langfuse's object, wins each count it gives; an
        // invalid one gives none.
        let ranked = profiled(&json!({
            "gen_ai.usage.input_tokens": 7,
            "gen_ai.usage.output_tokens": -1,
            "gen_ai.usage.cache_read.input_tokens": 2,
            "langfuse.observation.usage_details":
                r#"{"completion_tokens_details": {"reasoning_tokens": 1}}"#,
        }));
        assert_eq!(ranked.tokens.prompt_tokens, Some(7));
        assert_eq!(ranked.tokens.completion_tokens, Some(10));
        assert_eq!(
            ranked.details.as_ref().unwrap()["input_token_details"],
            json!({"cache_read": 2, "cache_creation": 30})
        );
        assert_eq!(
            ranked.details.unwrap()["output_token_details"],
            json!({"reasoning": 1})
        );
        // Without a profile nothing changes.
        assert_eq!(
            usage_from_otel_profiled(
                |_| None,
                CountPolicy::Exact,
                CostPolicy::Source,
                &ProfileCounts::default()
            ),
            ExtractedUsage::default()
        );
    }

    #[test]
    fn otel_usage_falls_back_to_langfuse_details() {
        let usage = otel(&json!({
            "langfuse.observation.usage_details":
                r#"{"prompt_tokens": 20, "completion_tokens": 4, "total_tokens": 24,
                    "prompt_tokens_details": {"cached_tokens": 2},
                    "completion_tokens_details": {"reasoning_tokens": 1}}"#,
            "langfuse.observation.cost_details": r#"{"total": 4e-06}"#,
        }));
        assert_eq!(usage.tokens.prompt_tokens, Some(20));
        assert_eq!(usage.tokens.total_tokens, Some(24));
        assert_eq!(usage.cost.total_cost, Some(Usd::from_nanos(4_000)));
        let details = usage.details.unwrap();
        assert_eq!(details["input_token_details"]["cache_read"], json!(2));
        assert_eq!(details["output_token_details"]["reasoning"], json!(1));

        let usage = otel(&json!({
            "langfuse.observation.usage_details": {"input": 1, "output": 2},
        }));
        assert_eq!(usage.tokens.total_tokens, Some(3));
    }

    fn cost_details(attributes: &str, policy: CostPolicy) -> ExtractedUsage {
        let attributes = crate::json::parse(attributes).unwrap();
        usage_from_otel_with(|name| attributes.get(name), CountPolicy::Exact, policy)
    }

    #[test]
    fn a_reported_cost_keeps_its_number_and_only_the_columns_round_it() {
        let usage = cost_details(
            r#"{"llm.cost.prompt":4e-10,"llm.cost.completion":0.004560000000000001,
                "llm.cost.total":0.023993399999999998}"#,
            CostPolicy::Source,
        );
        assert_eq!(
            usage.details.unwrap().to_string(),
            r#"{"input_cost":4e-10,"output_cost":0.004560000000000001,"total_cost":0.023993399999999998}"#
        );
        assert_eq!(usage.cost.prompt_cost, Some(Usd::ZERO));
        assert_eq!(usage.cost.completion_cost, Some(Usd::from_nanos(4_560_000)));
        assert_eq!(usage.cost.total_cost, Some(Usd::from_nanos(23_993_400)));
    }

    #[test]
    fn langfuse_cost_text_keeps_its_tokens_and_counts_read_as_a_payload() {
        let attributes = json!({
            "langfuse.observation.cost_details": r#"{"input":1E-06,"output":2.50E-6,"total":3.5e-6}"#,
            "langfuse.observation.usage_details": r#"{"$serde_json::private::Number":"1","input":1E+001}"#,
        })
        .to_string();
        let usage = cost_details(&attributes, CostPolicy::Source);
        assert_eq!(
            usage.details.unwrap().to_string(),
            r#"{"input_cost":1E-06,"input_tokens":10,"output_cost":2.50E-6,"total_cost":3.5e-6}"#
        );
        assert_eq!(usage.cost.total_cost, Some(Usd::from_nanos(3_500)));
        // Version 5 lost that spelling, and refused the key.
        let usage = cost_details(&attributes, CostPolicy::Rounded);
        assert_eq!(
            usage.details.unwrap().to_string(),
            r#"{"input_cost":1e-6,"output_cost":2.5e-6,"total_cost":3.5e-6}"#
        );
    }

    #[test]
    fn a_refused_cost_stays_out_and_a_derived_total_is_the_typed_sum() {
        let usage = cost_details(
            r#"{"llm.cost.prompt":0.1,"llm.cost.completion":0.2,"llm.cost.total":-1}"#,
            CostPolicy::Source,
        );
        assert_eq!(
            usage.details.unwrap().to_string(),
            r#"{"input_cost":0.1,"output_cost":0.2,"total_cost":0.3}"#
        );
        for refused in ["-0.1", "1e400", "1e10", r#""0.1""#, "null"] {
            let usage = cost_details(
                &format!(r#"{{"llm.cost.total":{refused}}}"#),
                CostPolicy::Source,
            );
            assert_eq!(usage, ExtractedUsage::default(), "{refused}");
        }
    }

    #[test]
    fn versions_up_to_five_keep_the_rounded_cost() {
        let usage = cost_details(
            r#"{"llm.cost.prompt":4e-10,"llm.cost.total":0.023993399999999998}"#,
            CostPolicy::Rounded,
        );
        assert_eq!(
            usage.details.unwrap().to_string(),
            r#"{"input_cost":0.0,"total_cost":0.0239934}"#
        );
    }

    #[test]
    fn otel_usage_drops_invalid_values() {
        let usage = otel(&json!({
            "gen_ai.usage.input_tokens": -1,
            "gen_ai.usage.output_tokens": 2.5,
            "gen_ai.usage.total_tokens": "7",
            "llm.cost.total": -0.1,
            "langfuse.observation.usage_details": "not json",
        }));
        assert_eq!(usage, ExtractedUsage::default());
        assert_eq!(otel(&json!({})), ExtractedUsage::default());
        // A count beyond 2^53 as a float is not exact and is dropped.
        let usage = otel(&json!({"gen_ai.usage.input_tokens": 1e300}));
        assert!(usage.tokens.is_empty());
    }

    #[test]
    fn only_model_runs_count_toward_totals() {
        assert!(counts_toward_totals("llm"));
        assert!(counts_toward_totals("embedding"));
        for other in ["chain", "tool", "retriever", "prompt", "parser", "LLM"] {
            assert!(!counts_toward_totals(other), "{other}");
        }
    }

    #[test]
    fn nanos_read_back_exactly() {
        for nanos in [0, 7, -7, i64::MAX, i64::MIN] {
            assert_eq!(Usd::from_nanos(nanos).as_nanos(), nanos);
        }
    }

    #[test]
    fn zero_dollars_are_neither_negative_nor_signed() {
        assert!(!Usd::ZERO.is_negative());
        assert_eq!(Usd::ZERO.to_string(), "0");
        // A free run reports a cost of zero: known, not dropped as invalid.
        let outputs = json!({"usage_metadata": {"input_cost": 0}});
        assert_eq!(
            usage_from_langsmith(Some(&outputs), None).cost.prompt_cost,
            Some(Usd::ZERO)
        );
    }

    #[test]
    fn debug_shows_the_exact_amount() {
        assert_eq!(format!("{:?}", Usd::from_nanos(1_500_000_000)), "Usd(1.5)");
    }
}
