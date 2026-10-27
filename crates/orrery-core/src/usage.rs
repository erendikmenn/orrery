//! Token usage and cost (`docs/contracts/data-model.md` section 9).
//!
//! Costs are USD in fixed point with nine decimal places, the ClickHouse
//! `Decimal(18, 9)` columns, so sums are exact. Token and cost totals of
//! traces, threads, projects, experiments and stats count only model runs
//! (`llm` and `embedding`): parent runs often repeat their child's usage.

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

/// A token count: a non-negative JSON integer.
fn count(value: Option<&Value>) -> Option<u64> {
    value.and_then(Value::as_u64)
}

/// A cost: a non-negative, finite JSON number.
fn cost(value: Option<&Value>) -> Option<Usd> {
    value
        .and_then(Value::as_f64)
        .and_then(Usd::from_dollars)
        .filter(|usd| !usd.is_negative())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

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

    #[test]
    fn only_model_runs_count_toward_totals() {
        assert!(counts_toward_totals("llm"));
        assert!(counts_toward_totals("embedding"));
        for other in ["chain", "tool", "retriever", "prompt", "parser", "LLM"] {
            assert!(!counts_toward_totals(other), "{other}");
        }
    }
}
