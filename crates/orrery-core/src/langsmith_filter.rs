//! LangSmith's run filter language (`docs/contracts/langsmith-compat.md`
//! section 9), parsed into the run filter AST of [`crate::filter`].
//!
//! The SDKs pass it as text in `POST /runs/query` (`filter`):
//!
//! ```text
//! and(eq(run_type, "llm"), gt(latency, 2), has(tags, "beta"))
//! and(eq(feedback_key, "correctness"), gte(feedback_score, 0.5))
//! ```
//!
//! An expression is a call `name(arg, ...)`; arguments are calls, field
//! names, string literals (double or single quotes, backslash escapes),
//! numbers, `true`, `false`, `null` and lists `[v, ...]` (for `in`).
//!
//! | Function | Meaning |
//! | --- | --- |
//! | `and(e, ...)`, `or(e, ...)`, `not(e)` | Boolean combination |
//! | `eq`, `neq`, `gt`, `gte`, `lt`, `lte` `(field, value)` | Comparison (two-valued, like the AST) |
//! | `in(field, [v, ...])` | Membership |
//! | `has(tags, "t")` | The run has the tag |
//! | `search("text")` | Full-text search over inputs, outputs and error |
//!
//! Fields: `id`, `name`, `run_type`, `status`, `start_time`, `end_time`,
//! `latency` (seconds), `first_token_time`, `prompt_tokens`,
//! `completion_tokens`, `total_tokens`, `prompt_cost`, `completion_cost`,
//! `total_cost`, `thread_id`, `trace_id`, `parent_run_id`,
//! `reference_example_id`, `is_root`, `error` (`null` or a boolean tests
//! whether the run failed, a string compares the message), and the paired
//! pseudo-fields `metadata_key`/`metadata_value` and
//! `feedback_key`/`feedback_score`/`feedback_value`: within one `and(...)`,
//! `eq(metadata_key, "k")` with `eq(metadata_value, "v")` means "metadata
//! `k` is `v`", `eq(feedback_key, "k")` with a comparison of
//! `feedback_score` means "feedback on `k` with such a score", and with
//! `eq` or `neq` of `feedback_value` (a string, number or boolean)
//! "feedback on `k` with (or without) such a value". Anything else
//! is refused with a [`ValidationError`] that names the unsupported part
//! (an identifier, never a literal value).

use crate::error::ValidationError;
use crate::filter::{
    CompareOp, MAX_FILTER_DEPTH, RunField, RunFilter, ScalarValue, ScoreCondition, ValueCondition,
    check_string, compare, membership, validate_search,
};

/// The longest filter text accepted.
pub const MAX_FILTER_TEXT_LEN: usize = 16 * 1024;

/// The longest identifier quoted back in an error.
const MAX_QUOTED_IDENT: usize = 64;

/// The error field of every problem: the request's `filter`.
const FIELD: &str = "filter";

fn invalid(message: impl Into<String>) -> ValidationError {
    ValidationError::new(FIELD, message)
}

/// Parses LangSmith filter text into a run filter.
pub fn parse(text: &str) -> Result<RunFilter, ValidationError> {
    if text.len() > MAX_FILTER_TEXT_LEN {
        return Err(invalid(format!(
            "must be at most {MAX_FILTER_TEXT_LEN} bytes"
        )));
    }
    let tokens = lex(text)?;
    let mut parser = Parser {
        tokens: &tokens,
        position: 0,
    };
    let expression = parser.expression(0)?;
    if parser.position != tokens.len() {
        return Err(invalid("unexpected text after the expression"));
    }
    let filter = translate(&expression)?;
    filter.check_limits()?;
    Ok(filter)
}

// ---------------------------------------------------------------------
// Lexing

#[derive(Clone, Debug, PartialEq)]
enum Token {
    Ident(String),
    Str(String),
    Num(f64),
    Open,
    Close,
    OpenList,
    CloseList,
    Comma,
}

fn lex(text: &str) -> Result<Vec<Token>, ValidationError> {
    let mut tokens = Vec::new();
    let mut chars = text.char_indices().peekable();
    while let Some(&(start, c)) = chars.peek() {
        match c {
            c if c.is_whitespace() => {
                chars.next();
            }
            '(' | ')' | '[' | ']' | ',' => {
                chars.next();
                tokens.push(match c {
                    '(' => Token::Open,
                    ')' => Token::Close,
                    '[' => Token::OpenList,
                    ']' => Token::CloseList,
                    _ => Token::Comma,
                });
            }
            '"' | '\'' => {
                let quote = c;
                chars.next();
                let mut value = String::new();
                let mut closed = false;
                while let Some((_, c)) = chars.next() {
                    match c {
                        '\\' => match chars.next() {
                            Some((_, 'n')) => value.push('\n'),
                            Some((_, 't')) => value.push('\t'),
                            Some((_, 'r')) => value.push('\r'),
                            Some((_, other)) => value.push(other),
                            None => break,
                        },
                        c if c == quote => {
                            closed = true;
                            break;
                        }
                        c => value.push(c),
                    }
                }
                if !closed {
                    return Err(invalid(format!("unterminated string at byte {start}")));
                }
                tokens.push(Token::Str(value));
            }
            c if c == '-' || c == '+' || c.is_ascii_digit() || c == '.' => {
                let mut end = start;
                while let Some(&(i, c)) = chars.peek() {
                    let continues = c.is_ascii_alphanumeric()
                        || c == '.'
                        || ((c == '-' || c == '+')
                            && (i == start
                                || text.get(..i).is_some_and(|t| t.ends_with(['e', 'E']))));
                    if !continues {
                        break;
                    }
                    end = i + c.len_utf8();
                    chars.next();
                }
                let number = text
                    .get(start..end)
                    .unwrap_or_default()
                    .parse::<f64>()
                    .ok()
                    .filter(|n| n.is_finite())
                    .ok_or_else(|| invalid(format!("invalid number at byte {start}")))?;
                tokens.push(Token::Num(number));
            }
            c if c.is_ascii_alphabetic() || c == '_' => {
                let mut end = start;
                while let Some(&(i, c)) = chars.peek() {
                    if !(c.is_ascii_alphanumeric() || c == '_') {
                        break;
                    }
                    end = i + 1;
                    chars.next();
                }
                tokens.push(Token::Ident(
                    text.get(start..end).unwrap_or_default().to_owned(),
                ));
            }
            _ => return Err(invalid(format!("unexpected character at byte {start}"))),
        }
    }
    Ok(tokens)
}

// ---------------------------------------------------------------------
// Parsing

#[derive(Clone, Debug, PartialEq)]
enum Expr {
    Call { name: String, args: Vec<Expr> },
    Ident(String),
    Literal(ScalarValue),
    List(Vec<ScalarValue>),
}

struct Parser<'a> {
    tokens: &'a [Token],
    position: usize,
}

impl Parser<'_> {
    fn next(&mut self) -> Option<&Token> {
        let token = self.tokens.get(self.position);
        self.position += 1;
        token
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.position)
    }

    fn expect(&mut self, expected: &Token, what: &str) -> Result<(), ValidationError> {
        match self.next() {
            Some(token) if token == expected => Ok(()),
            _ => Err(invalid(format!("expected {what}"))),
        }
    }

    fn expression(&mut self, depth: usize) -> Result<Expr, ValidationError> {
        if depth > MAX_FILTER_DEPTH {
            return Err(invalid(format!(
                "must be at most {MAX_FILTER_DEPTH} levels deep"
            )));
        }
        match self.next().cloned() {
            Some(Token::Ident(name)) => {
                if self.peek() != Some(&Token::Open) {
                    return Ok(match name.as_str() {
                        "true" => Expr::Literal(ScalarValue::Bool(true)),
                        "false" => Expr::Literal(ScalarValue::Bool(false)),
                        "null" | "None" => Expr::Literal(ScalarValue::Null),
                        _ => Expr::Ident(name),
                    });
                }
                self.position += 1;
                let mut args = Vec::new();
                if self.peek() == Some(&Token::Close) {
                    self.position += 1;
                    return Ok(Expr::Call { name, args });
                }
                loop {
                    args.push(self.expression(depth + 1)?);
                    match self.next() {
                        Some(Token::Comma) => {}
                        Some(Token::Close) => break,
                        _ => return Err(invalid("expected `,` or `)`")),
                    }
                }
                Ok(Expr::Call { name, args })
            }
            Some(Token::Str(text)) => Ok(Expr::Literal(ScalarValue::String(text))),
            Some(Token::Num(number)) => Ok(Expr::Literal(ScalarValue::Number(number))),
            Some(Token::OpenList) => {
                let mut values = Vec::new();
                if self.peek() == Some(&Token::CloseList) {
                    self.position += 1;
                    return Ok(Expr::List(values));
                }
                loop {
                    match self.expression(depth + 1)? {
                        Expr::Literal(value) => values.push(value),
                        _ => return Err(invalid("a list may hold only literal values")),
                    }
                    match self.next() {
                        Some(Token::Comma) => {}
                        Some(Token::CloseList) => break,
                        _ => return Err(invalid("expected `,` or `]`")),
                    }
                }
                Ok(Expr::List(values))
            }
            Some(Token::Open) => {
                let inner = self.expression(depth + 1)?;
                self.expect(&Token::Close, "`)`")?;
                Ok(inner)
            }
            _ => Err(invalid("expected an expression")),
        }
    }
}

// ---------------------------------------------------------------------
// Translation into the AST

/// An identifier as quoted back in an error (identifiers hold only ASCII
/// letters, digits and `_`).
fn quoted(ident: &str) -> String {
    let cut = ident
        .get(..ident.len().min(MAX_QUOTED_IDENT))
        .unwrap_or(ident);
    format!("`{cut}`")
}

fn comparison_op(name: &str) -> Option<CompareOp> {
    Some(match name {
        "eq" => CompareOp::Eq,
        "neq" => CompareOp::Neq,
        "gt" => CompareOp::Gt,
        "gte" => CompareOp::Gte,
        "lt" => CompareOp::Lt,
        "lte" => CompareOp::Lte,
        _ => return None,
    })
}

/// The AST field of a plain LangSmith field name.
fn plain_field(name: &str) -> Option<RunField> {
    Some(match name {
        "id" => RunField::Id,
        "name" => RunField::Name,
        "run_type" => RunField::RunType,
        "status" => RunField::Status,
        "start_time" => RunField::StartTime,
        "end_time" => RunField::EndTime,
        "first_token_time" => RunField::FirstTokenTime,
        "prompt_tokens" => RunField::PromptTokens,
        "completion_tokens" => RunField::CompletionTokens,
        "total_tokens" => RunField::TotalTokens,
        "prompt_cost" => RunField::PromptCost,
        "completion_cost" => RunField::CompletionCost,
        "total_cost" => RunField::TotalCost,
        "thread_id" => RunField::ThreadId,
        "trace_id" => RunField::TraceId,
        "parent_run_id" => RunField::ParentRunId,
        "reference_example_id" => RunField::ReferenceExampleId,
        "is_root" => RunField::IsRoot,
        _ => return None,
    })
}

/// Seconds (LangSmith's `latency`) as milliseconds (the AST's).
fn latency_ms(value: &ScalarValue) -> Result<ScalarValue, ValidationError> {
    match value {
        ScalarValue::Null => Ok(ScalarValue::Null),
        ScalarValue::Number(seconds) => Ok(ScalarValue::Number(seconds * 1000.0)),
        _ => Err(invalid("latency takes a number of seconds")),
    }
}

/// An error of the AST's own checks, placed under `filter`.
fn under_filter(error: ValidationError) -> ValidationError {
    if error.field == FIELD || error.field.starts_with("filter.") {
        error
    } else {
        error.within(FIELD)
    }
}

/// `field op value` outside the pairing of `and(...)`.
fn comparison(
    op: CompareOp,
    field: &str,
    value: &ScalarValue,
) -> Result<RunFilter, ValidationError> {
    if let Some(run_field) = plain_field(field) {
        return compare(op, run_field, value).map_err(under_filter);
    }
    match field {
        "latency" => compare(op, RunField::LatencyMs, &latency_ms(value)?),
        "error" => match (op, value) {
            (CompareOp::Eq | CompareOp::Neq, ScalarValue::Null | ScalarValue::Bool(_)) => {
                // eq(error, true) and neq(error, null) select failed runs.
                let failed = match value {
                    ScalarValue::Bool(b) => *b,
                    _ => false,
                };
                Ok(RunFilter::IsNull {
                    field: RunField::Error,
                    is_null: (op == CompareOp::Eq) != failed,
                })
            }
            (CompareOp::Eq | CompareOp::Neq, ScalarValue::String(message)) => {
                // The stored error is the JSON text of the message.
                let json = serde_json::Value::String(message.clone()).to_string();
                compare(op, RunField::Error, &ScalarValue::String(json))
            }
            _ => Err(invalid(
                "error takes eq or neq with null, a boolean or a message",
            )),
        },
        "metadata_key" => match (op, value) {
            (CompareOp::Eq, ScalarValue::String(key)) => metadata(key, None),
            _ => Err(invalid("metadata_key takes eq with a string")),
        },
        "feedback_key" => match (op, value) {
            (CompareOp::Eq, ScalarValue::String(key)) => feedback(key, None, None),
            _ => Err(invalid("feedback_key takes eq with a string")),
        },
        "metadata_value" => Err(invalid(
            "metadata_value needs eq(metadata_key, ...) in the same and(...)",
        )),
        "feedback_score" => Err(invalid(
            "feedback_score needs eq(feedback_key, ...) in the same and(...)",
        )),
        "feedback_value" => Err(invalid(
            "feedback_value needs eq(feedback_key, ...) in the same and(...)",
        )),
        "tags" => Err(invalid("tags are matched with has(tags, \"...\")")),
        other => Err(invalid(format!("unsupported field {}", quoted(other)))),
    }
    .map_err(under_filter)
}

fn metadata(key: &str, value: Option<String>) -> Result<RunFilter, ValidationError> {
    if key.is_empty() {
        return Err(invalid("metadata_key must not be empty"));
    }
    check_string(FIELD, key)?;
    if let Some(value) = &value {
        check_string(FIELD, value)?;
    }
    Ok(RunFilter::Metadata {
        key: key.to_owned(),
        value,
    })
}

fn feedback(
    key: &str,
    score: Option<ScoreCondition>,
    value: Option<ValueCondition>,
) -> Result<RunFilter, ValidationError> {
    if key.is_empty() {
        return Err(invalid("feedback_key must not be empty"));
    }
    check_string(FIELD, key)?;
    Ok(RunFilter::Feedback {
        key: key.to_owned(),
        score,
        value,
    })
}

/// The `(field, value)` arguments of a comparison call.
fn field_and_value<'a>(
    name: &str,
    args: &'a [Expr],
) -> Result<(&'a str, &'a ScalarValue), ValidationError> {
    match args {
        [Expr::Ident(field), Expr::Literal(value)] => Ok((field, value)),
        _ => Err(invalid(format!(
            "{} takes a field name and a value",
            quoted(name)
        ))),
    }
}

fn translate(expr: &Expr) -> Result<RunFilter, ValidationError> {
    let Expr::Call { name, args } = expr else {
        return Err(invalid("expected a function call such as eq(name, \"x\")"));
    };
    match name.as_str() {
        "and" if !args.is_empty() => translate_and(args),
        "or" if !args.is_empty() => Ok(RunFilter::Or(
            args.iter().map(translate).collect::<Result<_, _>>()?,
        )),
        "and" | "or" => Err(invalid(format!("{} needs an argument", quoted(name)))),
        "not" => match args.as_slice() {
            [inner] => Ok(RunFilter::Not(Box::new(translate(inner)?))),
            _ => Err(invalid("not takes one argument")),
        },
        "has" => match args.as_slice() {
            [Expr::Ident(field), Expr::Literal(ScalarValue::String(tag))] if field == "tags" => {
                check_string(FIELD, tag)?;
                Ok(RunFilter::HasTag(tag.clone()))
            }
            _ => Err(invalid("has takes tags and a string: has(tags, \"t\")")),
        },
        "search" => match args.as_slice() {
            [Expr::Literal(ScalarValue::String(text))] => {
                validate_search(FIELD, text)?;
                Ok(RunFilter::Search(text.clone()))
            }
            _ => Err(invalid("search takes one string")),
        },
        "in" => match args.as_slice() {
            [Expr::Ident(field), Expr::List(values)] => {
                let (run_field, values) = match (plain_field(field), field.as_str()) {
                    (Some(run_field), _) => (run_field, values.clone()),
                    (None, "latency") => (
                        RunField::LatencyMs,
                        values.iter().map(latency_ms).collect::<Result<_, _>>()?,
                    ),
                    _ => {
                        return Err(invalid(format!(
                            "in does not support the field {}",
                            quoted(field)
                        )));
                    }
                };
                membership(run_field, &values).map_err(under_filter)
            }
            _ => Err(invalid(
                "in takes a field name and a list: in(field, [...])",
            )),
        },
        op_name => match comparison_op(op_name) {
            Some(op) => {
                let (field, value) = field_and_value(op_name, args)?;
                comparison(op, field, value)
            }
            None => Err(invalid(format!("unsupported function {}", quoted(op_name)))),
        },
    }
}

/// `and(...)`, pairing `metadata_key` with `metadata_value` and
/// `feedback_key` with `feedback_score` and `feedback_value` comparisons
/// (each comparison is met by some feedback entry of the key).
fn translate_and(args: &[Expr]) -> Result<RunFilter, ValidationError> {
    let mut nodes = Vec::new();
    let mut metadata_keys = Vec::new();
    let mut metadata_values = Vec::new();
    let mut feedback_keys = Vec::new();
    let mut feedback_scores = Vec::new();
    let mut feedback_values = Vec::new();
    for arg in args {
        let pseudo = match arg {
            Expr::Call { name, args } => comparison_op(name).and_then(|op| match args.as_slice() {
                [Expr::Ident(field), Expr::Literal(value)]
                    if matches!(
                        field.as_str(),
                        "metadata_key"
                            | "metadata_value"
                            | "feedback_key"
                            | "feedback_score"
                            | "feedback_value"
                    ) =>
                {
                    Some((op, field.as_str(), value))
                }
                _ => None,
            }),
            _ => None,
        };
        match pseudo {
            Some((CompareOp::Eq, "metadata_key", ScalarValue::String(key))) => {
                metadata_keys.push(key.clone());
            }
            Some((CompareOp::Eq, "metadata_value", ScalarValue::String(value))) => {
                metadata_values.push(value.clone());
            }
            Some((CompareOp::Eq, "feedback_key", ScalarValue::String(key))) => {
                feedback_keys.push(key.clone());
            }
            Some((op, "feedback_score", value)) => {
                let score = match value {
                    ScalarValue::Number(n) => *n,
                    ScalarValue::Bool(b) => f64::from(u8::from(*b)),
                    _ => return Err(invalid("feedback_score takes a number or a boolean")),
                };
                feedback_scores.push(ScoreCondition { op, score });
            }
            Some((op, "feedback_value", value)) => {
                let condition = ValueCondition::new(op, value.clone()).map_err(|_| {
                    invalid("feedback_value takes eq or neq with a string, a number or a boolean")
                })?;
                feedback_values.push(condition);
            }
            Some((_, field, _)) => {
                return Err(invalid(format!("{} takes eq with a string", quoted(field))));
            }
            None => nodes.push(translate(arg)?),
        }
    }
    match (metadata_keys.as_slice(), metadata_values.as_slice()) {
        (_, []) => {
            for key in &metadata_keys {
                nodes.push(metadata(key, None)?);
            }
        }
        ([key], [value]) => nodes.push(metadata(key, Some(value.clone()))?),
        _ => {
            return Err(invalid(
                "metadata_value needs exactly one eq(metadata_key, ...) in the same and(...)",
            ));
        }
    }
    let conditions = feedback_scores.len() + feedback_values.len();
    match (feedback_keys.as_slice(), conditions) {
        (_, 0) => {
            for key in &feedback_keys {
                nodes.push(feedback(key, None, None)?);
            }
        }
        ([key], _) => {
            for score in feedback_scores {
                nodes.push(feedback(key, Some(score), None)?);
            }
            for value in feedback_values {
                nodes.push(feedback(key, None, Some(value))?);
            }
        }
        _ => {
            return Err(invalid(
                "feedback_score and feedback_value need exactly one eq(feedback_key, ...) \
                 in the same and(...)",
            ));
        }
    }
    if nodes.len() == 1 {
        Ok(nodes.remove(0))
    } else {
        Ok(RunFilter::And(nodes))
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use serde_json::json;

    use super::*;

    fn ast(value: serde_json::Value) -> RunFilter {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn comparisons_map_to_the_ast() {
        assert_eq!(
            parse(r#"and(eq(run_type, "llm"), gt(latency, 2))"#).unwrap(),
            ast(json!({"op": "and", "filters": [
                {"op": "eq", "field": "run_type", "value": "llm"},
                {"op": "gt", "field": "latency_ms", "value": 2000.0},
            ]}))
        );
        assert_eq!(
            parse("eq(name, 'it''s')").unwrap_err().field,
            "filter",
            "two adjacent strings are not a value"
        );
        assert_eq!(
            parse(r#"neq(name, "a \"quoted\" name")"#).unwrap(),
            ast(json!({"op": "neq", "field": "name", "value": "a \"quoted\" name"}))
        );
        assert_eq!(
            parse("gte(start_time, \"2023-07-15T12:34:56Z\")").unwrap(),
            ast(json!({"op": "gte", "field": "start_time", "value": "2023-07-15T12:34:56Z"}))
        );
        assert_eq!(
            parse("lt(total_cost, 1.5e-3)").unwrap(),
            ast(json!({"op": "lt", "field": "total_cost", "value": 0.0015}))
        );
        assert_eq!(
            parse("eq(is_root, true)").unwrap(),
            ast(json!({"op": "eq", "field": "is_root", "value": true}))
        );
        assert_eq!(
            parse("eq(id, \"01a17e76-9c64-738e-9cc4-e33934b7a2de\")").unwrap(),
            ast(
                json!({"op": "eq", "field": "id", "value": "01a17e76-9c64-738e-9cc4-e33934b7a2de"})
            )
        );
        assert_eq!(
            parse("in(run_type, [\"llm\", 'chain'])").unwrap(),
            ast(json!({"op": "in", "field": "run_type", "values": ["llm", "chain"]}))
        );
        assert_eq!(
            parse("in(latency, [1, null])").unwrap(),
            ast(json!({"op": "in", "field": "latency_ms", "values": [1000.0, null]}))
        );
        assert_eq!(
            parse("not(has(tags, \"beta\"))").unwrap(),
            ast(json!({"op": "not", "filter": {"op": "has_tag", "tag": "beta"}}))
        );
        assert_eq!(
            parse("search(\"refund\")").unwrap(),
            ast(json!({"op": "search", "query": "refund"}))
        );
        assert_eq!(
            parse("or(eq(status, \"error\"), eq(thread_id, \"t1\"))").unwrap(),
            ast(json!({"op": "or", "filters": [
                {"op": "eq", "field": "status", "value": "error"},
                {"op": "eq", "field": "thread_id", "value": "t1"},
            ]}))
        );
    }

    #[test]
    fn error_tests_failure_or_compares_the_message() {
        let failed = ast(json!({"op": "exists", "field": "error"}));
        let ok = ast(json!({"op": "not_exists", "field": "error"}));
        assert_eq!(parse("neq(error, null)").unwrap(), failed);
        assert_eq!(parse("eq(error, true)").unwrap(), failed);
        assert_eq!(parse("neq(error, false)").unwrap(), failed);
        assert_eq!(parse("eq(error, null)").unwrap(), ok);
        assert_eq!(parse("eq(error, false)").unwrap(), ok);
        assert_eq!(parse("neq(error, true)").unwrap(), ok);
        assert_eq!(
            parse("eq(error, \"Boom\")").unwrap(),
            ast(json!({"op": "eq", "field": "error", "value": "\"Boom\""}))
        );
        assert!(parse("gt(error, 1)").is_err());
    }

    #[test]
    fn metadata_and_feedback_pair_within_and() {
        assert_eq!(
            parse(r#"and(eq(metadata_key, "user"), eq(metadata_value, "u1"))"#).unwrap(),
            ast(json!({"op": "metadata", "key": "user", "value": "u1"}))
        );
        assert_eq!(
            parse(r#"eq(metadata_key, "user")"#).unwrap(),
            ast(json!({"op": "metadata", "key": "user"}))
        );
        assert_eq!(
            parse(r#"and(eq(feedback_key, "q"), gte(feedback_score, 0.5), eq(name, "x"))"#)
                .unwrap(),
            ast(json!({"op": "and", "filters": [
                {"op": "eq", "field": "name", "value": "x"},
                {"op": "feedback", "key": "q", "score_op": "gte", "score": 0.5},
            ]}))
        );
        assert_eq!(
            parse(r#"and(eq(feedback_key, "q"), eq(feedback_score, true))"#).unwrap(),
            ast(json!({"op": "feedback", "key": "q", "score_op": "eq", "score": 1.0}))
        );
        assert_eq!(
            parse(r#"eq(feedback_key, "q")"#).unwrap(),
            ast(json!({"op": "feedback", "key": "q"}))
        );
        assert_eq!(
            parse(r#"and(eq(feedback_key, "verdict"), eq(feedback_value, "pass"))"#).unwrap(),
            ast(json!({"op": "feedback", "key": "verdict", "value_op": "eq", "value": "pass"}))
        );
        assert_eq!(
            parse(r#"and(eq(feedback_key, "v"), lt(feedback_score, 1), neq(feedback_value, 2))"#)
                .unwrap(),
            ast(json!({"op": "and", "filters": [
                {"op": "feedback", "key": "v", "score_op": "lt", "score": 1.0},
                {"op": "feedback", "key": "v", "value_op": "neq", "value": 2.0},
            ]}))
        );
        for bad in [
            r#"eq(feedback_value, "pass")"#,
            r#"and(eq(feedback_key, "v"), gt(feedback_value, "a"))"#,
            r#"and(eq(feedback_key, "v"), eq(feedback_value, null))"#,
            r#"and(eq(feedback_key, "a"), eq(feedback_key, "b"), eq(feedback_value, "x"))"#,
            r#"eq(metadata_value, "v")"#,
            "gt(feedback_score, 1)",
            r#"and(eq(metadata_key, "a"), eq(metadata_key, "b"), eq(metadata_value, "v"))"#,
            r#"and(eq(feedback_key, "a"), eq(feedback_key, "b"), gt(feedback_score, 1))"#,
            r#"and(neq(metadata_key, "a"))"#,
            r#"and(eq(feedback_key, "a"), gt(feedback_score, "x"))"#,
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn unsupported_parts_are_named_and_values_are_not_echoed() {
        let err = parse(r#"eq(secret_field, "hunter2")"#).unwrap_err();
        assert_eq!(err.field, "filter");
        assert!(err.message.contains("`secret_field`"), "{}", err.message);
        assert!(!err.to_string().contains("hunter2"));
        let err = parse("trace_filter(x)").unwrap_err();
        assert!(err.message.contains("`trace_filter`"), "{}", err.message);
        let err = parse("eq(name, 'x', 'y')").unwrap_err();
        assert!(err.message.contains("`eq`"), "{}", err.message);
        assert!(parse("eq(tags, \"x\")").is_err());
        assert!(parse("has(name, \"x\")").is_err());
    }

    #[test]
    fn malformed_text_is_refused() {
        for bad in [
            "",
            "eq(name",
            "eq(name, \"x\"",
            "eq(name, \"x\"))",
            "and()",
            "name",
            "\"x\"",
            "eq(name, \"unterminated)",
            "eq(name, @)",
            "eq(latency, 1e999)",
            "eq(latency, --1)",
            "eq(name, [1, eq(a, 1)])",
            "eq(run_type, \"llm\") eq(name, \"x\")",
            "gt(status, \"error\")",
            "eq(start_time, \"yesterday\")",
            "eq(total_tokens, \"many\")",
            "search(\"...\")",
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
        assert!(parse(&"x".repeat(MAX_FILTER_TEXT_LEN + 1)).is_err());
        let deep = format!(
            "{}eq(name, \"x\"){}",
            "not(".repeat(1_000),
            ")".repeat(1_000)
        );
        assert!(parse(&deep).is_err());
    }

    #[test]
    fn text_may_fill_the_length_limit_exactly() {
        let head = r#"eq(name, "x")"#;
        let exact = format!("{head}{}", " ".repeat(16_384 - head.len()));
        assert_eq!(
            parse(&exact).unwrap(),
            ast(json!({"op": "eq", "field": "name", "value": "x"}))
        );
        let over = format!("{exact} ");
        let refused = parse(&over).unwrap_err();
        assert_eq!(refused.field, "filter");
        assert_eq!(refused.message, "must be at most 16384 bytes");
    }

    #[test]
    fn numbers_take_a_sign_and_an_exponent() {
        for (text, number) in [
            ("gt(total_cost, -1)", -1.0),
            ("gt(total_cost, +1)", 1.0),
            ("gt(total_cost, 2e+3)", 2000.0),
            ("gt(total_cost, 2E+3)", 2000.0),
            ("gt(total_cost, 2E-3)", 0.002),
        ] {
            assert_eq!(
                parse(text).unwrap(),
                ast(json!({"op": "gt", "field": "total_cost", "value": number})),
                "{text}"
            );
        }
    }

    #[test]
    fn a_sign_inside_a_number_starts_another_token() {
        let refused = parse("eq(latency, 1-2)").unwrap_err();
        assert_eq!(refused.message, "expected `,` or `)`");
    }

    #[test]
    fn a_parenthesized_expression_must_close_with_a_parenthesis() {
        assert_eq!(
            parse(r#"(eq(name, "x"))"#).unwrap(),
            ast(json!({"op": "eq", "field": "name", "value": "x"}))
        );
        for bad in [
            r#"(eq(name, "x")]"#,
            r#"(eq(name, "x"),"#,
            r#"(eq(name, "x")"#,
        ] {
            let refused = parse(bad).unwrap_err();
            assert_eq!(refused.message, "expected `)`", "{bad}");
        }
    }

    #[test]
    fn expressions_may_nest_to_the_depth_limit_exactly() {
        let nest = |levels: usize| {
            format!(
                "{}eq(name, \"x\"){}",
                "not(".repeat(levels),
                ")".repeat(levels)
            )
        };
        // Thirty-one `not`s put eq's arguments at level 32, the deepest allowed.
        assert!(parse(&nest(31)).is_ok());
        let refused = parse(&nest(32)).unwrap_err();
        assert_eq!(refused.message, "must be at most 32 levels deep");
    }

    #[test]
    fn empty_calls_and_lists_are_refused_for_what_they_are() {
        for name in ["and", "or"] {
            let refused = parse(&format!("{name}()")).unwrap_err();
            assert_eq!(refused.message, format!("`{name}` needs an argument"));
        }
        let refused = parse("in(name, [])").unwrap_err();
        assert_eq!(refused.field, "filter.values");
        assert_eq!(refused.message, "must not be empty");
    }

    #[test]
    fn lists_and_parentheses_count_towards_the_depth_limit() {
        let deep_lists = format!("eq(name, {})", "[".repeat(40));
        let deep_parentheses = "(".repeat(40);
        for text in [deep_lists, deep_parentheses] {
            assert_eq!(
                parse(&text).unwrap_err().message,
                "must be at most 32 levels deep",
                "{text}"
            );
        }
    }

    #[test]
    fn every_plain_field_compares_under_its_own_name() {
        let time = "2023-07-15T12:34:56Z";
        let id = "01a17e76-9c64-738e-9cc4-e33934b7a2de";
        for (field, text, value) in [
            ("end_time", format!("\"{time}\""), json!(time)),
            ("first_token_time", format!("\"{time}\""), json!(time)),
            ("prompt_tokens", "1".to_owned(), json!(1.0)),
            ("completion_tokens", "1".to_owned(), json!(1.0)),
            ("total_tokens", "1".to_owned(), json!(1.0)),
            ("prompt_cost", "0.5".to_owned(), json!(0.5)),
            ("completion_cost", "0.5".to_owned(), json!(0.5)),
            ("trace_id", format!("\"{id}\""), json!(id)),
            ("parent_run_id", format!("\"{id}\""), json!(id)),
            ("reference_example_id", format!("\"{id}\""), json!(id)),
        ] {
            assert_eq!(
                parse(&format!("eq({field}, {text})")).unwrap(),
                ast(json!({"op": "eq", "field": field, "value": value})),
                "{field}"
            );
        }
        assert_eq!(
            parse("lte(total_cost, 1)").unwrap(),
            ast(json!({"op": "lte", "field": "total_cost", "value": 1.0}))
        );
    }

    proptest! {
        #[test]
        fn arbitrary_text_never_panics(text in "[a-z_(),\\[\\] \"'0-9.eE+-]{0,200}") {
            let _ = parse(&text);
        }

        #[test]
        fn arbitrary_unicode_never_panics(text in "\\PC{0,100}") {
            let _ = parse(&text);
        }
    }
}
