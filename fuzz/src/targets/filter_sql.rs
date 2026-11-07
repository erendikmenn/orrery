//! F-11: filter AST to SQL. No input text reaches the statement, the
//! statement is balanced, every value travels as a bind parameter, and the
//! SQL means what a plain Rust evaluation of the AST says it means.
//!
//! The evaluator below reads the rendered text for the atoms the run view
//! answers (the feedback and full-text nodes are subqueries of other tables,
//! left to the integration suite), so an operator, a null rule or a boolean
//! connective rendered wrong disagrees with [`expected`].

use std::collections::BTreeMap;

use arbitrary::{Result, Unstructured};
use orrery_core::filter::{
    CompareOp, FieldKind, FilterValue, RunField, RunFilter, ScoreCondition, ValueCondition,
    ScalarValue,
};
use orrery_core::langsmith_filter;
use orrery_core::run::RunStatus;
use orrery_core::time::Timestamp;
use orrery_storage::fuzzing::{RenderedFilter, render_filter};
use serde_json::Value;

/// Every text of a generated filter starts with this: a statement that
/// holds it holds input text.
const CANARY: &str = "ZqXjCanary";

fn hostile(u: &mut Unstructured<'_>) -> Result<String> {
    let text: &str = u.arbitrary()?;
    let text: String = text.chars().filter(|c| *c != '\0').take(32).collect();
    Ok(format!("{CANARY}'\"){{}}\\{text}"))
}

fn field(u: &mut Unstructured<'_>) -> Result<RunField> {
    Ok(*u.choose(&RunField::ALL)?)
}

fn op(u: &mut Unstructured<'_>) -> Result<CompareOp> {
    Ok(*u.choose(&[
        CompareOp::Eq,
        CompareOp::Neq,
        CompareOp::Gt,
        CompareOp::Gte,
        CompareOp::Lt,
        CompareOp::Lte,
    ])?)
}

/// A small value range, so that values and rows collide.
fn value(u: &mut Unstructured<'_>, field: RunField) -> Result<FilterValue> {
    Ok(match field.kind() {
        FieldKind::Text => FilterValue::Text(if u.arbitrary()? {
            format!("{CANARY}{}", u.int_in_range(0..=2_u8)?)
        } else {
            hostile(u)?
        }),
        FieldKind::Id => FilterValue::Id(uuid::Uuid::from_u128(u.int_in_range(0..=2)?)),
        FieldKind::Time => FilterValue::Time(Timestamp::from_micros(u.int_in_range(0..=2)?)),
        FieldKind::Number => FilterValue::Number(f64::from(u.int_in_range(0..=2_u8)?)),
        FieldKind::Bool => FilterValue::Bool(u.arbitrary()?),
        FieldKind::Status => FilterValue::Status(*u.choose(&RunStatus::ALL)?),
    })
}

fn filter(u: &mut Unstructured<'_>, depth: u8) -> Result<RunFilter> {
    let choice = u.int_in_range(0..=if depth == 0 { 7_u8 } else { 10 })?;
    Ok(match choice {
        0 | 1 => {
            let field = field(u)?;
            let mut op = op(u)?;
            if op.is_ordering()
                && !matches!(field.kind(), FieldKind::Text | FieldKind::Time | FieldKind::Number)
            {
                op = CompareOp::Eq;
            }
            RunFilter::Compare { op, field, value: value(u, field)? }
        }
        2 => RunFilter::IsNull { field: field(u)?, is_null: u.arbitrary()? },
        3 => {
            let field = field(u)?;
            let count = u.int_in_range(1..=3_u8)?;
            let values = (0..count).map(|_| value(u, field)).collect::<Result<_>>()?;
            RunFilter::In { field, values, includes_null: u.arbitrary()? }
        }
        4 => RunFilter::HasTag(hostile(u)?),
        5 => RunFilter::Metadata {
            key: hostile(u)?,
            value: if u.arbitrary()? { Some(hostile(u)?) } else { None },
        },
        6 => RunFilter::Feedback {
            key: hostile(u)?,
            score: if u.arbitrary()? {
                Some(ScoreCondition { op: op(u)?, score: f64::from(u.int_in_range(0..=2_u8)?) })
            } else {
                None
            },
            value: if u.arbitrary()? {
                let wanted = ScalarValue::String(hostile(u)?);
                ValueCondition::new(CompareOp::Eq, wanted).ok()
            } else {
                None
            },
        },
        7 => RunFilter::Search(hostile(u)?),
        8 => RunFilter::Not(Box::new(filter(u, depth - 1)?)),
        9 | 10 => {
            let count = u.int_in_range(1..=3_u8)?;
            let children: Vec<_> =
                (0..count).map(|_| filter(u, depth - 1)).collect::<Result<_>>()?;
            if choice == 9 { RunFilter::And(children) } else { RunFilter::Or(children) }
        }
        _ => unreachable!(),
    })
}

/// Placeholders and strings keep the rest of the statement balanced, and
/// every `{pN:Type}` names a bound parameter.
fn check_shape(rendered: &RenderedFilter) {
    let sql = &rendered.sql;
    assert!(!sql.contains(CANARY), "input text in {sql}");
    let mut depth = 0_i64;
    let mut in_string = false;
    let mut placeholders = 0;
    let bytes = sql.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        let byte = bytes[at];
        if in_string {
            in_string = byte != b'\'';
        } else if byte == b'\'' {
            in_string = true;
        } else if byte == b'(' {
            depth += 1;
        } else if byte == b')' {
            depth -= 1;
            assert!(depth >= 0, "{sql}");
        } else if byte == b'{' {
            let end = sql[at..].find('}').map(|i| at + i).expect("a closed placeholder");
            let name = sql[at + 1..end].split(':').next().unwrap();
            assert!(
                name == "ws" || rendered.params.iter().any(|(bound, _)| bound == name),
                "unbound {name} in {sql}"
            );
            placeholders += 1;
            at = end;
        }
        at += 1;
    }
    assert_eq!(depth, 0, "{sql}");
    assert!(!in_string, "{sql}");
    let _ = placeholders;
}

/// A run for the evaluators: the columns of the merged view, by name.
#[derive(Clone, Debug, Default)]
struct Row {
    columns: BTreeMap<&'static str, FilterValue>,
    tags: Vec<String>,
    metadata: BTreeMap<String, String>,
}

fn row(u: &mut Unstructured<'_>) -> Result<Row> {
    let mut row = Row::default();
    for field in RunField::ALL {
        if u.arbitrary()? {
            row.columns.insert(field.as_str(), value(u, field)?);
        }
    }
    row.tags.push(format!("{CANARY}{}", u.int_in_range(0..=2_u8)?));
    Ok(row)
}

fn compare(op: CompareOp, left: &FilterValue, right: &FilterValue) -> bool {
    use FilterValue as V;
    match (left, right) {
        (V::Text(a), V::Text(b)) => op.holds(a, b),
        (V::Id(a), V::Id(b)) => op.holds(a, b),
        (V::Time(a), V::Time(b)) => op.holds(a, b),
        (V::Number(a), V::Number(b)) => op.holds(a, b),
        (V::Bool(a), V::Bool(b)) => op.holds(a, b),
        (V::Status(a), V::Status(b)) => op.holds(&a.as_str(), &b.as_str()),
        _ => unreachable!("values follow their field's kind"),
    }
}

/// The filter's meaning by `crates/orrery-core/src/filter.rs`; `None` for a
/// node the row model does not hold.
fn expected(filter: &RunFilter, row: &Row) -> Option<bool> {
    Some(match filter {
        RunFilter::And(children) => {
            let values: Vec<_> = children.iter().map(|c| expected(c, row)).collect::<Option<_>>()?;
            values.into_iter().all(|v| v)
        }
        RunFilter::Or(children) => {
            let values: Vec<_> = children.iter().map(|c| expected(c, row)).collect::<Option<_>>()?;
            values.into_iter().any(|v| v)
        }
        RunFilter::Not(child) => !expected(child, row)?,
        RunFilter::Compare { op, field, value } => match row.columns.get(field.as_str()) {
            Some(column) => compare(*op, column, value),
            None => *op == CompareOp::Neq,
        },
        RunFilter::IsNull { field, is_null } => row.columns.contains_key(field.as_str()) != *is_null,
        RunFilter::In { field, values, includes_null } => match row.columns.get(field.as_str()) {
            Some(column) => values.iter().any(|v| compare(CompareOp::Eq, column, v)),
            None => *includes_null,
        },
        RunFilter::HasTag(tag) => row.tags.contains(tag),
        RunFilter::Metadata { key, value } => match value {
            Some(value) => row.metadata.get(key) == Some(value),
            None => row.metadata.contains_key(key),
        },
        RunFilter::Feedback { .. } | RunFilter::Search(_) => return None,
    })
}

/// A value of the SQL interpreter: a three-valued boolean.
#[derive(Clone, Copy, Debug)]
enum Sql {
    Null,
    Bool(bool),
}

/// Evaluates the rendered expression over a row.
struct Evaluate<'a> {
    text: &'a str,
    at: usize,
    params: &'a [(String, Value)],
    row: &'a Row,
}

const FIELDS_BY_COLUMN: [(&str, RunField); 22] = [
    ("run_id", RunField::Id),
    ("name", RunField::Name),
    ("run_type", RunField::RunType),
    ("status", RunField::Status),
    ("start_time", RunField::StartTime),
    ("end_time", RunField::EndTime),
    ("latency_ms", RunField::LatencyMs),
    ("first_token_time", RunField::FirstTokenTime),
    ("prompt_tokens", RunField::PromptTokens),
    ("completion_tokens", RunField::CompletionTokens),
    ("total_tokens", RunField::TotalTokens),
    ("toFloat64(prompt_cost)", RunField::PromptCost),
    ("toFloat64(completion_cost)", RunField::CompletionCost),
    ("toFloat64(total_cost)", RunField::TotalCost),
    ("model", RunField::Model),
    ("provider", RunField::Provider),
    ("thread_id", RunField::ThreadId),
    ("reference_example_id", RunField::ReferenceExampleId),
    ("trace_id", RunField::TraceId),
    ("parent_run_id", RunField::ParentRunId),
    ("error_preview", RunField::Error),
    ("is_root", RunField::IsRoot),
];

impl Evaluate<'_> {
    fn rest(&self) -> &str {
        &self.text[self.at..]
    }

    fn eat(&mut self, token: &str) -> bool {
        let found = self.rest().starts_with(token);
        if found {
            self.at += token.len();
        }
        found
    }

    fn expect(&mut self, token: &str) {
        assert!(self.eat(token), "{token:?} expected at {:?}", self.rest());
    }

    fn param(&mut self) -> (&Value, String) {
        self.expect("{");
        let end = self.rest().find('}').unwrap();
        let (name, ty) = self.rest()[..end].split_once(':').unwrap();
        let ty = ty.to_owned();
        let name = name.to_owned();
        self.at += end + 1;
        let value = &self.params.iter().find(|(bound, _)| *bound == name).unwrap().1;
        (value, ty)
    }

    fn column(&mut self) -> RunField {
        // Longest names first, so `name` does not eat a prefix of another.
        let mut found = None;
        for (column, field) in FIELDS_BY_COLUMN {
            if self.rest().starts_with(column)
                && found.is_none_or(|(known, _): (&str, RunField)| known.len() < column.len())
            {
                found = Some((column, field));
            }
        }
        let (column, field) = found.unwrap_or_else(|| panic!("a column at {:?}", self.rest()));
        self.at += column.len();
        field
    }

    fn typed(field: RunField, value: &Value) -> FilterValue {
        match field.kind() {
            FieldKind::Text => FilterValue::Text(value.as_str().unwrap().to_owned()),
            FieldKind::Id => FilterValue::Id(value.as_str().unwrap().parse().unwrap()),
            FieldKind::Time => FilterValue::Time(Timestamp::from_micros(value.as_i64().unwrap())),
            FieldKind::Number => FilterValue::Number(value.as_f64().unwrap()),
            FieldKind::Bool => FilterValue::Bool(value.as_u64().unwrap() != 0),
            FieldKind::Status => {
                let name = value.as_str().unwrap();
                FilterValue::Status(*RunStatus::ALL.iter().find(|s| s.as_str() == name).unwrap())
            }
        }
    }

    fn scalar(&mut self, field: RunField) -> FilterValue {
        if self.eat("fromUnixTimestamp64Micro(") {
            let (value, _) = self.param();
            let value = value.clone();
            self.expect(", 'UTC')");
            return Self::typed(field, &value);
        }
        let (value, _) = self.param();
        let value = value.clone();
        Self::typed(field, &value)
    }

    fn comparison(&mut self) -> Sql {
        let field = self.column();
        let column = self.row.columns.get(field.as_str()).cloned();
        self.expect(" ");
        let op = [
            ("!=", CompareOp::Neq),
            (">=", CompareOp::Gte),
            ("<=", CompareOp::Lte),
            ("=", CompareOp::Eq),
            (">", CompareOp::Gt),
            ("<", CompareOp::Lt),
        ]
        .into_iter()
        .find(|(token, _)| self.eat(token))
        .map(|(_, op)| op)
        .expect("an operator");
        self.expect(" ");
        let right = self.scalar(field);
        column.map_or(Sql::Null, |left| Sql::Bool(compare(op, &left, &right)))
    }

    fn membership(&mut self) -> Sql {
        let (value, ty) = self.param();
        let (list, ty) = (value.clone(), ty);
        self.expect(", ");
        let wrapped = self.eat("toUnixTimestamp64Micro(") || self.eat("toFloat64(");
        let field = self.column();
        if wrapped {
            self.expect(")");
        }
        self.expect(")");
        assert!(ty.starts_with("Array("), "{ty}");
        let column = self.row.columns.get(field.as_str());
        let Some(column) = column else { return Sql::Null };
        let found = list
            .as_array()
            .unwrap()
            .iter()
            .any(|item| compare(CompareOp::Eq, column, &Self::typed(field, item)));
        Sql::Bool(found)
    }

    fn atom(&mut self) -> Sql {
        if self.eat("NOT (") {
            let value = self.expression();
            self.expect(")");
            return match value {
                Sql::Bool(b) => Sql::Bool(!b),
                Sql::Null => Sql::Null,
            };
        }
        if self.eat("(") {
            let mut value = self.atom();
            loop {
                if self.eat(" AND ") {
                    let right = self.atom();
                    value = Sql::Bool(truth(&value) && truth(&right));
                } else if self.eat(" OR ") {
                    let right = self.atom();
                    value = Sql::Bool(truth(&value) || truth(&right));
                } else {
                    break;
                }
            }
            self.expect(")");
            return value;
        }
        if self.eat("ifNull(") {
            let value = if self.rest().starts_with("has(") {
                self.atom()
            } else {
                self.comparison()
            };
            self.expect(", ");
            let default = self.eat("1");
            if !default {
                self.expect("0");
            }
            self.expect(")");
            return match value {
                Sql::Null => Sql::Bool(default),
                known @ Sql::Bool(_) => known,
            };
        }
        if self.eat("isNull(") {
            let field = self.column();
            self.expect(")");
            return Sql::Bool(!self.row.columns.contains_key(field.as_str()));
        }
        if self.eat("isNotNull(") {
            let field = self.column();
            self.expect(")");
            return Sql::Bool(self.row.columns.contains_key(field.as_str()));
        }
        if self.eat("has(tags, ") {
            let (value, _) = self.param();
            let tag = value.as_str().unwrap().to_owned();
            self.expect(")");
            return Sql::Bool(self.row.tags.contains(&tag));
        }
        if self.eat("has(") {
            return self.membership();
        }
        if self.eat("mapContains(metadata, ") {
            let (value, _) = self.param();
            let key = value.as_str().unwrap().to_owned();
            self.expect(")");
            return Sql::Bool(self.row.metadata.contains_key(&key));
        }
        panic!("an unknown atom at {:?}", self.rest());
    }

    fn expression(&mut self) -> Sql {
        self.atom()
    }
}

fn truth(value: &Sql) -> bool {
    match value {
        Sql::Bool(b) => *b,
        Sql::Null => false,
    }
}

/// Whether a filter's SQL has only atoms the interpreter reads.
fn on_the_run_view(filter: &RunFilter) -> bool {
    !filter.any(&|node| {
        matches!(
            node,
            RunFilter::Feedback { .. }
                | RunFilter::Search(_)
                | RunFilter::Metadata { value: Some(_), .. }
        )
    })
}

fn check(filter: &RunFilter, u: &mut Unstructured<'_>) -> Result<()> {
    let rendered = render_filter(filter, true).expect("every generated node renders");
    check_shape(&rendered);
    if filter.any(&|node| matches!(node, RunFilter::Search(_))) {
        assert!(render_filter(filter, false).is_err());
    }
    if on_the_run_view(filter) {
        let row = row(u)?;
        let mut evaluate = Evaluate { text: &rendered.sql, at: 0, params: &rendered.params, row: &row };
        let sql = truth(&evaluate.expression());
        assert_eq!(evaluate.at, rendered.sql.len(), "{}", rendered.sql);
        let expected = expected(filter, &row).expect("the run view holds it");
        assert_eq!(sql, expected, "{filter:?} over {row:?}: {}", rendered.sql);
    }
    Ok(())
}

pub fn run(data: &[u8]) {
    let mut u = Unstructured::new(data);
    if let Ok(filter) = filter(&mut u, 3) {
        let _ = check(&filter, &mut u);
    }
    // Filters a client wrote render too, whatever they say.
    if let Ok(filter) = langsmith_filter::parse(&String::from_utf8_lossy(data)) {
        let _ = render_filter(&filter, true).expect("a parsed filter renders");
    }
}
