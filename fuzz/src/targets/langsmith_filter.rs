//! F-10: LangSmith filter text to the filter AST: parse ∘ print is the
//! identity, through the AST's JSON form and through filter text again.

use orrery_core::filter::{
    CompareOp, FilterValue, MAX_FILTER_DEPTH, MAX_FILTER_NODES, RunField, RunFilter, ScalarValue,
};
use orrery_core::langsmith_filter::{MAX_FILTER_TEXT_LEN, parse};

fn quoted(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn op_name(op: CompareOp) -> &'static str {
    match op {
        CompareOp::Eq => "eq",
        CompareOp::Neq => "neq",
        CompareOp::Gt => "gt",
        CompareOp::Gte => "gte",
        CompareOp::Lt => "lt",
        CompareOp::Lte => "lte",
    }
}

fn number(n: f64) -> String {
    format!("{n:e}")
}

fn scalar(value: &ScalarValue) -> String {
    match value {
        ScalarValue::Null => "null".to_owned(),
        ScalarValue::Bool(b) => b.to_string(),
        ScalarValue::Number(n) => number(*n),
        ScalarValue::String(text) => quoted(text),
    }
}

/// The LangSmith name of a field and the factor of its unit.
fn field_name(field: RunField) -> (&'static str, f64) {
    match field {
        RunField::LatencyMs => ("latency", 1000.0),
        other => (other.as_str(), 1.0),
    }
}

fn value_text(field: RunField, value: &FilterValue) -> String {
    match value {
        FilterValue::Number(n) => number(n / field_name(field).1),
        other => scalar(&other.to_scalar()),
    }
}

/// `filter` as filter text. A metadata or feedback node prints as its own
/// `and(...)`, so that it stays where it is among its siblings.
fn print(filter: &RunFilter) -> String {
    let list = |children: &[RunFilter]| -> String {
        children.iter().map(print).collect::<Vec<_>>().join(",")
    };
    match filter {
        RunFilter::And(children) => format!("and({})", list(children)),
        RunFilter::Or(children) => format!("or({})", list(children)),
        RunFilter::Not(child) => format!("not({})", print(child)),
        RunFilter::Compare { op, field: RunField::Error, value: FilterValue::Text(json) } => {
            // Stored as the JSON text of the message.
            let message: String = serde_json::from_str(json).expect("error text is JSON");
            format!("{}(error,{})", op_name(*op), quoted(&message))
        }
        RunFilter::Compare { op, field, value } => {
            let (name, _) = field_name(*field);
            format!("{}({name},{})", op_name(*op), value_text(*field, value))
        }
        RunFilter::IsNull { field, is_null } => {
            let (name, _) = field_name(*field);
            format!("{}({name},null)", if *is_null { "eq" } else { "neq" })
        }
        RunFilter::In { field, values, includes_null } => {
            let (name, _) = field_name(*field);
            let mut items: Vec<String> = values.iter().map(|v| value_text(*field, v)).collect();
            if *includes_null {
                items.push("null".to_owned());
            }
            format!("in({name},[{}])", items.join(","))
        }
        RunFilter::HasTag(tag) => format!("has(tags,{})", quoted(tag)),
        RunFilter::Metadata { key, value } => {
            let key = format!("eq(metadata_key,{})", quoted(key));
            match value {
                Some(value) => format!("and({key},eq(metadata_value,{}))", quoted(value)),
                None => format!("and({key})"),
            }
        }
        RunFilter::Feedback { key, score, value } => {
            let mut parts = vec![format!("eq(feedback_key,{})", quoted(key))];
            if let Some(score) = score {
                parts.push(format!("{}(feedback_score,{})", op_name(score.op), number(score.score)));
            }
            if let Some(value) = value {
                parts.push(format!("{}(feedback_value,{})", op_name(value.op), scalar(&value.value)));
            }
            format!("and({})", parts.join(","))
        }
        RunFilter::Search(text) => format!("search({})", quoted(text)),
    }
}

fn depth(filter: &RunFilter) -> usize {
    1 + match filter {
        RunFilter::And(children) | RunFilter::Or(children) => {
            children.iter().map(depth).max().unwrap_or(0)
        }
        RunFilter::Not(child) => depth(child),
        _ => 0,
    }
}

fn nodes(filter: &RunFilter) -> usize {
    1 + match filter {
        RunFilter::And(children) | RunFilter::Or(children) => children.iter().map(nodes).sum(),
        RunFilter::Not(child) => nodes(child),
        _ => 0,
    }
}

/// Latencies pass through a division and a multiplication: only their
/// last bits may move.
fn settle_latency(filter: &mut RunFilter) {
    let settle = |n: &mut f64| *n = format!("{n:.9e}").parse().unwrap_or(*n);
    match filter {
        RunFilter::And(children) | RunFilter::Or(children) => {
            children.iter_mut().for_each(settle_latency);
        }
        RunFilter::Not(child) => settle_latency(child),
        RunFilter::Compare { field: RunField::LatencyMs, value: FilterValue::Number(n), .. } => {
            settle(n);
        }
        RunFilter::In { field: RunField::LatencyMs, values, .. } => {
            for value in values {
                if let FilterValue::Number(n) = value {
                    settle(n);
                }
            }
        }
        _ => {}
    }
}

pub fn run(data: &[u8]) {
    let text = String::from_utf8_lossy(data);
    let Ok(filter) = parse(&text) else { return };
    assert!(depth(&filter) <= MAX_FILTER_DEPTH);
    assert!(nodes(&filter) <= MAX_FILTER_NODES);
    filter.check_limits().unwrap();

    // The API's JSON form of a filter holds the same tree.
    let json = serde_json::to_string(&filter).unwrap();
    let parsed: RunFilter = serde_json::from_str(&json).expect("a parsed filter's JSON form");
    assert_eq!(parsed, filter, "{json}");

    // Printing adds an `and(` around metadata and feedback leaves, so the
    // deepest trees and the longest ones are out of reach of the text form.
    if depth(&filter) >= MAX_FILTER_DEPTH - 1 {
        return;
    }
    let printed = print(&filter);
    if printed.len() > MAX_FILTER_TEXT_LEN {
        return;
    }
    let mut again = parse(&printed).unwrap_or_else(|err| panic!("{printed}: {err}"));
    let mut expected = filter;
    settle_latency(&mut again);
    settle_latency(&mut expected);
    assert_eq!(again, expected, "{printed}");
}
