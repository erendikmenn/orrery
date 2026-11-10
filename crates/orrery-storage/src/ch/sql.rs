//! Building parameterized ClickHouse SQL.
//!
//! Values never enter SQL text: [`Params`] hands out `{pN:Type}`
//! placeholders and keeps the values, which are sent as server-side query
//! parameters. Only identifiers and expressions chosen by this crate are
//! spliced into the text.

use clickhouse::query::Query;
use orrery_core::filter::{CompareOp, FieldKind, FilterValue, RunField, RunFilter};
use orrery_core::ids::ProjectId;
use orrery_core::query::TimeRange;
use orrery_core::time::Timestamp;
use serde::Serialize;

/// `sum` as a token count: summed wide and saturated, so a sum past
/// `UInt64` reads as its maximum, like the rollups, never as a small number.
/// A sum of nothing but NULL stays NULL (`least` would ignore it).
macro_rules! token_sum {
    ($sum:literal) => {
        concat!(
            "toUInt64(if(",
            $sum,
            " > toUInt128(18446744073709551615), toUInt128(18446744073709551615), ",
            $sum,
            "))"
        )
    };
}
pub(crate) use token_sum;

/// The token totals of the model runs (`is_model`) of a group.
pub(crate) const MODEL_TOKEN_SUMS: &str = concat!(
    token_sum!("sumIf(toUInt128(ifNull(prompt_tokens, 0)), is_model)"),
    " AS prompt_tokens, ",
    token_sum!("sumIf(toUInt128(ifNull(completion_tokens, 0)), is_model)"),
    " AS completion_tokens, ",
    token_sum!("sumIf(toUInt128(ifNull(total_tokens, 0)), is_model)"),
    " AS total_tokens"
);

/// `run_id` as a sort key: its 16 bytes in RFC 9562 order, the order of the
/// canonical string and of [`orrery_core::ids::RunId`]. ClickHouse compares a
/// `UUID` by its 64-bit halves, the second first, so a bare `run_id` in an
/// `ORDER BY`, a tuple comparison or an `argMin` gives an order no other
/// engine and no reader of the ids would (`docs/contracts/data-model.md`
/// section 6).
pub(crate) const RUN_ID_KEY: &str = "UUIDToNum(run_id)";

/// `trace_id` as a sort key, as [`RUN_ID_KEY`].
pub(crate) const TRACE_ID_KEY: &str = "UUIDToNum(trace_id)";

/// A parameter value.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub(crate) enum Value {
    /// A string (also UUIDs and decimals in text form).
    Text(String),
    /// A signed integer.
    Int(i64),
    /// An unsigned integer.
    UInt(u64),
    /// A float.
    Float(f64),
    /// A list of strings (also UUIDs).
    TextList(Vec<String>),
    /// A list of signed integers.
    IntList(Vec<i64>),
    /// A list of floats.
    FloatList(Vec<f64>),
    /// A list of unsigned integers.
    UIntList(Vec<u64>),
}

/// The most a list parameter takes. ClickHouse refuses a longer parameter
/// ("Field value too long", `http_max_field_value_size`: 128 KiB unless the
/// server sets otherwise), so a list that follows the data goes in several
/// queries.
const MAX_LIST_BYTES: usize = 100_000;

/// What a list adds to each of its texts: two quotes and a comma.
const LIST_ITEM_BYTES: usize = 3;

/// How many UUIDs one list parameter holds.
pub(crate) const UUIDS_PER_LIST: usize = MAX_LIST_BYTES / (36 + LIST_ITEM_BYTES);

/// The length of `text` in a list parameter, as the client escapes it.
fn list_bytes(text: &str) -> usize {
    let escaped = text
        .bytes()
        .filter(|byte| matches!(byte, b'\\' | b'\'' | b'`' | b'\t' | b'\n'))
        .count();
    text.len() + escaped + LIST_ITEM_BYTES
}

/// `texts` in runs that each fit in one list parameter.
pub(crate) fn text_lists(texts: &[String]) -> Vec<&[String]> {
    let mut lists = Vec::new();
    let mut rest = texts;
    while !rest.is_empty() {
        let mut bytes = 0;
        let fitting = rest
            .iter()
            .take_while(|text| {
                bytes += list_bytes(text);
                bytes <= MAX_LIST_BYTES
            })
            .count();
        let (list, others) = rest.split_at(fitting.max(1));
        lists.push(list);
        rest = others;
    }
    lists
}

/// The parameters of one statement.
#[derive(Clone, Debug, Default)]
pub(crate) struct Params {
    values: Vec<(String, Value)>,
}

impl Params {
    /// A placeholder `{pN:ty}` bound to `value`.
    pub(crate) fn bind(&mut self, ty: &str, value: Value) -> String {
        let name = format!("p{}", self.values.len());
        let placeholder = format!("{{{name}:{ty}}}");
        self.values.push((name, value));
        placeholder
    }

    /// A placeholder for a timestamp, as a `DateTime64(6, 'UTC')`
    /// expression.
    pub(crate) fn time(&mut self, time: Timestamp) -> String {
        let micros = self.bind("Int64", Value::Int(time.as_micros()));
        format!("fromUnixTimestamp64Micro({micros}, 'UTC')")
    }

    /// `(placeholder, placeholder, ...)` for project ids, as an `IN` list
    /// the primary key can use.
    pub(crate) fn projects(&mut self, projects: &[ProjectId]) -> String {
        let list: Vec<String> = projects
            .iter()
            .map(|p| self.bind("UUID", Value::Text(p.to_string())))
            .collect();
        format!("({})", list.join(", "))
    }

    /// Every parameter's name and value.
    #[cfg(feature = "fuzzing")]
    pub(crate) fn named_values(&self) -> Vec<(String, serde_json::Value)> {
        self.values
            .iter()
            .map(|(name, value)| {
                let value = serde_json::to_value(value).unwrap_or_default();
                (name.clone(), value)
            })
            .collect()
    }

    /// Attaches every parameter to `query`.
    pub(crate) fn apply(self, mut query: Query) -> Query {
        for (name, value) in self.values {
            query = query.param(&name, value);
        }
        query
    }
}

/// The search fold of data-model 4.3 applied to a column, written exactly
/// as the text index definitions, or the index is not used.
pub(crate) fn fold_column(column: &str) -> String {
    format!("lowerUTF8(replaceAll(replaceAll(ifNull({column}, ''), 'İ', 'I'), 'ı', 'i'))")
}

/// The search fold applied to a search-text placeholder.
pub(crate) fn fold_text(placeholder: &str) -> String {
    format!("lowerUTF8(replaceAll(replaceAll({placeholder}, 'İ', 'I'), 'ı', 'i'))")
}

/// `hasAllTokens` of the search text in inputs, outputs or error.
pub(crate) fn search_match(params: &mut Params, text: &str) -> String {
    let needle = fold_text(&params.bind("String", Value::Text(text.to_owned())));
    let columns: Vec<String> = ["inputs", "outputs", "error"]
        .iter()
        .map(|column| format!("hasAllTokens({}, {needle})", fold_column(column)))
        .collect();
    format!("({})", columns.join(" OR "))
}

/// The projects and start-time range of a run query: where full-text
/// search looks (their candidate traces bound the `run_events` read,
/// data-model 4.3, "Access path") and which filed feedback feedback
/// filters read.
pub(crate) struct SearchScope {
    /// The `IN` list of project placeholders.
    pub projects: String,
    /// Start-time lower bound expression.
    pub from: String,
    /// Start-time upper bound expression.
    pub to: String,
    /// The range itself.
    pub range: TimeRange,
}

/// The run ids of the scope that match `text`.
pub(crate) fn search_runs(params: &mut Params, scope: &SearchScope, text: &str) -> String {
    let matched = search_match(params, text);
    format!(
        "run_id IN ( \
           SELECT run_id FROM run_events \
           WHERE workspace_id = {{ws:UUID}} AND project_id IN {projects} \
             AND start_time >= {from} AND start_time < {to} \
             AND trace_id IN ( \
               SELECT trace_id FROM runs \
               WHERE workspace_id = {{ws:UUID}} AND project_id IN {projects} \
                 AND start_time >= {from} AND start_time < {to}) \
             AND {matched})",
        projects = scope.projects,
        from = scope.from,
        to = scope.to,
    )
}

/// The column (on the merged views) of a filter field.
fn column(field: RunField) -> &'static str {
    match field {
        RunField::Id => "run_id",
        RunField::Name => "name",
        RunField::RunType => "run_type",
        RunField::Status => "status",
        RunField::StartTime => "start_time",
        RunField::EndTime => "end_time",
        RunField::LatencyMs => "latency_ms",
        RunField::FirstTokenTime => "first_token_time",
        RunField::PromptTokens => "prompt_tokens",
        RunField::CompletionTokens => "completion_tokens",
        RunField::TotalTokens => "total_tokens",
        RunField::PromptCost => "toFloat64(prompt_cost)",
        RunField::CompletionCost => "toFloat64(completion_cost)",
        RunField::TotalCost => "toFloat64(total_cost)",
        RunField::Model => "model",
        RunField::Provider => "provider",
        RunField::ThreadId => "thread_id",
        RunField::ReferenceExampleId => "reference_example_id",
        RunField::TraceId => "trace_id",
        RunField::ParentRunId => "parent_run_id",
        RunField::Error => "error_preview",
        RunField::IsRoot => "is_root",
    }
}

pub(crate) fn operator(op: CompareOp) -> &'static str {
    match op {
        CompareOp::Eq => "=",
        CompareOp::Neq => "!=",
        CompareOp::Gt => ">",
        CompareOp::Gte => ">=",
        CompareOp::Lt => "<",
        CompareOp::Lte => "<=",
    }
}

/// A placeholder expression for one typed value.
fn value(params: &mut Params, value: &FilterValue) -> String {
    match value {
        FilterValue::Text(text) => params.bind("String", Value::Text(text.clone())),
        FilterValue::Id(id) => params.bind("UUID", Value::Text(id.to_string())),
        FilterValue::Time(time) => params.time(*time),
        FilterValue::Number(n) => params.bind("Float64", Value::Float(*n)),
        FilterValue::Bool(b) => params.bind("UInt8", Value::UInt(u64::from(*b))),
        FilterValue::Status(status) => {
            params.bind("String", Value::Text(status.as_str().to_owned()))
        }
    }
}

/// `has(<array placeholder>, <comparable column>)` for an `in` filter.
fn membership(params: &mut Params, field: RunField, values: &[FilterValue]) -> String {
    let col = column(field);
    let texts = |values: &[FilterValue]| -> Vec<String> {
        values
            .iter()
            .filter_map(|v| match v {
                FilterValue::Text(t) => Some(t.clone()),
                FilterValue::Id(id) => Some(id.to_string()),
                FilterValue::Status(s) => Some(s.as_str().to_owned()),
                _ => None,
            })
            .collect()
    };
    match field.kind() {
        FieldKind::Text | FieldKind::Status => {
            let list = params.bind("Array(String)", Value::TextList(texts(values)));
            format!("has({list}, {col})")
        }
        FieldKind::Id => {
            let list = params.bind("Array(UUID)", Value::TextList(texts(values)));
            format!("has({list}, {col})")
        }
        FieldKind::Time => {
            let micros: Vec<i64> = values
                .iter()
                .filter_map(|v| match v {
                    FilterValue::Time(t) => Some(t.as_micros()),
                    _ => None,
                })
                .collect();
            let list = params.bind("Array(Int64)", Value::IntList(micros));
            format!("has({list}, toUnixTimestamp64Micro({col}))")
        }
        FieldKind::Number => {
            let numbers: Vec<f64> = values
                .iter()
                .filter_map(|v| match v {
                    FilterValue::Number(n) => Some(*n),
                    _ => None,
                })
                .collect();
            let list = params.bind("Array(Float64)", Value::FloatList(numbers));
            format!("has({list}, toFloat64({col}))")
        }
        FieldKind::Bool => {
            let flags: Vec<u64> = values
                .iter()
                .filter_map(|v| match v {
                    FilterValue::Bool(b) => Some(u64::from(*b)),
                    _ => None,
                })
                .collect();
            let list = params.bind("Array(UInt8)", Value::UIntList(flags));
            format!("has({list}, {col})")
        }
    }
}

/// Compiles a filter into a boolean SQL expression over the merged run
/// columns. Every atom is two-valued (a null field makes a comparison
/// false, and `neq` true), so `NOT` behaves as the AST says.
/// `search` is where full-text nodes look; `None` refuses them.
pub(crate) fn compile_filter(
    params: &mut Params,
    filter: &RunFilter,
    search: Option<&SearchScope>,
) -> Result<String, orrery_core::error::ValidationError> {
    Ok(match filter {
        RunFilter::And(children) | RunFilter::Or(children) => {
            let joiner = if matches!(filter, RunFilter::And(_)) {
                " AND "
            } else {
                " OR "
            };
            let parts = children
                .iter()
                .map(|child| compile_filter(params, child, search))
                .collect::<Result<Vec<_>, _>>()?;
            format!("({})", parts.join(joiner))
        }
        RunFilter::Not(child) => format!("NOT ({})", compile_filter(params, child, search)?),
        RunFilter::Compare {
            op,
            field,
            value: v,
        } => {
            let placeholder = value(params, v);
            let when_null = u8::from(*op == CompareOp::Neq);
            format!(
                "ifNull({} {} {placeholder}, {when_null})",
                column(*field),
                operator(*op)
            )
        }
        RunFilter::IsNull { field, is_null } => {
            let function = if *is_null { "isNull" } else { "isNotNull" };
            format!("{function}({})", column(*field))
        }
        RunFilter::In {
            field,
            values,
            includes_null,
        } => {
            let member = format!("ifNull({}, 0)", membership(params, *field, values));
            if *includes_null {
                format!("({member} OR isNull({}))", column(*field))
            } else {
                member
            }
        }
        RunFilter::HasTag(tag) => {
            format!(
                "has(tags, {})",
                params.bind("String", Value::Text(tag.clone()))
            )
        }
        RunFilter::Metadata { key, value: v } => {
            let key = params.bind("String", Value::Text(key.clone()));
            match v {
                Some(v) => {
                    let v = params.bind("String", Value::Text(v.clone()));
                    format!("(mapContains(metadata, {key}) AND metadata[{key}] = {v})")
                }
                None => format!("mapContains(metadata, {key})"),
            }
        }
        RunFilter::Feedback { key, score, value } => {
            super::feedback::filter_sql(params, search, key, *score, value.as_ref())
        }
        RunFilter::Search(text) => match search {
            Some(scope) => search_runs(params, scope, text),
            None => {
                return Err(orrery_core::error::ValidationError::new(
                    "filter",
                    "full-text search needs a time range",
                ));
            }
        },
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_list_of_any_texts_fits_a_parameter() {
        let sizes = |texts: &[String]| -> Vec<usize> {
            text_lists(texts).iter().map(|list| list.len()).collect()
        };
        assert!(text_lists(&[]).is_empty());
        let plain = vec!["t".repeat(1_024); 200];
        assert_eq!(sizes(&plain), [97, 97, 6]);
        // Every quote takes two bytes in the parameter.
        let quoted = vec!["'".repeat(1_024); 100];
        assert_eq!(sizes(&quoted), [48, 48, 4]);
        // A text past the limit still goes, alone: it is refused, not lost.
        let huge = vec!["t".repeat(MAX_LIST_BYTES), "t".to_owned()];
        assert_eq!(sizes(&huge), [1, 1]);
        assert_eq!(list_bytes("00000000-0000-7000-8000-000000000001"), 39);
    }

    fn compile(filter: serde_json::Value) -> (String, Vec<(String, Value)>) {
        let filter: RunFilter = serde_json::from_value(filter).unwrap();
        let mut params = Params::default();
        let scope = SearchScope {
            projects: "({p:UUID})".to_owned(),
            from: "f".to_owned(),
            to: "t".to_owned(),
            range: TimeRange {
                from: Timestamp::from_micros(0),
                to: Timestamp::from_micros(1),
            },
        };
        let sql = compile_filter(&mut params, &filter, Some(&scope)).unwrap();
        (sql, params.values)
    }

    #[test]
    fn values_become_parameters() {
        let (sql, values) = compile(json!({
            "op": "and",
            "filters": [
                {"op": "eq", "field": "name", "value": "x'); DROP TABLE runs; --"},
                {"op": "neq", "field": "model", "value": "gpt"},
                {"op": "gt", "field": "start_time", "value": "2026-10-27T00:00:00Z"}
            ]
        }));
        assert_eq!(
            sql,
            "(ifNull(name = {p0:String}, 0) AND ifNull(model != {p1:String}, 1) AND \
             ifNull(start_time > fromUnixTimestamp64Micro({p2:Int64}, 'UTC'), 0))"
        );
        assert!(!sql.contains("DROP"));
        assert_eq!(
            values[0].1,
            Value::Text("x'); DROP TABLE runs; --".to_owned())
        );
    }

    #[test]
    fn every_node_compiles() {
        let (sql, _) = compile(json!({
            "op": "or",
            "filters": [
                {"op": "not", "filter": {"op": "has_tag", "tag": "t"}},
                {"op": "in", "field": "status", "values": ["error", "pending"]},
                {"op": "in", "field": "total_cost", "values": [0.5, null]},
                {"op": "in", "field": "end_time", "values": ["2026-10-27T00:00:00Z"]},
                {"op": "in", "field": "trace_id", "values": ["01a17e76-9c64-738e-9cc4-e33934b7a2de"]},
                {"op": "in", "field": "is_root", "values": [true]},
                {"op": "exists", "field": "error"},
                {"op": "metadata", "key": "k", "value": "v"},
                {"op": "metadata", "key": "k"},
                {"op": "feedback", "key": "q", "score_op": "gte", "score": 0.5},
                {"op": "feedback", "key": "q", "value_op": "neq", "value": "x"},
                {"op": "feedback", "key": "q", "value_op": "eq", "value": 2},
                {"op": "search", "query": "refund"}
            ]
        }));
        for fragment in [
            "NOT (has(tags, ",
            "has({p1:Array(String)}, status)",
            "OR isNull(toFloat64(total_cost))",
            "toUnixTimestamp64Micro(end_time)",
            "Array(UUID)",
            "isNotNull(error_preview)",
            "mapContains(metadata",
            "feedback_v2 FINAL",
            "NOT ifNull(value IN {p",
            "ifNull(toFloat64OrNull(value) = {p",
            "hasAllTokens(lowerUTF8(replaceAll(replaceAll(ifNull(inputs, ''), 'İ', 'I'), 'ı', 'i'))",
            "trace_id IN ( SELECT trace_id FROM runs",
        ] {
            assert!(sql.contains(fragment), "{fragment} missing in {sql}");
        }
    }

    #[test]
    fn a_boolean_membership_binds_its_flags_as_numbers() {
        let (sql, values) = compile(json!(
            {"op": "in", "field": "is_root", "values": [true, false]}
        ));
        assert_eq!(sql, "ifNull(has({p0:Array(UInt8)}, is_root), 0)");
        assert_eq!(values, vec![("p0".to_owned(), Value::UIntList(vec![1, 0]))]);
    }

    #[test]
    fn search_needs_a_scope() {
        let filter: RunFilter =
            serde_json::from_value(json!({"op": "search", "query": "x"})).unwrap();
        assert!(compile_filter(&mut Params::default(), &filter, None).is_err());
    }

    #[test]
    fn time_lists_bind_their_microseconds() {
        let time = "2026-10-27T00:00:00Z";
        let (sql, values) = compile(json!({"op": "in", "field": "end_time", "values": [time]}));
        assert_eq!(
            sql,
            "ifNull(has({p0:Array(Int64)}, toUnixTimestamp64Micro(end_time)), 0)"
        );
        assert_eq!(
            values,
            [(
                "p0".to_owned(),
                Value::IntList(vec![Timestamp::parse(time).unwrap().as_micros()])
            )]
        );
    }
}
