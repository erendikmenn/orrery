//! The run filter AST (`api/openapi.yaml`, `RunFilter`).
//!
//! The orrery API's runs query, evaluator rules and the LangSmith
//! comparator DSL all produce this tree. It deserializes from the `OpenAPI`
//! JSON shape and is validated and typed while it does: a comparison's value
//! must have its field's type, so an engine never sees an ill-typed filter.
//! [`RunFilter::check_limits`] bounds the size of a tree before an engine
//! runs it.

use std::fmt;

use serde::de::{IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::ValidationError;
use crate::run::RunStatus;
use crate::time::Timestamp;

/// The deepest filter tree accepted.
pub const MAX_FILTER_DEPTH: usize = 32;
/// The most nodes a filter tree may have.
pub const MAX_FILTER_NODES: usize = 512;
/// The most values of one `in` node.
pub const MAX_IN_VALUES: usize = 1_000;
/// The longest string in a filter (values, tags, keys, search text).
pub const MAX_FILTER_STRING_LEN: usize = 4_096;

/// A run field usable in filters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunField {
    /// Run id.
    Id,
    /// Display name.
    Name,
    /// Run type.
    RunType,
    /// Derived status.
    Status,
    /// Identity start time.
    StartTime,
    /// End time.
    EndTime,
    /// Milliseconds from start to end.
    LatencyMs,
    /// Time of the first token.
    FirstTokenTime,
    /// Prompt tokens.
    PromptTokens,
    /// Completion tokens.
    CompletionTokens,
    /// Total tokens.
    TotalTokens,
    /// Prompt cost (USD).
    PromptCost,
    /// Completion cost (USD).
    CompletionCost,
    /// Total cost (USD).
    TotalCost,
    /// Model name.
    Model,
    /// Model provider.
    Provider,
    /// Thread id.
    ThreadId,
    /// Dataset example of an experiment run.
    ReferenceExampleId,
    /// Trace id.
    TraceId,
    /// Parent run id.
    ParentRunId,
    /// Error text (its list preview).
    Error,
    /// Whether the run has no parent.
    IsRoot,
}

/// The type of a [`RunField`]'s values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FieldKind {
    /// A string.
    Text,
    /// A UUID.
    Id,
    /// A timestamp (RFC 3339 string in JSON).
    Time,
    /// A number.
    Number,
    /// A boolean.
    Bool,
    /// A run status name.
    Status,
}

impl FieldKind {
    /// What a field of this kind takes, for the message that refuses a value.
    const fn expected(self) -> &'static str {
        match self {
            Self::Text => "a string",
            Self::Id => "a UUID",
            Self::Time => "an RFC 3339 timestamp",
            Self::Number => "a number",
            Self::Bool => "a boolean",
            Self::Status => "a status name",
        }
    }
}

impl RunField {
    /// Whether the field is a token count or a cost, which run reads roll
    /// up over the run's subtree (`docs/contracts/langsmith-compat.md`
    /// section 9.1).
    pub const fn is_usage(self) -> bool {
        matches!(
            self,
            Self::PromptTokens
                | Self::CompletionTokens
                | Self::TotalTokens
                | Self::PromptCost
                | Self::CompletionCost
                | Self::TotalCost
        )
    }

    /// Every field.
    pub const ALL: [Self; 22] = [
        Self::Id,
        Self::Name,
        Self::RunType,
        Self::Status,
        Self::StartTime,
        Self::EndTime,
        Self::LatencyMs,
        Self::FirstTokenTime,
        Self::PromptTokens,
        Self::CompletionTokens,
        Self::TotalTokens,
        Self::PromptCost,
        Self::CompletionCost,
        Self::TotalCost,
        Self::Model,
        Self::Provider,
        Self::ThreadId,
        Self::ReferenceExampleId,
        Self::TraceId,
        Self::ParentRunId,
        Self::Error,
        Self::IsRoot,
    ];

    /// The field name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Id => "id",
            Self::Name => "name",
            Self::RunType => "run_type",
            Self::Status => "status",
            Self::StartTime => "start_time",
            Self::EndTime => "end_time",
            Self::LatencyMs => "latency_ms",
            Self::FirstTokenTime => "first_token_time",
            Self::PromptTokens => "prompt_tokens",
            Self::CompletionTokens => "completion_tokens",
            Self::TotalTokens => "total_tokens",
            Self::PromptCost => "prompt_cost",
            Self::CompletionCost => "completion_cost",
            Self::TotalCost => "total_cost",
            Self::Model => "model",
            Self::Provider => "provider",
            Self::ThreadId => "thread_id",
            Self::ReferenceExampleId => "reference_example_id",
            Self::TraceId => "trace_id",
            Self::ParentRunId => "parent_run_id",
            Self::Error => "error",
            Self::IsRoot => "is_root",
        }
    }

    /// The type of the field's values.
    pub const fn kind(self) -> FieldKind {
        match self {
            Self::Name
            | Self::RunType
            | Self::Model
            | Self::Provider
            | Self::ThreadId
            | Self::Error => FieldKind::Text,
            Self::Status => FieldKind::Status,
            Self::StartTime | Self::EndTime | Self::FirstTokenTime => FieldKind::Time,
            Self::LatencyMs
            | Self::PromptTokens
            | Self::CompletionTokens
            | Self::TotalTokens
            | Self::PromptCost
            | Self::CompletionCost
            | Self::TotalCost => FieldKind::Number,
            Self::Id | Self::ReferenceExampleId | Self::TraceId | Self::ParentRunId => {
                FieldKind::Id
            }
            Self::IsRoot => FieldKind::Bool,
        }
    }

    /// Whether the field is never null in a run (`id`, `status`,
    /// `start_time`, `trace_id`, `is_root`).
    pub const fn is_always_set(self) -> bool {
        matches!(
            self,
            Self::Id | Self::Status | Self::StartTime | Self::TraceId | Self::IsRoot
        )
    }
}

impl fmt::Display for RunField {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A comparison operator.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompareOp {
    /// Equal.
    Eq,
    /// Not equal.
    Neq,
    /// Greater than.
    Gt,
    /// Greater than or equal.
    Gte,
    /// Less than.
    Lt,
    /// Less than or equal.
    Lte,
}

impl CompareOp {
    /// Whether the operator orders values (`gt`, `gte`, `lt`, `lte`).
    pub const fn is_ordering(self) -> bool {
        matches!(self, Self::Gt | Self::Gte | Self::Lt | Self::Lte)
    }

    /// Whether `left op right` holds for ordered values.
    pub fn holds<T: PartialOrd>(self, left: &T, right: &T) -> bool {
        match self {
            Self::Eq => left == right,
            Self::Neq => left != right,
            Self::Gt => left > right,
            Self::Gte => left >= right,
            Self::Lt => left < right,
            Self::Lte => left <= right,
        }
    }
}

/// A JSON scalar as it appears in a filter.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum ScalarValue {
    /// `null`.
    Null,
    /// A boolean.
    Bool(bool),
    /// A number.
    Number(f64),
    /// A string.
    String(String),
}

impl<'de> Deserialize<'de> for ScalarValue {
    fn deserialize<D: serde::Deserializer<'de>>(decoder: D) -> Result<Self, D::Error> {
        match serde_json::Value::deserialize(decoder)? {
            serde_json::Value::Null => Ok(Self::Null),
            serde_json::Value::Bool(value) => Ok(Self::Bool(value)),
            serde_json::Value::String(value) => Ok(Self::String(value)),
            serde_json::Value::Number(value) => value
                .as_f64()
                .filter(|n| n.is_finite())
                .map(Self::Number)
                .ok_or_else(|| serde::de::Error::custom("number must be finite")),
            _ => Err(serde::de::Error::custom("must be a JSON scalar")),
        }
    }
}

/// A filter value checked against its field's type.
#[derive(Clone, Debug, PartialEq)]
pub enum FilterValue {
    /// For [`FieldKind::Text`] fields.
    Text(String),
    /// For [`FieldKind::Id`] fields.
    Id(Uuid),
    /// For [`FieldKind::Time`] fields.
    Time(Timestamp),
    /// For [`FieldKind::Number`] fields (finite).
    Number(f64),
    /// For [`FieldKind::Bool`] fields.
    Bool(bool),
    /// For [`FieldKind::Status`] fields.
    Status(RunStatus),
}

impl FilterValue {
    /// Types a JSON scalar for `field`; `null` is not a value here.
    pub fn typed(field: RunField, value: &ScalarValue) -> Result<Self, ValidationError> {
        let mismatch =
            |expected: &str| ValidationError::new("value", format!("{field} takes {expected}"));
        let wrong_type = || mismatch(field.kind().expected());
        match (field.kind(), value) {
            (FieldKind::Text, ScalarValue::String(text)) => {
                check_string("value", text)?;
                Ok(Self::Text(text.clone()))
            }
            (FieldKind::Id, ScalarValue::String(text)) => Uuid::try_parse(text)
                .map(Self::Id)
                .map_err(|_| wrong_type()),
            (FieldKind::Time, ScalarValue::String(text)) => Timestamp::parse(text)
                .map(Self::Time)
                .map_err(|_| wrong_type()),
            (FieldKind::Number, ScalarValue::Number(n)) if n.is_finite() => Ok(Self::Number(*n)),
            (FieldKind::Bool, ScalarValue::Bool(b)) => Ok(Self::Bool(*b)),
            (FieldKind::Status, ScalarValue::String(text)) => RunStatus::ALL
                .into_iter()
                .find(|status| status.as_str() == text)
                .map(Self::Status)
                .ok_or_else(|| mismatch("pending, success, error or zombie")),
            _ => Err(wrong_type()),
        }
    }

    /// The JSON scalar of this value.
    pub fn to_scalar(&self) -> ScalarValue {
        match self {
            Self::Text(text) => ScalarValue::String(text.clone()),
            Self::Id(id) => ScalarValue::String(id.hyphenated().to_string()),
            Self::Time(time) => ScalarValue::String(time.to_rfc3339()),
            Self::Number(n) => ScalarValue::Number(*n),
            Self::Bool(b) => ScalarValue::Bool(*b),
            Self::Status(status) => ScalarValue::String(status.as_str().to_owned()),
        }
    }
}

/// A condition on the score of a feedback key.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScoreCondition {
    /// The comparison.
    pub op: CompareOp,
    /// The score compared with (finite).
    pub score: f64,
}

/// A condition on the value of a feedback entry: whether it equals (or
/// does not equal) a string, number or boolean. A string equals a string
/// value with the same text and any other value whose compact JSON text it
/// is; a number equals a numeric value of the same magnitude (`1` equals
/// `1.0`); a boolean equals the same boolean. An entry without a value
/// equals nothing.
#[derive(Clone, Debug, PartialEq)]
pub struct ValueCondition {
    /// [`CompareOp::Eq`] or [`CompareOp::Neq`].
    pub op: CompareOp,
    /// The value compared with (never null; numbers finite).
    pub value: ScalarValue,
}

impl ValueCondition {
    /// A condition, checked: `eq` or `neq` with a string of at most
    /// [`MAX_FILTER_STRING_LEN`] bytes, a finite number or a boolean.
    pub fn new(op: CompareOp, value: ScalarValue) -> Result<Self, ValidationError> {
        if !matches!(op, CompareOp::Eq | CompareOp::Neq) {
            return Err(ValidationError::new("value_op", "must be eq or neq"));
        }
        match &value {
            ScalarValue::Null => {
                return Err(ValidationError::new(
                    "value",
                    "must be a string, a number or a boolean",
                ));
            }
            ScalarValue::Number(n) if !n.is_finite() => {
                return Err(ValidationError::new("value", "must be a finite number"));
            }
            ScalarValue::String(text) => check_string("value", text)?,
            _ => {}
        }
        Ok(Self { op, value })
    }

    /// Whether `value` equals the condition's value.
    fn equals(&self, value: &serde_json::Value) -> bool {
        use serde_json::Value as Json;
        match (&self.value, value) {
            (ScalarValue::String(wanted), Json::String(text)) => wanted == text,
            (ScalarValue::String(_), Json::Null) => false,
            (ScalarValue::String(wanted), other) => wanted.as_str() == other.to_string().as_str(),
            (ScalarValue::Number(wanted), Json::Number(n)) => n
                .as_f64()
                // -0 is 0.
                .is_some_and(|n| (n + 0.0).total_cmp(&(wanted + 0.0)).is_eq()),
            (ScalarValue::Bool(wanted), Json::Bool(b)) => wanted == b,
            _ => false,
        }
    }

    /// Whether an entry with `value` meets the condition.
    pub fn holds(&self, value: Option<&serde_json::Value>) -> bool {
        let equal = value.is_some_and(|v| self.equals(v));
        if self.op == CompareOp::Neq {
            !equal
        } else {
            equal
        }
    }

    /// The stored JSON texts of the string or boolean values equal to the
    /// condition's (numbers are compared as numbers instead).
    pub fn stored_texts(&self) -> Vec<String> {
        match &self.value {
            ScalarValue::String(text) => {
                let mut texts = vec![serde_json::Value::String(text.clone()).to_string()];
                // A non-string value whose compact JSON text this is.
                if !text.starts_with('"') {
                    texts.push(text.clone());
                }
                texts
            }
            ScalarValue::Bool(b) => vec![b.to_string()],
            ScalarValue::Number(_) | ScalarValue::Null => Vec::new(),
        }
    }
}

/// A run filter.
///
/// Atomic predicates are two-valued: a comparison with a field that is
/// null is false, except `neq`, which is true (a missing value is not equal
/// to any value). So `not(eq(f, v))` and `neq(f, v)` agree.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(into = "RawFilter")]
pub enum RunFilter {
    /// All sub-filters match.
    And(Vec<RunFilter>),
    /// At least one sub-filter matches.
    Or(Vec<RunFilter>),
    /// The sub-filter does not match.
    Not(Box<RunFilter>),
    /// `field op value`.
    Compare {
        /// The comparison.
        op: CompareOp,
        /// The field.
        field: RunField,
        /// The typed value.
        value: FilterValue,
    },
    /// The field is null (`is_null`) or set (`!is_null`): `exists`,
    /// `not_exists`, and `eq`/`neq` with `null`.
    IsNull {
        /// The field.
        field: RunField,
        /// Match null (true) or set (false) values.
        is_null: bool,
    },
    /// The field equals one of the values, or is null when `null` was
    /// among them.
    In {
        /// The field.
        field: RunField,
        /// The typed non-null values.
        values: Vec<FilterValue>,
        /// Whether a null field matches.
        includes_null: bool,
    },
    /// The run has the tag.
    HasTag(String),
    /// The flattened metadata index has the key (and value, if given).
    Metadata {
        /// The key.
        key: String,
        /// The value, if it must match too.
        value: Option<String>,
    },
    /// The run has feedback on `key` (optionally with a score and a
    /// value condition, which the same entry meets).
    Feedback {
        /// The feedback key.
        key: String,
        /// A condition on its score.
        score: Option<ScoreCondition>,
        /// A condition on its value.
        value: Option<ValueCondition>,
    },
    /// Full-text match of all tokens in inputs, outputs or error.
    Search(String),
}

/// The `value` or `values` of a filter node as sent. What no scalar can hold,
/// an object or a number beyond `f64`, is kept until the field is known, so
/// that its refusal can name the field; what it held is dropped, since a
/// message never repeats a value.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
enum RawValue {
    Scalar(ScalarValue),
    List(Vec<RawValue>),
    #[serde(skip_serializing)]
    Opaque,
}

/// The key under which `serde_json`'s `arbitrary_precision` hands over a
/// number read from text: a map of this one entry, holding its digits as a
/// string. A number from a `serde_json::Value` may come as a plain number.
/// The tagged decoding of [`RawFilter`] buffers its input, after which a number
/// and an object spelling this key look the same, so [`RunFilter`]'s decoder
/// clears such objects first ([`settle_numbers`]).
const NUMBER_KEY: &str = "$serde_json::private::Number";

/// The deepest JSON nesting of a filter accepted: what `serde_json` reads
/// by default, and twice what [`MAX_FILTER_DEPTH`] levels of `and` take.
const MAX_FILTER_JSON_DEPTH: usize = 128;

/// Prepares a parsed filter for tagged decoding. An object that is the single
/// key [`NUMBER_KEY`] is emptied: in a parsed tree a number is a `Value::Number`,
/// so such an object is only ever an object, and emptied it decodes as no number
/// and the field it was given to refuses it. An integer too wide for the buffer of
/// that decoding becomes the nearest double ([`nearest_double`]).
fn settle_numbers(value: &mut serde_json::Value) {
    use serde_json::Value as Json;
    match value {
        Json::Object(map) if map.len() == 1 && map.contains_key(NUMBER_KEY) => map.clear(),
        Json::Object(map) => map.values_mut().for_each(settle_numbers),
        Json::Array(items) => items.iter_mut().for_each(settle_numbers),
        Json::Number(number) => {
            if let Some(nearest) = nearest_double(number) {
                *number = nearest;
            }
        }
        _ => {}
    }
}

/// The nearest double of an integer past `u64`/`i64` but within `u128`/`i128`.
/// `serde`'s buffer has no `u128` or `i128`, and refuses one naming no field;
/// a double is what a filter reads such a number as anyway. A number past those
/// widths already comes through as a double or an opaque number.
fn nearest_double(number: &serde_json::Number) -> Option<serde_json::Number> {
    let narrow = number.as_u64().is_some() || number.as_i64().is_some();
    let wide = number.as_u128().is_some() || number.as_i128().is_some();
    if narrow || !wide {
        return None;
    }
    serde_json::Number::from_f64(number.as_f64()?)
}

impl<'de> Deserialize<'de> for RunFilter {
    /// Reads the filter as text, so a number and an object spelling one stay
    /// apart, and decodes the tree only after clearing what spells a number.
    fn deserialize<D: serde::Deserializer<'de>>(decoder: D) -> Result<Self, D::Error> {
        use serde::de::Error as _;
        let text = Box::<serde_json::value::RawValue>::deserialize(decoder)?;
        if crate::json::nesting_depth(text.get().as_bytes()) > MAX_FILTER_JSON_DEPTH {
            return Err(D::Error::custom(format!(
                "must be at most {MAX_FILTER_DEPTH} levels deep"
            )));
        }
        let mut tree = crate::json::parse_unique_keys(text.get()).map_err(D::Error::custom)?;
        settle_numbers(&mut tree);
        let raw = RawFilter::deserialize(tree).map_err(D::Error::custom)?;
        Self::try_from(raw).map_err(D::Error::custom)
    }
}

/// A filter inside another, decoded from the tree [`RunFilter`]'s decoder
/// has already checked (its own decoding would need text it no longer has).
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(try_from = "RawFilter")]
struct NestedFilter(RunFilter);

impl TryFrom<RawFilter> for NestedFilter {
    type Error = ValidationError;

    fn try_from(raw: RawFilter) -> Result<Self, Self::Error> {
        RunFilter::try_from(raw).map(Self)
    }
}

impl Serialize for NestedFilter {
    fn serialize<S: serde::Serializer>(&self, encoder: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(encoder)
    }
}

impl RawValue {
    fn number(digits: &str) -> Self {
        digits
            .parse::<serde_json::Number>()
            .ok()
            .and_then(|number| number.as_f64())
            .filter(|number| number.is_finite())
            .map_or(Self::Opaque, |number| {
                Self::Scalar(ScalarValue::Number(number))
            })
    }
}

/// Reads the shape by hand: `serde_json::Value` would also obey the private
/// keys of `arbitrary_precision` and `raw_value`, and so turn an object that
/// spells one into the scalar or list it holds.
struct RawValueVisitor;

impl<'de> Visitor<'de> for RawValueVisitor {
    type Value = RawValue;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JSON value")
    }

    fn visit_unit<E: serde::de::Error>(self) -> Result<RawValue, E> {
        Ok(RawValue::Scalar(ScalarValue::Null))
    }

    fn visit_bool<E: serde::de::Error>(self, value: bool) -> Result<RawValue, E> {
        Ok(RawValue::Scalar(ScalarValue::Bool(value)))
    }

    fn visit_i64<E: serde::de::Error>(self, value: i64) -> Result<RawValue, E> {
        Ok(RawValue::number(&value.to_string()))
    }

    fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<RawValue, E> {
        Ok(RawValue::number(&value.to_string()))
    }

    fn visit_f64<E: serde::de::Error>(self, value: f64) -> Result<RawValue, E> {
        Ok(RawValue::Scalar(ScalarValue::Number(value)))
    }

    fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<RawValue, E> {
        Ok(RawValue::Scalar(ScalarValue::String(value.to_owned())))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<RawValue, A::Error> {
        let mut list = Vec::new();
        while let Some(item) = items.next_element()? {
            list.push(item);
        }
        Ok(RawValue::List(list))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut entries: A) -> Result<RawValue, A::Error> {
        let first = match entries.next_key::<String>()?.as_deref() {
            Some(NUMBER_KEY) => entries.next_value()?,
            Some(_) => {
                entries.next_value::<IgnoredAny>()?;
                RawValue::Opaque
            }
            None => RawValue::Opaque,
        };
        let mut alone = true;
        while entries.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {
            alone = false;
        }
        Ok(match first {
            RawValue::Scalar(ScalarValue::String(digits)) if alone => RawValue::number(&digits),
            _ => RawValue::Opaque,
        })
    }
}

impl<'de> Deserialize<'de> for RawValue {
    fn deserialize<D: serde::Deserializer<'de>>(decoder: D) -> Result<Self, D::Error> {
        decoder.deserialize_any(RawValueVisitor)
    }
}

impl RawValue {
    /// The scalar of a `value` for `field`.
    fn scalar(self, field: RunField) -> Result<ScalarValue, ValidationError> {
        match self {
            Self::Scalar(value) => Ok(value),
            Self::List(_) | Self::Opaque => Err(ValidationError::new(
                "value",
                format!("{field} takes {}", field.kind().expected()),
            )),
        }
    }

    /// The scalars of the `values` of `in` for `field`.
    fn scalars(self, field: RunField) -> Result<Vec<ScalarValue>, ValidationError> {
        let Self::List(values) = self else {
            return Err(ValidationError::new(
                "values",
                format!("{field} takes a list of values"),
            ));
        };
        values
            .into_iter()
            .enumerate()
            .map(|(i, value)| {
                value
                    .scalar(field)
                    .map_err(|e| ValidationError::new(format!("values[{i}]"), e.message))
            })
            .collect()
    }
}

/// The `OpenAPI` JSON shape of a filter node.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum RawFilter {
    And {
        filters: Vec<NestedFilter>,
    },
    Or {
        filters: Vec<NestedFilter>,
    },
    Not {
        filter: Box<NestedFilter>,
    },
    Eq {
        field: RunField,
        value: RawValue,
    },
    Neq {
        field: RunField,
        value: RawValue,
    },
    Gt {
        field: RunField,
        value: RawValue,
    },
    Gte {
        field: RunField,
        value: RawValue,
    },
    Lt {
        field: RunField,
        value: RawValue,
    },
    Lte {
        field: RunField,
        value: RawValue,
    },
    In {
        field: RunField,
        values: RawValue,
    },
    Exists {
        field: RunField,
    },
    NotExists {
        field: RunField,
    },
    HasTag {
        tag: String,
    },
    Metadata {
        key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<String>,
    },
    Feedback {
        key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        score_op: Option<CompareOp>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[serde(deserialize_with = "crate::json::deserialize_optional_f64")]
        score: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value_op: Option<CompareOp>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<ScalarValue>,
    },
    Search {
        query: String,
    },
}

pub(crate) fn check_string(field: &str, text: &str) -> Result<(), ValidationError> {
    if text.len() > MAX_FILTER_STRING_LEN {
        return Err(ValidationError::new(
            field,
            format!("must be at most {MAX_FILTER_STRING_LEN} bytes"),
        ));
    }
    Ok(())
}

/// Checks a full-text search string: 1 to 4,096 bytes with at least one
/// letter or digit (the search tokenizer splits on everything else).
pub fn validate_search(field: &str, text: &str) -> Result<(), ValidationError> {
    check_string(field, text)?;
    if !text.chars().any(|c| c.is_alphanumeric() || !c.is_ascii()) {
        return Err(ValidationError::new(
            field,
            "must contain at least one letter or digit",
        ));
    }
    Ok(())
}

/// The node of `field op value`, typed (`eq`/`neq` with `null` test
/// whether the field is set).
pub(crate) fn compare(
    op: CompareOp,
    field: RunField,
    value: &ScalarValue,
) -> Result<RunFilter, ValidationError> {
    if matches!(value, ScalarValue::Null) {
        return match op {
            CompareOp::Eq => Ok(RunFilter::IsNull {
                field,
                is_null: true,
            }),
            CompareOp::Neq => Ok(RunFilter::IsNull {
                field,
                is_null: false,
            }),
            _ => Err(ValidationError::new(
                "value",
                format!("{field} can only be compared with null by eq or neq"),
            )),
        };
    }
    if op.is_ordering()
        && !matches!(
            field.kind(),
            FieldKind::Text | FieldKind::Time | FieldKind::Number
        )
    {
        return Err(ValidationError::new(
            "op",
            format!("{field} cannot be ordered"),
        ));
    }
    Ok(RunFilter::Compare {
        op,
        field,
        value: FilterValue::typed(field, value)?,
    })
}

/// The node of `field in values` (`null` among the values matches a field
/// that is not set).
pub(crate) fn membership(
    field: RunField,
    values: &[ScalarValue],
) -> Result<RunFilter, ValidationError> {
    if values.is_empty() {
        return Err(ValidationError::new("values", "must not be empty"));
    }
    if values.len() > MAX_IN_VALUES {
        return Err(ValidationError::new(
            "values",
            format!("at most {MAX_IN_VALUES} values"),
        ));
    }
    let includes_null = values.iter().any(|v| matches!(v, ScalarValue::Null));
    let values = values
        .iter()
        .filter(|v| !matches!(v, ScalarValue::Null))
        .enumerate()
        .map(|(i, v)| {
            FilterValue::typed(field, v)
                .map_err(|e| ValidationError::new(format!("values[{i}]"), e.message))
        })
        .collect::<Result<Vec<_>, _>>()?;
    if values.is_empty() {
        Ok(RunFilter::IsNull {
            field,
            is_null: true,
        })
    } else {
        Ok(RunFilter::In {
            field,
            values,
            includes_null,
        })
    }
}

fn unnest(filters: Vec<NestedFilter>) -> Vec<RunFilter> {
    filters.into_iter().map(|filter| filter.0).collect()
}

fn nest(filters: Vec<RunFilter>) -> Vec<NestedFilter> {
    filters.into_iter().map(NestedFilter).collect()
}

impl TryFrom<RawFilter> for RunFilter {
    type Error = ValidationError;

    fn try_from(raw: RawFilter) -> Result<Self, Self::Error> {
        match raw {
            RawFilter::And { filters } | RawFilter::Or { filters } if filters.is_empty() => {
                Err(ValidationError::new("filters", "must not be empty"))
            }
            RawFilter::And { filters } => Ok(Self::And(unnest(filters))),
            RawFilter::Or { filters } => Ok(Self::Or(unnest(filters))),
            RawFilter::Not { filter } => Ok(Self::Not(Box::new(filter.0))),
            RawFilter::Eq { field, value } => compare(CompareOp::Eq, field, &value.scalar(field)?),
            RawFilter::Neq { field, value } => {
                compare(CompareOp::Neq, field, &value.scalar(field)?)
            }
            RawFilter::Gt { field, value } => compare(CompareOp::Gt, field, &value.scalar(field)?),
            RawFilter::Gte { field, value } => {
                compare(CompareOp::Gte, field, &value.scalar(field)?)
            }
            RawFilter::Lt { field, value } => compare(CompareOp::Lt, field, &value.scalar(field)?),
            RawFilter::Lte { field, value } => {
                compare(CompareOp::Lte, field, &value.scalar(field)?)
            }
            RawFilter::In { field, values } => membership(field, &values.scalars(field)?),
            RawFilter::Exists { field } => Ok(Self::IsNull {
                field,
                is_null: false,
            }),
            RawFilter::NotExists { field } => Ok(Self::IsNull {
                field,
                is_null: true,
            }),
            RawFilter::HasTag { tag } => {
                check_string("tag", &tag)?;
                Ok(Self::HasTag(tag))
            }
            RawFilter::Metadata { key, value } => {
                if key.is_empty() {
                    return Err(ValidationError::new("key", "must not be empty"));
                }
                check_string("key", &key)?;
                if let Some(value) = &value {
                    check_string("value", value)?;
                }
                Ok(Self::Metadata { key, value })
            }
            RawFilter::Feedback {
                key,
                score_op,
                score,
                value_op,
                value,
            } => {
                if key.is_empty() {
                    return Err(ValidationError::new("key", "must not be empty"));
                }
                check_string("key", &key)?;
                let score = match (score_op, score) {
                    (None, None) => None,
                    (Some(op), Some(score)) if score.is_finite() => {
                        Some(ScoreCondition { op, score })
                    }
                    (Some(_), Some(_)) => {
                        return Err(ValidationError::new("score", "must be a finite number"));
                    }
                    _ => {
                        return Err(ValidationError::new(
                            "score_op",
                            "score_op and score must be given together",
                        ));
                    }
                };
                let value = match (value_op, value) {
                    (None, None) => None,
                    (Some(op), Some(value)) => Some(ValueCondition::new(op, value)?),
                    _ => {
                        return Err(ValidationError::new(
                            "value_op",
                            "value_op and value must be given together",
                        ));
                    }
                };
                Ok(Self::Feedback { key, score, value })
            }
            RawFilter::Search { query } => {
                validate_search("query", &query)?;
                Ok(Self::Search(query))
            }
        }
    }
}

impl From<RunFilter> for RawFilter {
    fn from(filter: RunFilter) -> Self {
        match filter {
            RunFilter::And(filters) => Self::And {
                filters: nest(filters),
            },
            RunFilter::Or(filters) => Self::Or {
                filters: nest(filters),
            },
            RunFilter::Not(filter) => Self::Not {
                filter: Box::new(NestedFilter(*filter)),
            },
            RunFilter::Compare { op, field, value } => {
                let value = RawValue::Scalar(value.to_scalar());
                match op {
                    CompareOp::Eq => Self::Eq { field, value },
                    CompareOp::Neq => Self::Neq { field, value },
                    CompareOp::Gt => Self::Gt { field, value },
                    CompareOp::Gte => Self::Gte { field, value },
                    CompareOp::Lt => Self::Lt { field, value },
                    CompareOp::Lte => Self::Lte { field, value },
                }
            }
            RunFilter::IsNull {
                field,
                is_null: true,
            } => Self::NotExists { field },
            RunFilter::IsNull {
                field,
                is_null: false,
            } => Self::Exists { field },
            RunFilter::In {
                field,
                values,
                includes_null,
            } => {
                let mut values: Vec<ScalarValue> =
                    values.iter().map(FilterValue::to_scalar).collect();
                if includes_null {
                    values.push(ScalarValue::Null);
                }
                let values = RawValue::List(values.into_iter().map(RawValue::Scalar).collect());
                Self::In { field, values }
            }
            RunFilter::HasTag(tag) => Self::HasTag { tag },
            RunFilter::Metadata { key, value } => Self::Metadata { key, value },
            RunFilter::Feedback { key, score, value } => Self::Feedback {
                key,
                score_op: score.map(|s| s.op),
                score: score.map(|s| s.score),
                value_op: value.as_ref().map(|v| v.op),
                value: value.map(|v| v.value),
            },
            RunFilter::Search(query) => Self::Search { query },
        }
    }
}

impl RunFilter {
    /// Checks the size of the tree: at most [`MAX_FILTER_DEPTH`] levels
    /// and [`MAX_FILTER_NODES`] nodes.
    pub fn check_limits(&self) -> Result<(), ValidationError> {
        let mut nodes = 0_usize;
        // Iterative, so a deep tree cannot overflow the stack here.
        let mut stack = vec![(self, 1_usize)];
        while let Some((node, depth)) = stack.pop() {
            nodes += 1;
            if depth > MAX_FILTER_DEPTH {
                return Err(ValidationError::new(
                    "filter",
                    format!("must be at most {MAX_FILTER_DEPTH} levels deep"),
                ));
            }
            if nodes > MAX_FILTER_NODES {
                return Err(ValidationError::new(
                    "filter",
                    format!("must have at most {MAX_FILTER_NODES} nodes"),
                ));
            }
            match node {
                Self::And(children) | Self::Or(children) => {
                    stack.extend(children.iter().map(|child| (child, depth + 1)));
                }
                Self::Not(child) => stack.push((child, depth + 1)),
                _ => {}
            }
        }
        Ok(())
    }

    /// The field a comparison node compares, if it is one.
    pub const fn field(&self) -> Option<RunField> {
        match self {
            Self::Compare { field, .. } | Self::IsNull { field, .. } | Self::In { field, .. } => {
                Some(*field)
            }
            _ => None,
        }
    }

    /// Whether any node of the tree satisfies `predicate`.
    pub fn any(&self, predicate: &impl Fn(&Self) -> bool) -> bool {
        predicate(self)
            || match self {
                Self::And(children) | Self::Or(children) => {
                    children.iter().any(|child| child.any(predicate))
                }
                Self::Not(child) => child.any(predicate),
                _ => false,
            }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn parse(value: serde_json::Value) -> Result<RunFilter, String> {
        serde_json::from_value(value).map_err(|e| e.to_string())
    }

    #[test]
    fn parses_the_openapi_shape() {
        let filter = parse(json!({
            "op": "and",
            "filters": [
                {"op": "eq", "field": "run_type", "value": "llm"},
                {"op": "gt", "field": "latency_ms", "value": 2000},
                {"op": "in", "field": "status", "values": ["error", "pending"]},
                {"op": "not", "filter": {"op": "has_tag", "tag": "prod"}},
                {"op": "metadata", "key": "user", "value": "u1"},
                {"op": "feedback", "key": "quality", "score_op": "lt", "score": 0.5},
                {"op": "exists", "field": "error"},
                {"op": "search", "query": "refund"},
                {"op": "gte", "field": "start_time", "value": "2026-10-27T00:00:00Z"},
                {"op": "eq", "field": "trace_id", "value": "01a17e76-9c64-738e-9cc4-e33934b7a2de"},
                {"op": "eq", "field": "is_root", "value": true}
            ]
        }))
        .unwrap();
        let RunFilter::And(children) = &filter else {
            panic!("{filter:?}")
        };
        assert_eq!(children.len(), 11);
        assert_eq!(
            children[0],
            RunFilter::Compare {
                op: CompareOp::Eq,
                field: RunField::RunType,
                value: FilterValue::Text("llm".to_owned())
            }
        );
        assert_eq!(
            children[2],
            RunFilter::In {
                field: RunField::Status,
                values: vec![
                    FilterValue::Status(RunStatus::Error),
                    FilterValue::Status(RunStatus::Pending)
                ],
                includes_null: false
            }
        );
        assert_eq!(
            children[5],
            RunFilter::Feedback {
                key: "quality".to_owned(),
                score: Some(ScoreCondition {
                    op: CompareOp::Lt,
                    score: 0.5
                }),
                value: None,
            }
        );
        assert!(filter.check_limits().is_ok());
        assert!(filter.any(&|f| matches!(f, RunFilter::Search(_))));
        assert!(!filter.any(&|f| matches!(f, RunFilter::Or(_))));
    }

    #[test]
    fn feedback_values_compare_by_type() {
        let filter = parse(json!({"op": "feedback", "key": "verdict",
            "value_op": "eq", "value": "pass"}))
        .unwrap();
        let RunFilter::Feedback {
            value: Some(condition),
            ..
        } = &filter
        else {
            panic!("a feedback filter: {filter:?}")
        };
        assert!(condition.holds(Some(&json!("pass"))));
        assert!(!condition.holds(Some(&json!("fail"))));
        assert!(!condition.holds(None));
        assert_eq!(condition.stored_texts(), [r#""pass""#, "pass"]);
        let back = serde_json::to_value(&filter).unwrap();
        assert_eq!(back["value_op"], "eq");
        assert_eq!(parse(back).unwrap(), filter);

        let number = ValueCondition::new(CompareOp::Eq, ScalarValue::Number(1.0)).unwrap();
        assert!(number.holds(Some(&json!(1))));
        assert!(number.holds(Some(&json!(1.0))));
        assert!(!number.holds(Some(&json!("1"))));
        assert!(number.stored_texts().is_empty());
        let text_one = ValueCondition::new(CompareOp::Eq, ScalarValue::String("1".into())).unwrap();
        assert!(text_one.holds(Some(&json!("1"))));
        assert!(text_one.holds(Some(&json!(1))), "the compact JSON text");
        let quoted =
            ValueCondition::new(CompareOp::Eq, ScalarValue::String("\"x\"".into())).unwrap();
        assert_eq!(quoted.stored_texts(), [r#""\"x\"""#]);
        let not_true = ValueCondition::new(CompareOp::Neq, ScalarValue::Bool(true)).unwrap();
        assert!(not_true.holds(Some(&json!(false))));
        assert!(not_true.holds(None), "neq holds for a missing value");
        assert!(!not_true.holds(Some(&json!(true))));
        assert_eq!(not_true.stored_texts(), ["true"]);

        for bad in [
            json!({"op": "feedback", "key": "k", "value": "x"}),
            json!({"op": "feedback", "key": "k", "value_op": "gt", "value": "x"}),
            json!({"op": "feedback", "key": "k", "value_op": "eq", "value": null}),
            json!({"op": "feedback", "key": "k", "value_op": "eq"}),
        ] {
            assert!(parse(bad.clone()).is_err(), "{bad}");
        }
    }

    #[test]
    fn nulls_become_null_checks() {
        assert_eq!(
            parse(json!({"op": "eq", "field": "name", "value": null})).unwrap(),
            RunFilter::IsNull {
                field: RunField::Name,
                is_null: true
            }
        );
        assert_eq!(
            parse(json!({"op": "neq", "field": "end_time", "value": null})).unwrap(),
            RunFilter::IsNull {
                field: RunField::EndTime,
                is_null: false
            }
        );
        assert_eq!(
            parse(json!({"op": "in", "field": "model", "values": [null, "gpt"]})).unwrap(),
            RunFilter::In {
                field: RunField::Model,
                values: vec![FilterValue::Text("gpt".to_owned())],
                includes_null: true
            }
        );
        assert_eq!(
            parse(json!({"op": "in", "field": "model", "values": [null]})).unwrap(),
            RunFilter::IsNull {
                field: RunField::Model,
                is_null: true
            }
        );
        for op in ["gt", "gte", "lt", "lte"] {
            let error = parse(json!({"op": op, "field": "latency_ms", "value": null}));
            let error = error.unwrap_err();
            assert!(error.contains("latency_ms can only be"), "{error}");
        }
    }

    /// As a request body is read: numbers take another path from text than
    /// from a `serde_json::Value`, and `json!` cannot write `1e999`.
    fn parse_text(text: &str) -> Result<RunFilter, String> {
        serde_json::from_str(text).map_err(|e| e.to_string())
    }

    #[test]
    fn a_number_beyond_range_is_refused_by_its_field() {
        for (text, expected) in [
            (
                r#"{"op":"eq","field":"model","value":1e999}"#,
                "model takes a string",
            ),
            (
                r#"{"op":"eq","field":"total_tokens","value":-1e999}"#,
                "total_tokens takes a number",
            ),
            (
                r#"{"op":"eq","field":"total_tokens","value":[1e999]}"#,
                "total_tokens takes a number",
            ),
            (
                r#"{"op":"in","field":"model","values":[1e999]}"#,
                "values[0]: model takes a string",
            ),
            (
                r#"{"op":"in","field":"model","values":["a",[1e999]]}"#,
                "values[1]: model takes a string",
            ),
            (
                r#"{"op":"in","field":"model","values":1e999}"#,
                "model takes a list of values",
            ),
        ] {
            let error = parse_text(text).unwrap_err();
            assert!(error.contains(expected), "{text}: {error}");
        }
    }

    #[test]
    fn an_object_spelling_a_private_serde_key_is_only_an_object() {
        let raw = "$serde_json::private::RawValue";
        let number = "$serde_json::private::Number";
        let secret = "canary-value";
        for value in [
            json!({number: secret}),
            json!({number: 5}),
            json!({number: "5", "more": 1}),
        ] {
            let filter = json!({"op": "eq", "field": "model", "value": value});
            let error = parse_text(&filter.to_string()).unwrap_err();
            assert!(error.contains("model takes a string"), "{error}");
            assert!(!error.contains(secret), "{error}");
        }
        // serde_json itself refuses its marker for raw text inside raw text.
        for filter in [
            json!({"op": "eq", "field": "model", "value": {raw: "\"hello\""}}),
            json!({"op": "eq", "field": "model", "value": {raw: secret}}),
            json!({"op": "in", "field": "model", "values": {raw: "[\"a\"]"}}),
        ] {
            let error = parse_text(&filter.to_string()).unwrap_err();
            assert!(error.contains("unsupported nesting of RawValue"), "{error}");
            assert!(!error.contains(secret), "{error}");
        }
    }

    #[test]
    fn an_object_spelling_a_number_is_refused_by_the_field_it_was_given_to() {
        let number = "$serde_json::private::Number";
        let spelled = json!({number: "5"});
        let inner = json!({"op": "eq", "field": "total_tokens", "value": spelled});
        for filter in [
            inner.clone(),
            json!({"op": "and", "filters": [inner]}),
            json!({"op": "not", "filter": inner}),
        ] {
            let error = parse_text(&filter.to_string()).unwrap_err();
            assert!(error.contains("total_tokens takes a number"), "{error}");
            let error = parse(filter).unwrap_err();
            assert!(error.contains("total_tokens takes a number"), "{error}");
        }
        let among = json!({"op": "in", "field": "total_tokens", "values": [1, spelled]});
        let error = parse_text(&among.to_string()).unwrap_err();
        assert!(
            error.contains("values[1]: total_tokens takes a number"),
            "{error}"
        );
        let values = json!({"op": "in", "field": "total_tokens", "values": spelled});
        let error = parse_text(&values.to_string()).unwrap_err();
        assert!(
            error.contains("total_tokens takes a list of values"),
            "{error}"
        );
        // Spelled with an escape, it is the same key.
        let escaped = r#"{"op":"eq","field":"total_tokens","value":{"$serde_json::private::Numb\u0065r":"5"}}"#;
        let error = parse_text(escaped).unwrap_err();
        assert!(error.contains("total_tokens takes a number"), "{error}");
        // A score and a feedback value have no field; both still refuse.
        let score = json!({"op": "feedback", "key": "k", "score_op": "gt", "score": spelled});
        assert!(parse_text(&score.to_string()).is_err(), "a spelled score");
        let value = json!({"op": "feedback", "key": "k", "value_op": "eq", "value": spelled});
        assert!(parse_text(&value.to_string()).is_err(), "a spelled value");
    }

    #[test]
    fn a_filter_past_the_json_depth_is_refused_without_recursing() {
        // Deep enough to overflow a recursive decoder's stack.
        let depth = 200_000;
        let text = format!(
            "{}{{\"op\":\"exists\",\"field\":\"id\"}}{}",
            "{\"op\":\"not\",\"filter\":".repeat(depth),
            "}".repeat(depth)
        );
        let error = parse_text(&text).unwrap_err();
        assert!(error.contains("levels deep"), "{error}");
        // At the limit it decodes, and is left for `check_limits` to bound.
        let at_limit = format!(
            "{}{{\"op\":\"exists\",\"field\":\"id\"}}{}",
            "{\"op\":\"not\",\"filter\":".repeat(MAX_FILTER_JSON_DEPTH - 1),
            "}".repeat(MAX_FILTER_JSON_DEPTH - 1)
        );
        let filter = parse_text(&at_limit).unwrap();
        assert!(filter.check_limits().is_err());
    }

    #[test]
    fn an_integer_past_u64_is_a_number_to_its_field() {
        // Read from text and through a `serde_json::Value`, which the buffer of
        // tagged decoding used to refuse as u128 or i128 naming no field.
        let compare = |filter: RunFilter| match filter {
            RunFilter::Compare { op, field, value } => (op, field, value),
            other => panic!("not a comparison: {other:?}"),
        };
        for (digits, expected) in [
            ("18446744073709551616", 18_446_744_073_709_551_616.0),
            ("123456789012345678901234567890", 1.234_567_890_123_456_8e29),
            (
                "-170141183460469231731687303715884105728",
                -1.701_411_834_604_692_3e38,
            ),
            (
                "340282366920938463463374607431768211455",
                3.402_823_669_209_385e38,
            ),
        ] {
            let text = format!(r#"{{"op":"gt","field":"total_cost","value":{digits}}}"#);
            let from_value = serde_json::from_str::<serde_json::Value>(&text).unwrap();
            for parsed in [parse_text(&text), parse(from_value)] {
                let (op, field, value) = compare(parsed.unwrap());
                assert_eq!((op, field), (CompareOp::Gt, RunField::TotalCost));
                assert_eq!(value, FilterValue::Number(expected), "{digits}");
            }
        }
        // In a list, and as a feedback score.
        let listed = r#"{"op":"in","field":"total_tokens","values":[18446744073709551616]}"#;
        assert!(matches!(
            parse_text(listed).unwrap(),
            RunFilter::In {
                field: RunField::TotalTokens,
                ..
            }
        ));
        let score = r#"{"op":"feedback","key":"k","score_op":"gt","score":18446744073709551616}"#;
        let RunFilter::Feedback {
            score: Some(score), ..
        } = parse_text(score).unwrap()
        else {
            panic!("not a score");
        };
        assert_eq!(
            score.score.to_bits(),
            18_446_744_073_709_551_616.0_f64.to_bits()
        );
        // A field that takes no number names itself, as for any other number.
        let error =
            parse_text(r#"{"op":"eq","field":"model","value":18446744073709551616}"#).unwrap_err();
        assert!(error.contains("model takes"), "{error}");
    }

    #[test]
    fn a_repeated_key_in_a_filter_is_refused() {
        for text in [
            r#"{"op":"eq","field":"total_tokens","value":1,"value":2}"#,
            r#"{"op":"eq","op":"neq","field":"model","value":"a"}"#,
            r#"{"op":"eq","field":"model","field":"name","value":"a"}"#,
            r#"{"op":"and","filters":[{"op":"has_tag","tag":"a"}],"filters":[{"op":"has_tag","tag":"b"}]}"#,
            // Nested, and with the second occurrence spelled with an escape.
            r#"{"op":"not","filter":{"op":"eq","field":"model","value":"a","value":"b"}}"#,
            r#"{"op":"eq","\u006fp":"neq","field":"model","value":"a"}"#,
        ] {
            let error = parse_text(text).unwrap_err();
            assert!(error.contains("duplicate key"), "{text}: {error}");
        }
        // Distinct keys, a value naming the same text, and the field names of
        // sibling objects are not repeats.
        let distinct =
            r#"{"op":"or","filters":[{"op":"has_tag","tag":"op"},{"op":"has_tag","tag":"a"}]}"#;
        assert!(parse_text(distinct).is_ok());
    }

    #[test]
    fn a_number_keeps_its_value_from_text_and_from_a_json_value() {
        for (text, expected) in [("5", 5.0), ("-2.5", -2.5), ("1e3", 1000.0)] {
            let filter = format!(r#"{{"op":"eq","field":"total_tokens","value":{text}}}"#);
            let expected = RunFilter::Compare {
                op: CompareOp::Eq,
                field: RunField::TotalTokens,
                value: FilterValue::Number(expected),
            };
            assert_eq!(parse_text(&filter).unwrap(), expected);
            let value = serde_json::from_str(&filter).unwrap();
            assert_eq!(parse(value).unwrap(), expected);
        }
    }

    #[test]
    fn a_list_or_an_object_is_refused_by_the_field_it_was_given_to() {
        let secret = "canary-value";
        for op in ["eq", "neq", "gt", "gte", "lt", "lte"] {
            for value in [
                json!([secret]),
                json!({"nested": secret}),
                json!([[secret]]),
            ] {
                let error = parse(json!({"op": op, "field": "total_tokens", "value": value}));
                let error = error.unwrap_err();
                assert!(error.contains("total_tokens takes a number"), "{error}");
                assert!(!error.contains(secret), "{error}");
            }
        }
        for (field, expected) in [
            ("name", "name takes a string"),
            ("id", "id takes a UUID"),
            ("start_time", "start_time takes an RFC 3339 timestamp"),
            ("is_root", "is_root takes a boolean"),
            ("status", "status takes a status name"),
        ] {
            let error = parse(json!({"op": "eq", "field": field, "value": [1]})).unwrap_err();
            assert!(error.contains(expected), "{error}");
        }
    }

    #[test]
    fn a_list_or_an_object_in_the_values_of_in_is_refused_by_its_field() {
        let secret = "canary-value";
        for value in [json!([secret]), json!({"nested": secret})] {
            let values = json!([1, value]);
            let error = parse(json!({"op": "in", "field": "total_tokens", "values": values}));
            let error = error.unwrap_err();
            assert!(
                error.contains("values[1]: total_tokens takes a number"),
                "{error}"
            );
            assert!(!error.contains(secret), "{error}");
        }
        for values in [
            json!({"nested": secret}),
            json!(secret),
            json!(1),
            json!(null),
        ] {
            let error = parse(json!({"op": "in", "field": "model", "values": values}));
            let error = error.unwrap_err();
            assert!(error.contains("model takes a list of values"), "{error}");
            assert!(!error.contains(secret), "{error}");
        }
    }

    #[test]
    fn ill_typed_filters_are_rejected() {
        let bad = [
            json!({"op": "eq", "field": "latency_ms", "value": "slow"}),
            json!({"op": "eq", "field": "trace_id", "value": "not-a-uuid"}),
            json!({"op": "eq", "field": "start_time", "value": 5}),
            json!({"op": "eq", "field": "status", "value": "done"}),
            json!({"op": "eq", "field": "is_root", "value": "yes"}),
            json!({"op": "gt", "field": "is_root", "value": true}),
            json!({"op": "lt", "field": "trace_id", "value": "01a17e76-9c64-738e-9cc4-e33934b7a2de"}),
            json!({"op": "gt", "field": "status", "value": "error"}),
            json!({"op": "eq", "field": "nope", "value": 1}),
            json!({"op": "xor", "filters": []}),
            json!({"op": "and", "filters": []}),
            json!({"op": "in", "field": "name", "values": []}),
            json!({"op": "in", "field": "total_tokens", "values": [1, "x"]}),
            json!({"op": "feedback", "key": "q", "score_op": "gt"}),
            json!({"op": "feedback", "key": "", "score": 1}),
            json!({"op": "metadata", "key": ""}),
            json!({"op": "search", "query": "  !!  "}),
            json!({"op": "search", "query": ""}),
            json!({"op": "has_tag", "tag": "x".repeat(MAX_FILTER_STRING_LEN + 1)}),
            json!({"op": "eq"}),
        ];
        for value in bad {
            assert!(parse(value.clone()).is_err(), "{value}");
        }
        // Errors name the offending field without echoing the value.
        let message =
            parse(json!({"op": "eq", "field": "latency_ms", "value": "secret"})).unwrap_err();
        assert!(message.contains("latency_ms takes a number"), "{message}");
        assert!(!message.contains("secret"), "{message}");
    }

    #[test]
    fn search_accepts_non_ascii_words() {
        assert!(parse(json!({"op": "search", "query": "ışık"})).is_ok());
        assert!(validate_search("q", "日本").is_ok());
        assert!(validate_search("q", "- -").is_err());
    }

    #[test]
    fn serializes_back_to_the_openapi_shape() {
        let value = json!({
            "op": "or",
            "filters": [
                {"op": "eq", "field": "total_cost", "value": 0.5},
                {"op": "not_exists", "field": "error"},
                {"op": "in", "field": "name", "values": ["a", null]},
                {"op": "feedback", "key": "q"},
                {"op": "metadata", "key": "k"},
                {"op": "lte", "field": "end_time", "value": "2026-10-27T00:00:00.000000Z"}
            ]
        });
        let filter = parse(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(&filter).unwrap(), value);
        let reparsed: RunFilter =
            serde_json::from_value(serde_json::to_value(&filter).unwrap()).unwrap();
        assert_eq!(reparsed, filter);
    }

    #[test]
    fn tree_size_is_bounded() {
        let mut deep = RunFilter::HasTag("x".to_owned());
        for _ in 0..MAX_FILTER_DEPTH {
            deep = RunFilter::Not(Box::new(deep));
        }
        assert!(deep.check_limits().is_err());
        let wide = RunFilter::And(vec![RunFilter::HasTag("x".to_owned()); MAX_FILTER_NODES]);
        assert!(wide.check_limits().is_err());
        let ok = RunFilter::And(vec![
            RunFilter::HasTag("x".to_owned());
            MAX_FILTER_NODES - 1
        ]);
        assert!(ok.check_limits().is_ok());
    }

    #[test]
    fn every_field_has_a_kind_and_a_name() {
        for field in RunField::ALL {
            let json = serde_json::to_value(field).unwrap();
            assert_eq!(json, json!(field.as_str()));
            let _ = field.kind();
        }
        assert!(RunField::Status.is_always_set());
        assert!(RunField::Id.is_always_set());
        assert!(!RunField::Name.is_always_set());
        assert_eq!(RunField::Id.kind(), FieldKind::Id);
        let by_id: RunFilter = serde_json::from_value(json!({
            "op": "in", "field": "id", "values": ["01a17e76-9c64-738e-9cc4-e33934b7a2de"]
        }))
        .unwrap();
        assert!(matches!(
            by_id,
            RunFilter::In {
                field: RunField::Id,
                ..
            }
        ));
        assert!(
            serde_json::from_value::<RunFilter>(json!({"op": "eq", "field": "id", "value": "x"}))
                .is_err()
        );
        assert!(CompareOp::Gte.holds(&2, &2));
        assert!(!CompareOp::Neq.holds(&2, &2));
    }

    #[test]
    fn usage_fields_are_the_token_and_cost_fields() {
        let usage = [
            RunField::PromptTokens,
            RunField::CompletionTokens,
            RunField::TotalTokens,
            RunField::PromptCost,
            RunField::CompletionCost,
            RunField::TotalCost,
        ];
        for field in RunField::ALL {
            assert_eq!(field.is_usage(), usage.contains(&field), "{field}");
        }
    }

    #[test]
    fn compare_operators_hold_by_their_meaning() {
        // Whether the operator holds when left is below, equal to, and above right.
        for (op, below, equal, above) in [
            (CompareOp::Eq, false, true, false),
            (CompareOp::Neq, true, false, true),
            (CompareOp::Gt, false, false, true),
            (CompareOp::Gte, false, true, true),
            (CompareOp::Lt, true, false, false),
            (CompareOp::Lte, true, true, false),
        ] {
            assert_eq!(op.holds(&1, &2), below, "{op:?} below");
            assert_eq!(op.holds(&2, &2), equal, "{op:?} equal");
            assert_eq!(op.holds(&3, &2), above, "{op:?} above");
        }
    }

    #[test]
    fn number_fields_refuse_non_finite_values() {
        for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let refused =
                FilterValue::typed(RunField::LatencyMs, &ScalarValue::Number(value)).unwrap_err();
            assert_eq!(refused.message, "latency_ms takes a number");
        }
        assert_eq!(
            FilterValue::typed(RunField::LatencyMs, &ScalarValue::Number(1.5)).unwrap(),
            FilterValue::Number(1.5)
        );
    }

    #[test]
    fn a_json_null_is_not_the_text_null() {
        let text_null =
            ValueCondition::new(CompareOp::Eq, ScalarValue::String("null".into())).unwrap();
        assert!(!text_null.holds(Some(&json!(null))));
        assert!(text_null.holds(Some(&json!("null"))));
    }

    #[test]
    fn numeric_feedback_values_read_minus_zero_as_zero() {
        let zero = ValueCondition::new(CompareOp::Eq, ScalarValue::Number(0.0)).unwrap();
        assert!(zero.holds(Some(&json!(-0.0))), "a stored -0 equals 0");
        let minus_zero = ValueCondition::new(CompareOp::Eq, ScalarValue::Number(-0.0)).unwrap();
        assert!(
            minus_zero.holds(Some(&json!(0.0))),
            "a filter's -0 equals 0"
        );
    }

    #[test]
    fn strings_may_fill_the_length_limit_exactly() {
        let exact = "x".repeat(MAX_FILTER_STRING_LEN);
        let parsed = parse(json!({"op": "has_tag", "tag": exact.clone()})).unwrap();
        assert_eq!(parsed, RunFilter::HasTag(exact));
    }

    #[test]
    fn in_lists_may_fill_the_value_limit_exactly() {
        let many = |count: usize| json!({"op": "in", "field": "name", "values": vec!["x"; count]});
        let parsed = parse(many(MAX_IN_VALUES)).unwrap();
        let RunFilter::In { values, .. } = parsed else {
            panic!("{parsed:?}");
        };
        assert_eq!(values.len(), MAX_IN_VALUES);
        let refused = parse(many(MAX_IN_VALUES + 1)).unwrap_err();
        assert!(refused.contains("at most 1000 values"), "{refused}");
    }

    #[test]
    fn a_feedback_score_must_be_finite() {
        for score in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let refused = RunFilter::try_from(RawFilter::Feedback {
                key: "q".to_owned(),
                score_op: Some(CompareOp::Gt),
                score: Some(score),
                value_op: None,
                value: None,
            })
            .unwrap_err();
            assert_eq!(
                (refused.field.as_str(), refused.message.as_str()),
                ("score", "must be a finite number"),
                "{score}"
            );
        }
    }

    /// `levels` levels of `wrap` around a tag leaf: `levels + 1` levels in all.
    fn wrapped(levels: usize, wrap: &dyn Fn(RunFilter) -> RunFilter) -> RunFilter {
        (0..levels).fold(RunFilter::HasTag("x".to_owned()), |inner, _| wrap(inner))
    }

    #[test]
    fn depth_counts_every_kind_of_node_up_to_the_limit() {
        let kinds: [&dyn Fn(RunFilter) -> RunFilter; 3] = [
            &|inner| RunFilter::Not(Box::new(inner)),
            &|inner| RunFilter::And(vec![inner]),
            &|inner| RunFilter::Or(vec![inner]),
        ];
        for wrap in kinds {
            assert!(
                wrapped(MAX_FILTER_DEPTH - 1, wrap).check_limits().is_ok(),
                "{MAX_FILTER_DEPTH} levels are allowed"
            );
            let refused = wrapped(MAX_FILTER_DEPTH, wrap).check_limits().unwrap_err();
            assert_eq!(refused.message, "must be at most 32 levels deep");
        }
    }
}
