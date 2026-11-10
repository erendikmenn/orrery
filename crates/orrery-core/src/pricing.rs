//! Model prices and the costs ingest computes from them
//! (`docs/contracts/data-model.md` section 9).
//!
//! A [`ModelPrice`] is one row of the `model_prices` table: a model name
//! pattern, an optional provider, prices per million input and output
//! tokens with optional per-token-type breakdowns (`cache_read`,
//! `reasoning`, ...), the start time it applies from and a priority. Rows
//! are added, never changed, so a [`PriceBook`] built from every row
//! prices an event exactly as of its receive time, live or replayed.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, RwLock};

use regex::{Regex, RegexBuilder};
use serde_json::Value;

use crate::ids::{ModelPriceId, WorkspaceId};
use crate::run::RunFields;
use crate::time::Timestamp;
use crate::usage::{CostUsage, TokenUsage, Usd, counts_toward_totals};

/// The longest model pattern accepted.
pub const MAX_PATTERN_LEN: usize = 512;
/// The most memory one pattern may take compiled, and again for the cache
/// its matching builds: every ingest process holds every row of every
/// workspace, so a row must stay small. Literal patterns of model names
/// take a few KiB; Unicode classes take more (`^\w+-\d+$` 64 KiB); 1 MiB
/// allowed a pattern of `\w` repetitions that took 1.1 MB per row.
const PATTERN_SIZE_LIMIT: usize = 128 * 1024;
/// The largest price accepted, in USD per million tokens.
pub const MAX_USD_PER_MILLION: i128 = 1_000_000;
/// The most token types one breakdown may price.
pub const MAX_DETAIL_PRICES: usize = 32;
/// The longest token type name of a breakdown.
pub const MAX_DETAIL_NAME_LEN: usize = 64;
/// The longest provider name.
pub const MAX_PROVIDER_LEN: usize = 128;
/// Nano-dollars per dollar.
const NANOS: i128 = 1_000_000_000;

/// A price in USD per million tokens, exact to 1e-9 USD (the
/// `numeric(20, 9)` columns).
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UsdPerMillion(i128);

impl UsdPerMillion {
    /// Zero.
    pub const ZERO: Self = Self(0);

    /// A price of `nanos` billionths of a dollar per million tokens.
    pub const fn from_nanos(nanos: i128) -> Self {
        Self(nanos)
    }

    /// Billionths of a dollar per million tokens.
    pub const fn as_nanos(self) -> i128 {
        self.0
    }

    /// A price from decimal text (`"2.5"`, `"0.000000125"`): at most nine
    /// fractional digits, non-negative, at most [`MAX_USD_PER_MILLION`].
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let (whole, frac) = text.split_once('.').unwrap_or((text, ""));
        if whole.is_empty() && frac.is_empty()
            || frac.len() > 9
            || !whole.bytes().all(|b| b.is_ascii_digit())
            || !frac.bytes().all(|b| b.is_ascii_digit())
            || whole.len() > 12
        {
            return None;
        }
        let whole: i128 = if whole.is_empty() {
            0
        } else {
            whole.parse().ok()?
        };
        let frac_digits: i128 = if frac.is_empty() {
            0
        } else {
            frac.parse().ok()?
        };
        let scale = 10_i128.pow(9 - u32::try_from(frac.len()).ok()?);
        Self::checked(whole * NANOS + frac_digits * scale)
    }

    /// A price from decimal text in USD per token (`"0.00000125"` is
    /// 1.25 per million), as OpenRouter's models API gives it, rounded to
    /// 1e-9 USD per million; `None` when it is negative or not a plain
    /// decimal.
    pub fn parse_per_token(text: &str) -> Option<Self> {
        let text = text.trim();
        let (whole, frac) = text.split_once('.').unwrap_or((text, ""));
        if whole.is_empty() && frac.is_empty()
            || whole.len() > 12
            || frac.len() > 30
            || !whole.bytes().all(|b| b.is_ascii_digit())
            || !frac.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        // USD per token times 1e15 is nano-USD per million tokens: keep
        // 15 fractional digits, rounding at the 16th.
        let mut digits = frac.bytes().map(|b| i128::from(b - b'0'));
        let mut nanos: i128 = if whole.is_empty() {
            0
        } else {
            whole.parse::<i128>().ok()? * 1_000_000_000_000_000
        };
        let mut scale = 100_000_000_000_000_i128;
        for _ in 0..15 {
            nanos += digits.next().unwrap_or(0) * scale;
            scale /= 10;
        }
        if digits.next().is_some_and(|next| next >= 5) {
            nanos += 1;
        }
        Self::checked(nanos)
    }

    /// The nearest price to `dollars` per million tokens; `None` when it
    /// is negative, not finite or above [`MAX_USD_PER_MILLION`].
    pub fn from_f64(dollars: f64) -> Option<Self> {
        #[allow(clippy::cast_precision_loss)]
        let limit = MAX_USD_PER_MILLION as f64;
        if !dollars.is_finite() || !(0.0..=limit).contains(&dollars) {
            return None;
        }
        #[allow(clippy::cast_possible_truncation)]
        let nanos = (dollars * 1e9).round() as i128;
        Self::checked(nanos)
    }

    fn checked(nanos: i128) -> Option<Self> {
        (0..=MAX_USD_PER_MILLION * NANOS)
            .contains(&nanos)
            .then_some(Self(nanos))
    }

    /// The price as a float (for JSON).
    #[allow(clippy::cast_precision_loss)]
    pub fn to_f64(self) -> f64 {
        self.0 as f64 / 1e9
    }

    /// The cost of `tokens` tokens in nano-dollars, rounded to the nearest
    /// (half up).
    fn cost_nanos(self, tokens: u64) -> i128 {
        (i128::from(tokens) * self.0 + 500_000) / 1_000_000
    }
}

impl fmt::Display for UsdPerMillion {
    /// Exact decimal text with trailing zeros removed.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (whole, frac) = (self.0 / NANOS, self.0 % NANOS);
        if frac == 0 {
            write!(f, "{whole}")
        } else {
            let digits = format!("{frac:09}");
            write!(f, "{whole}.{}", digits.trim_end_matches('0'))
        }
    }
}

impl fmt::Debug for UsdPerMillion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "UsdPerMillion({self})")
    }
}

/// Where a price row came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PriceSource {
    /// Created through orrery's API (workspace rows).
    Api,
    /// The built-in defaults of a migration.
    Seed,
    /// Imported from OpenRouter's public models API.
    Openrouter,
}

impl PriceSource {
    /// The stored name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Api => "api",
            Self::Seed => "seed",
            Self::Openrouter => "openrouter",
        }
    }

    /// The source with the stored name `name`.
    pub fn parse(name: &str) -> Option<Self> {
        [Self::Api, Self::Seed, Self::Openrouter]
            .into_iter()
            .find(|source| source.as_str() == name)
    }
}

/// One price row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelPrice {
    /// The row.
    pub id: ModelPriceId,
    /// The workspace whose runs it prices; `None` for a global row.
    pub workspace_id: Option<WorkspaceId>,
    /// The provider it applies to (compared ignoring ASCII case); `None`
    /// for every provider.
    pub provider: Option<String>,
    /// A regular expression searched in the model name ([`compile_pattern`]).
    pub model_pattern: String,
    /// Price of input tokens.
    pub input: UsdPerMillion,
    /// Price of output tokens.
    pub output: UsdPerMillion,
    /// Prices of input token types (`cache_read`, `audio`, ...).
    pub input_details: BTreeMap<String, UsdPerMillion>,
    /// Prices of output token types (`reasoning`, ...).
    pub output_details: BTreeMap<String, UsdPerMillion>,
    /// The earliest run start it applies to; `None` for always.
    pub valid_from: Option<Timestamp>,
    /// Among matching rows of one scope, the highest priority wins.
    pub priority: i32,
    /// When the row was added; it prices only events received at or
    /// after this time.
    pub created_at: Timestamp,
    /// Where it came from.
    pub source: PriceSource,
}

/// A model pattern that cannot be used.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PatternError {
    /// Empty or longer than [`MAX_PATTERN_LEN`].
    #[error("the model pattern must have 1 to {MAX_PATTERN_LEN} characters")]
    Length,
    /// Not a regular expression of the supported syntax, or too large
    /// once compiled.
    #[error("the model pattern is not a valid regular expression")]
    Invalid,
}

/// Compiles a model pattern: the syntax of Rust's `regex` crate (RE2-like:
/// no look-around or backreferences, matching in linear time), searched
/// anywhere in the model name; anchor it with `^` and `$` to match whole
/// names.
pub fn compile_pattern(pattern: &str) -> Result<Regex, PatternError> {
    if pattern.is_empty() || pattern.len() > MAX_PATTERN_LEN {
        return Err(PatternError::Length);
    }
    RegexBuilder::new(pattern)
        .size_limit(PATTERN_SIZE_LIMIT)
        .dfa_size_limit(PATTERN_SIZE_LIMIT)
        .build()
        .map_err(|_| PatternError::Invalid)
}

/// A pattern that matches exactly the given model names (and nothing
/// else), for imported rows.
pub fn exact_pattern(names: &[&str]) -> String {
    let alternatives: Vec<String> = names.iter().map(|name| regex::escape(name)).collect();
    format!("^(?:{})$", alternatives.join("|"))
}

/// What an event to price is: its workspace, model, provider and times.
#[derive(Clone, Copy, Debug)]
pub struct PriceQuery<'a> {
    /// The event's workspace.
    pub workspace_id: WorkspaceId,
    /// The model name.
    pub model: &'a str,
    /// The provider, if known.
    pub provider: Option<&'a str>,
    /// The run's start time.
    pub start_time: Timestamp,
    /// When the event was received.
    pub received_at: Timestamp,
}

/// Model names longer than this are priced without the memo.
const MAX_MEMO_MODEL_LEN: usize = 256;
/// The most (workspace, provider, model) combinations memoized.
const MAX_MEMO_ENTRIES: usize = 16_384;

type MemoKey = (WorkspaceId, Option<String>, String);

/// `prices` with their compiled patterns; a row whose pattern does not
/// compile is left out.
fn compiled(prices: Vec<ModelPrice>) -> Vec<(ModelPrice, Regex)> {
    prices
        .into_iter()
        .filter_map(|price| {
            let regex = compile_pattern(&price.model_pattern).ok()?;
            Some((price, regex))
        })
        .collect()
}

/// Every price row, compiled and ordered for lookups.
pub struct PriceBook {
    /// The rows, best first within a scope: highest priority, newest
    /// `valid_from`, newest `created_at`, greatest id.
    rows: Vec<(ModelPrice, Regex)>,
    /// The ids of the rows it was built from, also of those whose
    /// pattern did not compile.
    ids: HashSet<ModelPriceId>,
    /// Positions of the global rows, in order.
    global: Vec<u32>,
    /// Positions of each workspace's rows, in order.
    by_workspace: HashMap<WorkspaceId, Vec<u32>>,
    /// The rows whose provider and pattern match a (workspace, provider,
    /// model), workspace rows first: everything about a match that does
    /// not depend on the event's times.
    memo: RwLock<HashMap<MemoKey, Arc<[u32]>>>,
}

impl fmt::Debug for PriceBook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PriceBook")
            .field("rows", &self.rows.len())
            .finish_non_exhaustive()
    }
}

impl Default for PriceBook {
    fn default() -> Self {
        Self::new(Vec::new())
    }
}

impl PriceBook {
    /// A book of `prices`. A row whose pattern does not compile (only
    /// possible for rows written around orrery's validation, or under an
    /// earlier, larger size limit) is left out.
    pub fn new(prices: Vec<ModelPrice>) -> Self {
        let ids = prices.iter().map(|price| price.id).collect();
        Self::of_rows(compiled(prices), ids)
    }

    /// This book with `prices` added, compiling only those (rows the
    /// book holds already are skipped): rows are only ever added, so a
    /// reload compiles the new ones alone.
    #[must_use]
    pub fn with(&self, prices: Vec<ModelPrice>) -> Self {
        let new: Vec<ModelPrice> = prices
            .into_iter()
            .filter(|price| !self.ids.contains(&price.id))
            .collect();
        let mut ids = self.ids.clone();
        ids.extend(new.iter().map(|price| price.id));
        // A compiled pattern is shared by its clones.
        let mut rows = self.rows.clone();
        rows.extend(compiled(new));
        Self::of_rows(rows, ids)
    }

    /// Number of rows the book was built from, also those whose pattern
    /// did not compile (which [`Self::len`] does not count).
    pub fn built_from(&self) -> usize {
        self.ids.len()
    }

    /// Whether the book holds the row `id` (also when its pattern did
    /// not compile).
    pub fn contains(&self, id: ModelPriceId) -> bool {
        self.ids.contains(&id)
    }

    fn of_rows(mut rows: Vec<(ModelPrice, Regex)>, ids: HashSet<ModelPriceId>) -> Self {
        rows.sort_by(|(a, _), (b, _)| {
            b.priority
                .cmp(&a.priority)
                .then_with(|| b.valid_from.cmp(&a.valid_from))
                .then_with(|| b.created_at.cmp(&a.created_at))
                .then_with(|| b.id.cmp(&a.id))
        });
        let mut global = Vec::new();
        let mut by_workspace: HashMap<WorkspaceId, Vec<u32>> = HashMap::new();
        for (position, (price, _)) in rows.iter().enumerate() {
            let Ok(position) = u32::try_from(position) else {
                break;
            };
            match price.workspace_id {
                None => global.push(position),
                Some(workspace) => by_workspace.entry(workspace).or_default().push(position),
            }
        }
        Self {
            rows,
            ids,
            global,
            by_workspace,
            memo: RwLock::new(HashMap::new()),
        }
    }

    /// Number of rows.
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// Whether the book has no rows.
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// The positions of the rows matching the provider and model of
    /// `query`, workspace rows first.
    fn candidates(&self, query: &PriceQuery<'_>) -> Arc<[u32]> {
        let provider = query.provider.map(str::to_ascii_lowercase);
        let memoize = query.model.len() <= MAX_MEMO_MODEL_LEN
            && provider
                .as_ref()
                .is_none_or(|p| p.len() <= MAX_PROVIDER_LEN);
        let key = (query.workspace_id, provider, query.model.to_owned());
        if memoize
            && let Ok(memo) = self.memo.read()
            && let Some(found) = memo.get(&key)
        {
            return Arc::clone(found);
        }
        let matches =
            |position: &u32| {
                self.rows
                    .get(*position as usize)
                    .is_some_and(|(price, regex)| {
                        price.provider.as_ref().is_none_or(|p| {
                            key.1.as_deref().is_some_and(|q| p.eq_ignore_ascii_case(q))
                        }) && regex.is_match(query.model)
                    })
            };
        let found: Arc<[u32]> = self
            .by_workspace
            .get(&query.workspace_id)
            .into_iter()
            .flatten()
            .chain(self.global.iter())
            .filter(|position| matches(position))
            .copied()
            .collect();
        if memoize && let Ok(mut memo) = self.memo.write() {
            if memo.len() >= MAX_MEMO_ENTRIES {
                memo.clear();
            }
            memo.insert(key, Arc::clone(&found));
        }
        found
    }

    /// The row that prices `query` (`docs/contracts/data-model.md`
    /// section 9): among the rows created at or before the event's receive
    /// time, valid from at or before the run's start, whose provider and
    /// pattern match, a workspace row before any global row, then the
    /// highest priority, the newest `valid_from`, the newest `created_at`.
    pub fn find(&self, query: &PriceQuery<'_>) -> Option<&ModelPrice> {
        self.candidates(query)
            .iter()
            .filter_map(|position| self.rows.get(*position as usize))
            .map(|(price, _)| price)
            .find(|price| {
                price.created_at <= query.received_at
                    && price.valid_from.is_none_or(|from| from <= query.start_time)
            })
    }

    /// Computes the costs of an event that reports none: an event of an
    /// `llm` or `embedding` run with a model and token counts, for which a
    /// row is found. Returns whether it set them.
    pub fn price_fields(
        &self,
        fields: &mut RunFields,
        workspace_id: WorkspaceId,
        start_time: Timestamp,
        received_at: Timestamp,
    ) -> bool {
        self.price_fields_with_count_policy(
            fields,
            workspace_id,
            start_time,
            received_at,
            crate::usage::CountPolicy::Exact,
        )
    }

    /// Price fields with the detail-count conversion recorded by ingest.
    pub fn price_fields_with_count_policy(
        &self,
        fields: &mut RunFields,
        workspace_id: WorkspaceId,
        start_time: Timestamp,
        received_at: Timestamp,
        policy: crate::usage::CountPolicy,
    ) -> bool {
        let priceable = fields
            .run_type
            .as_ref()
            .is_some_and(|t| counts_toward_totals(t.as_str()))
            && fields.cost.is_empty()
            && (fields.tokens.prompt_tokens.is_some() || fields.tokens.completion_tokens.is_some());
        let Some(model) = fields.model.as_deref().filter(|_| priceable) else {
            return false;
        };
        let query = PriceQuery {
            workspace_id,
            model,
            provider: fields.provider.as_deref(),
            start_time,
            received_at,
        };
        let Some(price) = self.find(&query) else {
            return false;
        };
        let details = if price.input_details.is_empty() && price.output_details.is_empty() {
            None
        } else {
            fields
                .usage_details
                .as_deref()
                .and_then(|text| serde_json::from_str::<Value>(text).ok())
        };
        let cost = cost_with_count_policy(price, &fields.tokens, details.as_ref(), policy);
        let priced = !cost.is_empty();
        if priced {
            fields.cost = cost;
        }
        priced
    }
}

/// The costs of `tokens` at `price` (LangSmith's greedy rule): each token
/// type of a breakdown that `details` counts (`input_token_details`,
/// `output_token_details`) at its own price, the remaining tokens at the
/// base price. A part is set when its token count is known; the total is
/// the sum of the parts set.
pub fn cost(price: &ModelPrice, tokens: &TokenUsage, details: Option<&Value>) -> CostUsage {
    cost_with_count_policy(price, tokens, details, crate::usage::CountPolicy::Exact)
}

/// Price usage with the recorded conversion for priced detail counts.
pub fn cost_with_count_policy(
    price: &ModelPrice,
    tokens: &TokenUsage,
    details: Option<&Value>,
    policy: crate::usage::CountPolicy,
) -> CostUsage {
    let part = |count: Option<u64>,
                base: UsdPerMillion,
                breakdown: &BTreeMap<String, UsdPerMillion>,
                group: &str|
     -> Option<i128> {
        let count = count?;
        let counted = details.and_then(|d| d.get(group));
        let mut remaining = count;
        let mut nanos = 0_i128;
        for (token_type, type_price) in breakdown {
            let typed = counted
                .and_then(|c| c.get(token_type))
                .and_then(|v| policy.langsmith(Some(v)))
                .unwrap_or(0)
                .min(remaining);
            remaining -= typed;
            nanos += type_price.cost_nanos(typed);
        }
        Some(nanos + base.cost_nanos(remaining))
    };
    let prompt = part(
        tokens.prompt_tokens,
        price.input,
        &price.input_details,
        "input_token_details",
    );
    let completion = part(
        tokens.completion_tokens,
        price.output,
        &price.output_details,
        "output_token_details",
    );
    let usd = |nanos: i128| Usd::from_nanos(i64::try_from(nanos).unwrap_or(i64::MAX));
    let total = match (prompt, completion) {
        (None, None) => None,
        (a, b) => Some(a.unwrap_or(0) + b.unwrap_or(0)),
    };
    CostUsage {
        prompt_cost: prompt.map(usd),
        completion_cost: completion.map(usd),
        total_cost: total.map(usd),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::run::RunType;

    fn t(micros: i64) -> Timestamp {
        Timestamp::from_micros(micros)
    }

    fn price(pattern: &str) -> ModelPrice {
        ModelPrice {
            id: ModelPriceId::new_v7(),
            workspace_id: None,
            provider: None,
            model_pattern: pattern.to_owned(),
            input: UsdPerMillion::parse("2").unwrap(),
            output: UsdPerMillion::parse("3").unwrap(),
            input_details: BTreeMap::new(),
            output_details: BTreeMap::new(),
            valid_from: None,
            priority: 0,
            created_at: t(0),
            source: PriceSource::Seed,
        }
    }

    fn query(workspace: WorkspaceId, model: &str) -> PriceQuery<'_> {
        PriceQuery {
            workspace_id: workspace,
            model,
            provider: Some("OpenAI"),
            start_time: t(1_000),
            received_at: t(2_000),
        }
    }

    #[test]
    fn prices_parse_and_print_exactly() {
        for (text, nanos, shown) in [
            ("2.5", 2_500_000_000, "2.5"),
            ("0.000000125", 125, "0.000000125"),
            ("15", 15_000_000_000, "15"),
            (".5", 500_000_000, "0.5"),
            ("1000000", 1_000_000_000_000_000, "1000000"),
        ] {
            let price = UsdPerMillion::parse(text).unwrap();
            assert_eq!(price.as_nanos(), nanos, "{text}");
            assert_eq!(price.to_string(), shown);
        }
        for bad in [
            "",
            ".",
            "-1",
            "1e3",
            "0.0000000001",
            "1000000.1",
            "x",
            "1.2.3",
        ] {
            assert_eq!(UsdPerMillion::parse(bad), None, "{bad}");
        }
        assert_eq!(
            UsdPerMillion::from_f64(0.1),
            Some(UsdPerMillion::from_nanos(100_000_000))
        );
        assert_eq!(UsdPerMillion::from_f64(-0.1), None);
        assert_eq!(UsdPerMillion::from_f64(f64::NAN), None);
        assert_eq!(UsdPerMillion::from_f64(2e6), None);
    }

    #[test]
    fn per_token_prices_and_exact_patterns() {
        for (text, nanos) in [
            ("0.000001", 1_000_000_000),
            ("0.00000125", 1_250_000_000),
            ("0.0000000825", 82_500_000),
            ("0", 0),
            ("0.0000000416666666666667", 41_666_667),
            ("1", 1_000_000_000_000_000),
        ] {
            assert_eq!(
                UsdPerMillion::parse_per_token(text),
                Some(UsdPerMillion::from_nanos(nanos)),
                "{text}"
            );
        }
        for bad in ["-1", "", "1e-6", "abc", "2"] {
            assert_eq!(UsdPerMillion::parse_per_token(bad), None, "{bad}");
        }
        let pattern = exact_pattern(&["anthropic/claude-haiku-5.5", "a+b"]);
        assert_eq!(pattern, r"^(?:anthropic/claude\-haiku\-5\.5|a\+b)$");
        let regex = compile_pattern(&pattern).unwrap();
        assert!(regex.is_match("anthropic/claude-haiku-5.5"));
        assert!(regex.is_match("a+b"));
        assert!(!regex.is_match("anthropic/claude-haiku-5x5"));
        assert!(!regex.is_match("xanthropic/claude-haiku-5.5"));
    }

    #[test]
    fn patterns_are_bounded_regular_expressions() {
        let error = |pattern: &str| compile_pattern(pattern).err();
        assert!(compile_pattern("^gpt-4o(-mini)?$").is_ok());
        assert_eq!(error(""), Some(PatternError::Length));
        assert_eq!(
            error(&"a".repeat(MAX_PATTERN_LEN + 1)),
            Some(PatternError::Length)
        );
        assert_eq!(error("(unclosed"), Some(PatternError::Invalid));
        // Look-around is not supported; a huge repetition is too large.
        assert_eq!(error("a(?=b)"), Some(PatternError::Invalid));
        assert_eq!(error("(\\w{1000}){1000}"), Some(PatternError::Invalid));
        // Patterns of model names stay far below the size limit; a
        // repetition of Unicode classes does not.
        for pattern in [r"^\w+-\d+(-\d{4}-\d{2}-\d{2})?$", "(?i)^claude-.*sonnet"] {
            assert!(compile_pattern(pattern).is_ok(), "{pattern}");
        }
        assert_eq!(error(r"(\w+){20}yzN"), Some(PatternError::Invalid));
    }

    #[test]
    fn books_grow_by_compiling_only_new_rows() {
        let workspace = WorkspaceId::new_v7();
        let first = price("^gpt-4o$");
        let mut second = price("^gpt-4o$");
        second.priority = 5;
        second.input = UsdPerMillion::parse("9").unwrap();
        let book = PriceBook::new(vec![first.clone()]);
        let grown = book.with(vec![first.clone(), second.clone()]);
        assert_eq!((book.len(), grown.len(), grown.built_from()), (1, 2, 2));
        let broken = grown.with(vec![price("(unclosed")]);
        assert_eq!((broken.len(), broken.built_from()), (2, 3));
        assert!(grown.contains(first.id) && grown.contains(second.id));
        let query = PriceQuery {
            workspace_id: workspace,
            model: "gpt-4o",
            provider: None,
            start_time: Timestamp::now(),
            received_at: Timestamp::now(),
        };
        let whole = PriceBook::new(vec![second.clone(), first]);
        assert_eq!(grown.find(&query), whole.find(&query));
        assert_eq!(grown.find(&query).map(|p| p.id), Some(second.id));
    }

    #[test]
    fn workspace_rows_win_then_priority_then_validity() {
        let workspace = WorkspaceId::new_v7();
        let other = WorkspaceId::new_v7();
        let mut generic = price("^gpt");
        generic.input = UsdPerMillion::parse("1").unwrap();
        let mut specific = price("^gpt-4o-mini$");
        specific.priority = 10;
        let mut newer = price("^gpt-4o-mini$");
        newer.priority = 10;
        newer.valid_from = Some(t(500));
        let mut future = price("^gpt-4o-mini$");
        future.priority = 10;
        future.valid_from = Some(t(1_500));
        let mut mine = price("mini");
        mine.workspace_id = Some(workspace);
        mine.priority = -5;
        let mut not_yet = price("mini");
        not_yet.workspace_id = Some(workspace);
        not_yet.priority = 100;
        not_yet.created_at = t(3_000);
        let mut theirs = price("mini");
        theirs.workspace_id = Some(other);
        theirs.priority = 1_000;
        let book = PriceBook::new(vec![
            generic.clone(),
            specific.clone(),
            newer.clone(),
            future,
            mine.clone(),
            not_yet,
            theirs,
        ]);
        // The workspace's own row, even at a lower priority; the row
        // created after the event was received does not count.
        assert_eq!(book.find(&query(workspace, "gpt-4o-mini")), Some(&mine));
        // Elsewhere: the highest priority, then the newest valid_from that
        // has started.
        let elsewhere = WorkspaceId::new_v7();
        assert_eq!(book.find(&query(elsewhere, "gpt-4o-mini")), Some(&newer));
        assert_eq!(book.find(&query(elsewhere, "gpt-4o")), Some(&generic));
        assert_eq!(book.find(&query(elsewhere, "claude")), None);
        // The memo answers the same.
        assert_eq!(book.find(&query(elsewhere, "gpt-4o-mini")), Some(&newer));
    }

    #[test]
    fn a_provider_restricts_its_row() {
        let workspace = WorkspaceId::new_v7();
        let mut anthropic = price("model");
        anthropic.provider = Some("anthropic".to_owned());
        anthropic.priority = 1;
        let any = price("model");
        let book = PriceBook::new(vec![anthropic.clone(), any.clone()]);
        let mut q = query(workspace, "model");
        assert_eq!(book.find(&q), Some(&any));
        q.provider = Some("ANTHROPIC");
        assert_eq!(book.find(&q), Some(&anthropic));
        q.provider = None;
        assert_eq!(book.find(&q), Some(&any));
    }

    #[test]
    fn costs_follow_the_greedy_breakdown() {
        // LangSmith's documented example: $2/M input with $1/M cache
        // reads, $3/M output; 20 input tokens of which 5 cache reads, 10
        // output tokens.
        let mut p = price("m");
        p.input_details
            .insert("cache_read".to_owned(), UsdPerMillion::parse("1").unwrap());
        let tokens = TokenUsage {
            prompt_tokens: Some(20),
            completion_tokens: Some(10),
            total_tokens: Some(30),
        };
        let details = json!({"input_token_details": {"cache_read": 5}});
        let c = cost(&p, &tokens, Some(&details));
        assert_eq!(c.prompt_cost, Some(Usd::from_nanos(35_000)));
        assert_eq!(c.completion_cost, Some(Usd::from_nanos(30_000)));
        assert_eq!(c.total_cost, Some(Usd::from_nanos(65_000)));
        // Without details every input token is at the base price.
        let c = cost(&p, &tokens, None);
        assert_eq!(c.prompt_cost, Some(Usd::from_nanos(40_000)));
        // A detail count above the total is capped at it.
        let details = json!({"input_token_details": {"cache_read": 500}});
        assert_eq!(
            cost(&p, &tokens, Some(&details)).prompt_cost,
            Some(Usd::from_nanos(20_000))
        );
        // Only the parts whose counts are known.
        let only_total = TokenUsage {
            total_tokens: Some(30),
            ..TokenUsage::default()
        };
        assert!(cost(&p, &only_total, None).is_empty());
        let prompt_only = TokenUsage {
            prompt_tokens: Some(1_000_000),
            ..TokenUsage::default()
        };
        let c = cost(&p, &prompt_only, None);
        assert_eq!(c.completion_cost, None);
        assert_eq!(c.total_cost, Some(Usd::from_nanos(2_000_000_000)));
        // Sub-nano amounts round to the nearest nano-dollar.
        let mut cheap = price("m");
        cheap.input = UsdPerMillion::from_nanos(1);
        let one = TokenUsage {
            prompt_tokens: Some(499_999),
            ..TokenUsage::default()
        };
        assert_eq!(cost(&cheap, &one, None).prompt_cost, Some(Usd::ZERO));
        let half = TokenUsage {
            prompt_tokens: Some(500_000),
            ..TokenUsage::default()
        };
        assert_eq!(
            cost(&cheap, &half, None).prompt_cost,
            Some(Usd::from_nanos(1))
        );
    }

    #[test]
    fn overlapping_details_use_key_order_even_when_the_first_price_is_zero() {
        let mut p = price("m");
        p.input_details.insert("a".into(), UsdPerMillion::ZERO);
        p.input_details
            .insert("z".into(), UsdPerMillion::parse("1").unwrap());
        let tokens = TokenUsage {
            prompt_tokens: Some(3),
            ..TokenUsage::default()
        };
        for text in [
            r#"{"input_token_details":{"z":3,"a":2}}"#,
            r#"{"input_token_details":{"a":2,"z":3}}"#,
        ] {
            let details = crate::json::parse(text).unwrap();
            assert_eq!(
                cost(&p, &tokens, Some(&details)).prompt_cost,
                Some(Usd::from_nanos(1_000))
            );
        }
    }

    #[test]
    fn half_nano_details_and_residual_round_separately_before_summing() {
        let mut p = price("m");
        p.input = UsdPerMillion::from_nanos(1);
        p.input_details
            .insert("detail".into(), UsdPerMillion::from_nanos(1));
        let tokens = TokenUsage {
            prompt_tokens: Some(1_000_000),
            ..TokenUsage::default()
        };
        let details = json!({"input_token_details":{"detail":500_000}});
        let c = cost(&p, &tokens, Some(&details));
        assert_eq!(c.prompt_cost, Some(Usd::from_nanos(2)));
        assert_eq!(c.total_cost, Some(Usd::from_nanos(2)));
        assert_eq!(
            cost(&p, &tokens, None).prompt_cost,
            Some(Usd::from_nanos(1))
        );
    }

    #[test]
    fn integral_detail_counts_follow_the_recorded_mapping_policy() {
        let mut p = price("m");
        p.input_details.insert("cache".into(), UsdPerMillion::ZERO);
        let tokens = TokenUsage {
            prompt_tokens: Some(3),
            ..TokenUsage::default()
        };
        let details = crate::json::parse(r#"{"input_token_details":{"cache":3.0}}"#).unwrap();
        assert_eq!(
            cost(&p, &tokens, Some(&details)).prompt_cost,
            Some(Usd::ZERO)
        );
        assert_eq!(
            cost_with_count_policy(
                &p,
                &tokens,
                Some(&details),
                crate::usage::CountPolicy::Legacy
            )
            .prompt_cost,
            Some(Usd::from_nanos(6_000))
        );
    }

    #[test]
    fn only_model_runs_without_reported_costs_are_priced() {
        let workspace = WorkspaceId::new_v7();
        let book = PriceBook::new(vec![price("^m$")]);
        let fields = || RunFields {
            run_type: Some(RunType::from("llm")),
            model: Some("m".to_owned()),
            tokens: TokenUsage {
                prompt_tokens: Some(1_000),
                completion_tokens: Some(1_000),
                total_tokens: Some(2_000),
            },
            ..RunFields::default()
        };
        let mut priced = fields();
        assert!(book.price_fields(&mut priced, workspace, t(1), t(2)));
        assert_eq!(priced.cost.total_cost, Some(Usd::from_nanos(5_000_000)));

        let mut reported = fields();
        reported.cost.total_cost = Some(Usd::from_nanos(7));
        assert!(!book.price_fields(&mut reported, workspace, t(1), t(2)));
        assert_eq!(reported.cost.total_cost, Some(Usd::from_nanos(7)));
        assert_eq!(reported.cost.prompt_cost, None);

        for unpriceable in [
            RunFields {
                run_type: Some(RunType::from("chain")),
                ..fields()
            },
            RunFields {
                run_type: None,
                ..fields()
            },
            RunFields {
                model: None,
                ..fields()
            },
            RunFields {
                model: Some("other".to_owned()),
                ..fields()
            },
            RunFields {
                tokens: TokenUsage::default(),
                ..fields()
            },
        ] {
            let mut unpriceable = unpriceable;
            assert!(!book.price_fields(&mut unpriceable, workspace, t(1), t(2)));
            assert!(unpriceable.cost.is_empty());
        }
        let mut embedding = RunFields {
            run_type: Some(RunType::from("embedding")),
            ..fields()
        };
        assert!(book.price_fields(&mut embedding, workspace, t(1), t(2)));
    }

    #[test]
    fn decimal_prices_refuse_what_integer_parsing_would_take() {
        // `i128::from_str` takes a sign, so the digit checks must refuse it
        // on each side of the point.
        for bad in ["+1", "1.+5", "0.-5", "1.5x"] {
            assert_eq!(UsdPerMillion::parse(bad), None, "{bad}");
        }
        // The whole part may be 12 digits long and no longer, whatever its
        // value. 36 digits fit an i128 but not once scaled to nano-dollars.
        assert_eq!(
            UsdPerMillion::parse("000000000001"),
            Some(UsdPerMillion::from_nanos(NANOS))
        );
        assert_eq!(UsdPerMillion::parse("0000000000001"), None);
        assert_eq!(UsdPerMillion::parse(&"1".repeat(36)), None);
    }

    #[test]
    fn per_token_prices_hold_their_length_and_digit_limits() {
        let dollar_per_token = UsdPerMillion::from_nanos(MAX_USD_PER_MILLION * NANOS);
        assert_eq!(
            UsdPerMillion::parse_per_token("000000000001"),
            Some(dollar_per_token)
        );
        assert_eq!(UsdPerMillion::parse_per_token("0000000000001"), None);
        // Scaled by 1e15, 36 digits would overflow.
        assert_eq!(UsdPerMillion::parse_per_token(&"1".repeat(36)), None);
        // At most 30 fractional digits, far past the 16 that count.
        let zeros = |n: usize| format!("0.{}", "0".repeat(n));
        assert_eq!(
            UsdPerMillion::parse_per_token(&zeros(30)),
            Some(UsdPerMillion::ZERO)
        );
        assert_eq!(UsdPerMillion::parse_per_token(&zeros(31)), None);
        for bad in ["+1", "0.000000000x", "0.-"] {
            assert_eq!(UsdPerMillion::parse_per_token(bad), None, "{bad}");
        }
    }

    #[test]
    fn float_prices_refuse_a_negative_that_rounds_to_zero() {
        assert_eq!(UsdPerMillion::from_f64(-1e-10), None);
    }

    #[test]
    fn prices_read_back_as_dollars_for_json() {
        let dollars = UsdPerMillion::parse("2.5").unwrap().to_f64();
        assert!((dollars - 2.5).abs() < 1e-12, "{dollars}");
        let dollars = UsdPerMillion::from_nanos(1).to_f64();
        assert!((dollars - 1e-9).abs() < 1e-15, "{dollars}");
    }

    #[test]
    fn debug_forms_name_the_price_and_the_row_count() {
        assert_eq!(
            format!("{:?}", UsdPerMillion::parse("2.5").unwrap()),
            "UsdPerMillion(2.5)"
        );
        assert_eq!(
            format!("{:?}", PriceBook::new(vec![price("^m$")])),
            "PriceBook { rows: 1, .. }"
        );
    }

    #[test]
    fn price_sources_keep_their_stored_names() {
        for (source, name) in [
            (PriceSource::Api, "api"),
            (PriceSource::Seed, "seed"),
            (PriceSource::Openrouter, "openrouter"),
        ] {
            assert_eq!(source.as_str(), name);
            assert_eq!(PriceSource::parse(name), Some(source));
        }
        assert_eq!(PriceSource::parse("other"), None);
        assert_eq!(PriceSource::parse(""), None);
    }

    #[test]
    fn a_pattern_of_the_longest_length_compiles() {
        assert!(compile_pattern(&"a".repeat(MAX_PATTERN_LEN)).is_ok());
    }

    #[test]
    fn a_book_knows_its_rows() {
        assert!(PriceBook::default().is_empty());
        let row = price("^m$");
        let book = PriceBook::new(vec![row.clone()]);
        assert!(!book.is_empty());
        assert!(book.contains(row.id));
        assert!(!book.contains(ModelPriceId::new_v7()));
    }

    #[test]
    fn one_known_count_is_enough_to_price_a_run() {
        let workspace = WorkspaceId::new_v7();
        let book = PriceBook::new(vec![price("^m$")]);
        for (tokens, nanos) in [
            (
                TokenUsage {
                    prompt_tokens: Some(1_000),
                    ..TokenUsage::default()
                },
                2_000_000,
            ),
            (
                TokenUsage {
                    completion_tokens: Some(1_000),
                    ..TokenUsage::default()
                },
                3_000_000,
            ),
        ] {
            let mut fields = RunFields {
                run_type: Some(RunType::from("llm")),
                model: Some("m".to_owned()),
                tokens,
                ..RunFields::default()
            };
            assert!(book.price_fields(&mut fields, workspace, t(1), t(2)));
            assert_eq!(fields.cost.total_cost, Some(Usd::from_nanos(nanos)));
        }
    }

    #[test]
    fn a_breakdown_on_one_side_reads_the_usage_details() {
        let workspace = WorkspaceId::new_v7();
        let free = |row: &mut BTreeMap<String, UsdPerMillion>, name: &str| {
            row.insert(name.to_owned(), UsdPerMillion::ZERO);
        };
        let mut input_only = price("^m$");
        free(&mut input_only.input_details, "cache_read");
        let mut output_only = price("^m$");
        free(&mut output_only.output_details, "reasoning");
        for (row, prompt, completion) in
            [(input_only, 8_000, 30_000), (output_only, 20_000, 24_000)]
        {
            let mut fields = RunFields {
                run_type: Some(RunType::from("llm")),
                model: Some("m".to_owned()),
                tokens: TokenUsage {
                    prompt_tokens: Some(10),
                    completion_tokens: Some(10),
                    total_tokens: Some(20),
                },
                usage_details: Some(
                    json!({
                        "input_token_details": {"cache_read": 6},
                        "output_token_details": {"reasoning": 2},
                    })
                    .to_string(),
                ),
                ..RunFields::default()
            };
            let book = PriceBook::new(vec![row]);
            assert!(book.price_fields(&mut fields, workspace, t(1), t(2)));
            assert_eq!(fields.cost.prompt_cost, Some(Usd::from_nanos(prompt)));
            assert_eq!(
                fields.cost.completion_cost,
                Some(Usd::from_nanos(completion))
            );
        }
    }

    fn memoized(book: &PriceBook) -> usize {
        book.memo.read().unwrap().len()
    }

    #[test]
    fn only_bounded_names_enter_the_memo() {
        let workspace = WorkspaceId::new_v7();
        let book = PriceBook::new(vec![price("m")]);
        let longest_model = "m".repeat(MAX_MEMO_MODEL_LEN);
        let long_model = "m".repeat(MAX_MEMO_MODEL_LEN + 1);
        let longest_provider = "p".repeat(MAX_PROVIDER_LEN);
        let long_provider = "p".repeat(MAX_PROVIDER_LEN + 1);

        // Past either limit the row is found without taking a memo entry.
        let mut q = query(workspace, &long_model);
        assert!(book.find(&q).is_some());
        assert_eq!(memoized(&book), 0);
        q.model = "m";
        q.provider = Some(&long_provider);
        assert!(book.find(&q).is_some());
        assert_eq!(memoized(&book), 0);

        // At the limits it takes one, as a provider and model of usual size do.
        q.provider = Some(&longest_provider);
        assert!(book.find(&q).is_some());
        assert_eq!(memoized(&book), 1);
        q.model = &longest_model;
        q.provider = None;
        assert!(book.find(&q).is_some());
        assert_eq!(memoized(&book), 2);
        assert!(book.find(&query(workspace, "m")).is_some());
        assert_eq!(memoized(&book), 3);
    }

    #[test]
    fn a_full_memo_starts_again() {
        let workspace = WorkspaceId::new_v7();
        let book = PriceBook::new(vec![price("m")]);
        let found: Arc<[u32]> = Arc::from(vec![0]);
        {
            let mut memo = book.memo.write().unwrap();
            for n in 0..MAX_MEMO_ENTRIES - 1 {
                memo.insert((workspace, None, n.to_string()), Arc::clone(&found));
            }
        }
        assert!(book.find(&query(workspace, "m1")).is_some());
        assert_eq!(memoized(&book), MAX_MEMO_ENTRIES);
        assert!(book.find(&query(workspace, "m2")).is_some());
        assert_eq!(memoized(&book), 1);
    }
}
