//! The run filter AST (`api/openapi.yaml`, `RunFilter`).
//!
//! The orrery API's runs query, evaluator rules and the LangSmith
//! comparator DSL all produce this tree. It deserializes from the `OpenAPI`
//! JSON shape and is validated and typed while it does: a comparison's value
//! must have its field's type, so an engine never sees an ill-typed filter.
//! [`RunFilter::check_limits`] bounds the size of a tree before an engine
//! runs it.

use std::fmt;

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
        match (field.kind(), value) {
            (FieldKind::Text, ScalarValue::String(text)) => {
                check_string("value", text)?;
                Ok(Self::Text(text.clone()))
            }
            (FieldKind::Text, _) => Err(mismatch("a string")),
            (FieldKind::Id, ScalarValue::String(text)) => Uuid::try_parse(text)
                .map(Self::Id)
                .map_err(|_| mismatch("a UUID")),
            (FieldKind::Id, _) => Err(mismatch("a UUID")),
            (FieldKind::Time, ScalarValue::String(text)) => Timestamp::parse(text)
                .map(Self::Time)
                .map_err(|_| mismatch("an RFC 3339 timestamp")),
            (FieldKind::Time, _) => Err(mismatch("an RFC 3339 timestamp")),
            (FieldKind::Number, ScalarValue::Number(n)) if n.is_finite() => Ok(Self::Number(*n)),
            (FieldKind::Number, _) => Err(mismatch("a number")),
            (FieldKind::Bool, ScalarValue::Bool(b)) => Ok(Self::Bool(*b)),
            (FieldKind::Bool, _) => Err(mismatch("a boolean")),
            (FieldKind::Status, ScalarValue::String(text)) => RunStatus::ALL
                .into_iter()
                .find(|status| status.as_str() == text)
                .map(Self::Status)
                .ok_or_else(|| mismatch("pending, success, error or zombie")),
            (FieldKind::Status, _) => Err(mismatch("a status name")),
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
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "RawFilter", into = "RawFilter")]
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

/// The `OpenAPI` JSON shape of a filter node.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum RawFilter {
    And {
        filters: Vec<RunFilter>,
    },
    Or {
        filters: Vec<RunFilter>,
    },
    Not {
        filter: Box<RunFilter>,
    },
    Eq {
        field: RunField,
        value: ScalarValue,
    },
    Neq {
        field: RunField,
        value: ScalarValue,
    },
    Gt {
        field: RunField,
        value: ScalarValue,
    },
    Gte {
        field: RunField,
        value: ScalarValue,
    },
    Lt {
        field: RunField,
        value: ScalarValue,
    },
    Lte {
        field: RunField,
        value: ScalarValue,
    },
    In {
        field: RunField,
        values: Vec<ScalarValue>,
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
                "null can only be compared with eq or neq",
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

impl TryFrom<RawFilter> for RunFilter {
    type Error = ValidationError;

    fn try_from(raw: RawFilter) -> Result<Self, Self::Error> {
        match raw {
            RawFilter::And { filters } | RawFilter::Or { filters } if filters.is_empty() => {
                Err(ValidationError::new("filters", "must not be empty"))
            }
            RawFilter::And { filters } => Ok(Self::And(filters)),
            RawFilter::Or { filters } => Ok(Self::Or(filters)),
            RawFilter::Not { filter } => Ok(Self::Not(filter)),
            RawFilter::Eq { field, value } => compare(CompareOp::Eq, field, &value),
            RawFilter::Neq { field, value } => compare(CompareOp::Neq, field, &value),
            RawFilter::Gt { field, value } => compare(CompareOp::Gt, field, &value),
            RawFilter::Gte { field, value } => compare(CompareOp::Gte, field, &value),
            RawFilter::Lt { field, value } => compare(CompareOp::Lt, field, &value),
            RawFilter::Lte { field, value } => compare(CompareOp::Lte, field, &value),
            RawFilter::In { field, values } => membership(field, &values),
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
            RunFilter::And(filters) => Self::And { filters },
            RunFilter::Or(filters) => Self::Or { filters },
            RunFilter::Not(filter) => Self::Not { filter },
            RunFilter::Compare { op, field, value } => {
                let value = value.to_scalar();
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
        assert!(parse(json!({"op": "gt", "field": "latency_ms", "value": null})).is_err());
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
