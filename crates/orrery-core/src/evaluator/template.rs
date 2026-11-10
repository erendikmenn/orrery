//! Prompt templates of LLM-as-judge evaluators
//! (`docs/adr/0016-evaluator-revisions-rules-and-the-rule-scheduler.md`).
//!
//! A template is text with `{{ path }}` variables, mustache's variable tag
//! and nothing else: no sections, partials, comments or escaping. A path
//! is a root ([`Root`]) followed by `.`-separated keys; a key of digits
//! also indexes an array. Whitespace inside the braces is ignored. Text
//! outside tags is literal, including a lone `}}`.
//!
//! orrery checks templates when an evaluator is written; the Python
//! worker renders them for each run (`python/worker`), a string value as
//! it is and any other value as compact JSON, and treats a path without a
//! value as an evaluator error. Both follow the cases of
//! `docs/contracts/evaluator-templates.json`.

use crate::error::ValidationError;

/// The longest key of a path.
pub const MAX_SEGMENT_LEN: usize = 256;
/// The most keys of one path.
pub const MAX_PATH_DEPTH: usize = 16;
/// The most variables of one template.
pub const MAX_VARIABLES: usize = 256;

/// What a variable's path starts with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Root {
    /// The run's inputs.
    Inputs,
    /// The run's outputs.
    Outputs,
    /// The reference example's outputs.
    ReferenceOutputs,
    /// The run's metadata (`extra.metadata`).
    Metadata,
}

impl Root {
    /// Every root.
    pub const ALL: [Self; 4] = [
        Self::Inputs,
        Self::Outputs,
        Self::ReferenceOutputs,
        Self::Metadata,
    ];

    /// The root's name in a template.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Inputs => "inputs",
            Self::Outputs => "outputs",
            Self::ReferenceOutputs => "reference_outputs",
            Self::Metadata => "metadata",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|root| root.as_str() == text)
    }
}

/// A variable: a root and the keys below it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Variable {
    /// Where the path starts.
    pub root: Root,
    /// The keys below the root.
    pub keys: Vec<String>,
}

impl std::fmt::Display for Variable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.root.as_str())?;
        for key in &self.keys {
            write!(f, ".{key}")?;
        }
        Ok(())
    }
}

/// A piece of a parsed template.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Piece<'a> {
    /// Literal text.
    Text(&'a str),
    /// A variable.
    Variable(Variable),
}

fn invalid(message: impl Into<String>) -> ValidationError {
    ValidationError::new("", message)
}

/// Parses the inside of a tag (between `{{` and `}}`).
fn variable(tag: &str) -> Result<Variable, ValidationError> {
    let path = tag.trim();
    if path.is_empty() {
        return Err(invalid("has an empty {{ }} variable"));
    }
    if path
        .chars()
        .any(|c| c.is_whitespace() || c == '{' || c == '}')
    {
        return Err(invalid(
            "has a {{ }} variable that is not a path (no spaces or braces inside one)",
        ));
    }
    let mut keys = path.split('.');
    let root_text = keys.next().unwrap_or_default();
    let root = Root::parse(root_text).ok_or_else(|| {
        invalid("has a {{ }} variable that does not start with inputs, outputs, reference_outputs or metadata")
    })?;
    let keys: Vec<String> = keys.map(str::to_owned).collect();
    if keys.iter().any(String::is_empty) {
        return Err(invalid("has a {{ }} variable with an empty key"));
    }
    if keys.iter().any(|key| key.len() > MAX_SEGMENT_LEN) {
        return Err(invalid(format!(
            "has a {{{{ }}}} variable with a key longer than {MAX_SEGMENT_LEN} bytes"
        )));
    }
    if keys.len() > MAX_PATH_DEPTH {
        return Err(invalid(format!(
            "has a {{{{ }}}} variable deeper than {MAX_PATH_DEPTH} keys"
        )));
    }
    Ok(Variable { root, keys })
}

/// Parses `template` into text and variables.
pub fn parse(template: &str) -> Result<Vec<Piece<'_>>, ValidationError> {
    let mut pieces = Vec::new();
    let mut rest = template;
    let mut variables = 0_usize;
    while let Some(open) = rest.find("{{") {
        let (text, tag) = rest.split_at(open);
        if !text.is_empty() {
            pieces.push(Piece::Text(text));
        }
        let tag = tag.get(2..).unwrap_or_default();
        let close = tag
            .find("}}")
            .ok_or_else(|| invalid("has a {{ without a closing }}"))?;
        let (inner, after) = tag.split_at(close);
        pieces.push(Piece::Variable(variable(inner)?));
        variables += 1;
        if variables > MAX_VARIABLES {
            return Err(invalid(format!(
                "has more than {MAX_VARIABLES} {{{{ }}}} variables"
            )));
        }
        rest = after.get(2..).unwrap_or_default();
    }
    if !rest.is_empty() {
        pieces.push(Piece::Text(rest));
    }
    Ok(pieces)
}

/// The variables of `template`, in order (repeated ones repeated).
pub fn variables(template: &str) -> Result<Vec<Variable>, ValidationError> {
    Ok(parse(template)?
        .into_iter()
        .filter_map(|piece| match piece {
            Piece::Variable(variable) => Some(variable),
            Piece::Text(_) => None,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    /// The shared cases of `docs/contracts/evaluator-templates.json`
    /// (the Python worker's tests read the same file).
    fn cases() -> Value {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../docs/contracts/evaluator-templates.json"
        );
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn templates_parse_like_the_shared_cases() {
        let cases = cases();
        let parsing = cases["parse"].as_array().unwrap();
        assert!(parsing.len() > 10);
        for case in parsing {
            let template = case["template"].as_str().unwrap();
            let parsed = variables(template);
            match case.get("variables") {
                Some(expected) => {
                    let names: Vec<String> = parsed
                        .unwrap_or_else(|e| panic!("{template:?}: {e}"))
                        .iter()
                        .map(ToString::to_string)
                        .collect();
                    let expected: Vec<String> = expected
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|v| v.as_str().unwrap().to_owned())
                        .collect();
                    assert_eq!(names, expected, "{template:?}");
                }
                None => assert!(parsed.is_err(), "{template:?} parsed"),
            }
        }
    }

    #[test]
    fn text_and_variables_alternate() {
        let pieces = parse("Q: {{inputs.question}}\nA: {{ outputs }}!").unwrap();
        assert_eq!(pieces.len(), 5);
        assert_eq!(pieces[0], Piece::Text("Q: "));
        assert_eq!(
            pieces[1],
            Piece::Variable(Variable {
                root: Root::Inputs,
                keys: vec!["question".to_owned()],
            })
        );
        assert_eq!(pieces[4], Piece::Text("!"));
        assert_eq!(parse("").unwrap(), Vec::new());
        let many = "{{inputs}}".repeat(MAX_VARIABLES + 1);
        assert!(parse(&many).is_err());
        assert!(parse(&"{{inputs}}".repeat(MAX_VARIABLES)).is_ok());
    }

    #[test]
    fn keys_and_paths_end_at_their_limits() {
        let longest = "k".repeat(MAX_SEGMENT_LEN);
        assert!(parse(&format!("{{{{inputs.{longest}}}}}")).is_ok());
        assert!(parse(&format!("{{{{inputs.{longest}k}}}}")).is_err());
        let deepest = vec!["k"; MAX_PATH_DEPTH].join(".");
        assert!(parse(&format!("{{{{inputs.{deepest}}}}}")).is_ok());
        assert!(parse(&format!("{{{{inputs.{deepest}.k}}}}")).is_err());
    }
}
