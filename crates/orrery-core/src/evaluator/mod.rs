//! Evaluators (`docs/architecture.md` section 10,
//! `docs/adr/0016-evaluator-revisions-rules-and-the-rule-scheduler.md`):
//! what they are made of and the checks of a definition before it is
//! stored.
//!
//! An evaluator is an LLM-as-judge (prompt templates, an output schema
//! whose properties become feedback keys, a model of a provider
//! credential) or Python code (`evaluate(run, example)`, limits). Its
//! definition is versioned: every write is a new revision, and jobs name
//! the revision they evaluate with. The kind is an open enumeration:
//! decision evaluators (section 16.2) come as another kind with their own
//! configuration.

pub mod schema;
pub mod template;

use serde::{Deserialize, Serialize};

use crate::error::ValidationError;
use crate::feedback::MAX_KEY_LEN;

pub use schema::{OutputSchema, PropertySchema, PropertyType};

/// The longest evaluator name.
pub const MAX_NAME_LEN: usize = 256;
/// The longest evaluator description.
pub const MAX_DESCRIPTION_LEN: usize = 4_096;
/// The most messages of a judge's prompt.
pub const MAX_MESSAGES: usize = 50;
/// The most bytes of a judge's message templates together.
pub const MAX_TEMPLATE_BYTES: usize = 64 * 1024;
/// The most bytes of a code evaluator's source.
pub const MAX_SOURCE_BYTES: usize = 64 * 1024;
/// The most feedback keys an evaluator writes.
pub const MAX_FEEDBACK_KEYS: usize = 20;
/// The longest model name.
pub const MAX_MODEL_LEN: usize = 256;
/// The largest completion a judge may ask for.
pub const MAX_COMPLETION_TOKENS: u32 = 16_384;
/// The completion limit of a judge that sets none.
pub const DEFAULT_MAX_TOKENS: u32 = 1_024;
/// The shortest and longest time limit of a code evaluator, in seconds.
pub const TIMEOUT_SECONDS: (u32, u32) = (1, 300);
/// A code evaluator's time limit when it sets none.
pub const DEFAULT_TIMEOUT_SECONDS: u32 = 30;
/// The smallest and largest memory limit of a code evaluator, in MiB.
pub const MEMORY_MB: (u32, u32) = (64, 4_096);
/// A code evaluator's memory limit when it sets none.
pub const DEFAULT_MEMORY_MB: u32 = 512;

/// What kind of evaluator it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvaluatorKind {
    /// An LLM-as-judge.
    LlmJudge,
    /// Python code.
    Code,
}

impl EvaluatorKind {
    /// Every kind this version runs.
    pub const ALL: [Self; 2] = [Self::LlmJudge, Self::Code];

    /// The stored and API name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LlmJudge => "llm_judge",
            Self::Code => "code",
        }
    }

    /// The kind stored as `text`.
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == text)
    }
}

/// The role of a prompt message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageRole {
    /// Instructions.
    System,
    /// The user's turn.
    User,
    /// A prefilled answer.
    Assistant,
}

/// A prompt message whose content is a template
/// ([`template`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MessageTemplate {
    /// The role.
    pub role: MessageRole,
    /// The content, with `{{ path }}` variables.
    pub content: String,
}

/// How a judge asks for its JSON answer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResponseFormat {
    /// `response_format` `json_schema` (strict), falling back to
    /// `json_object` once when the provider refuses it.
    #[default]
    JsonSchema,
    /// `response_format` `json_object`, the schema in the instructions.
    JsonObject,
}

impl ResponseFormat {
    #[allow(clippy::trivially_copy_pass_by_ref)] // serde passes a reference
    const fn is_default(&self) -> bool {
        matches!(self, Self::JsonSchema)
    }
}

/// An LLM-as-judge.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LlmJudgeConfig {
    /// The prompt.
    pub messages: Vec<MessageTemplate>,
    /// The answer's schema: each property is a feedback key, except
    /// `comment_field`.
    pub output_schema: OutputSchema,
    /// A string property whose text is the comment of every feedback
    /// entry (the judge's reasoning) instead of a key of its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment_field: Option<String>,
    /// The model (of the evaluator's provider credential).
    pub model: String,
    /// Sampling temperature.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "crate::json::deserialize_optional_f64")]
    pub temperature: Option<f64>,
    /// The completion limit ([`DEFAULT_MAX_TOKENS`] when unset).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    /// How the JSON answer is asked for.
    #[serde(default, skip_serializing_if = "ResponseFormat::is_default")]
    pub response_format: ResponseFormat,
}

impl LlmJudgeConfig {
    fn validate(&self) -> Result<(), ValidationError> {
        if self.messages.is_empty() || self.messages.len() > MAX_MESSAGES {
            return Err(ValidationError::new(
                "messages",
                format!("must have 1 to {MAX_MESSAGES} messages"),
            ));
        }
        let mut bytes = 0_usize;
        for (i, message) in self.messages.iter().enumerate() {
            let field = format!("messages[{i}].content");
            if message.content.contains('\0') {
                return Err(ValidationError::new(field, "must not contain NUL"));
            }
            bytes = bytes.saturating_add(message.content.len());
            template::parse(&message.content).map_err(|e| e.within(&field))?;
        }
        if bytes > MAX_TEMPLATE_BYTES {
            return Err(ValidationError::new(
                "messages",
                format!("must hold at most {MAX_TEMPLATE_BYTES} bytes together"),
            ));
        }
        if !self.messages.iter().any(|m| m.role == MessageRole::User) {
            return Err(ValidationError::new("messages", "must have a user message"));
        }
        self.output_schema
            .validate()
            .map_err(|e| e.within("output_schema"))?;
        if let Some(field) = &self.comment_field {
            let property = self.output_schema.property(field).ok_or_else(|| {
                ValidationError::new("comment_field", "must name a property of the output schema")
            })?;
            if property.kind != PropertyType::String || property.values.is_some() {
                return Err(ValidationError::new(
                    "comment_field",
                    "must name a string property without an enum",
                ));
            }
            if self.output_schema.properties.len() < 2 {
                return Err(ValidationError::new(
                    "comment_field",
                    "leaves no property to score",
                ));
            }
        }
        if self.model.is_empty()
            || self.model.len() > MAX_MODEL_LEN
            || self.model.chars().any(char::is_control)
        {
            return Err(ValidationError::new(
                "model",
                format!("must be 1 to {MAX_MODEL_LEN} bytes without control characters"),
            ));
        }
        if let Some(temperature) = self.temperature
            && !(temperature.is_finite() && (0.0..=2.0).contains(&temperature))
        {
            return Err(ValidationError::new("temperature", "must be 0 to 2"));
        }
        if let Some(max) = self.max_tokens
            && !(1..=MAX_COMPLETION_TOKENS).contains(&max)
        {
            return Err(ValidationError::new(
                "max_tokens",
                format!("must be 1 to {MAX_COMPLETION_TOKENS}"),
            ));
        }
        Ok(())
    }

    /// The feedback keys of the answer: every property but the comment
    /// field, in order.
    pub fn feedback_keys(&self) -> Vec<String> {
        self.output_schema
            .names()
            .filter(|name| Some(*name) != self.comment_field.as_deref())
            .map(str::to_owned)
            .collect()
    }

    /// The completion limit of a call.
    pub fn completion_limit(&self) -> u32 {
        self.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS)
    }
}

const fn default_timeout() -> u32 {
    DEFAULT_TIMEOUT_SECONDS
}

const fn default_memory() -> u32 {
    DEFAULT_MEMORY_MB
}

/// A Python code evaluator.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CodeConfig {
    /// Source defining `evaluate(run, example) -> dict`.
    pub source: String,
    /// The wall-clock and CPU limit of one evaluation, in seconds.
    #[serde(default = "default_timeout")]
    pub timeout_seconds: u32,
    /// The address-space limit of the evaluating process, in MiB.
    #[serde(default = "default_memory")]
    pub memory_mb: u32,
}

impl CodeConfig {
    fn validate(&self) -> Result<(), ValidationError> {
        if self.source.trim().is_empty()
            || self.source.len() > MAX_SOURCE_BYTES
            || self.source.contains('\0')
        {
            return Err(ValidationError::new(
                "source",
                format!("must be 1 to {MAX_SOURCE_BYTES} bytes without NUL"),
            ));
        }
        if !defines_evaluate(&self.source) {
            return Err(ValidationError::new(
                "source",
                "must define a top-level function evaluate(run, example)",
            ));
        }
        if !(TIMEOUT_SECONDS.0..=TIMEOUT_SECONDS.1).contains(&self.timeout_seconds) {
            return Err(ValidationError::new(
                "timeout_seconds",
                format!("must be {} to {}", TIMEOUT_SECONDS.0, TIMEOUT_SECONDS.1),
            ));
        }
        if !(MEMORY_MB.0..=MEMORY_MB.1).contains(&self.memory_mb) {
            return Err(ValidationError::new(
                "memory_mb",
                format!("must be {} to {}", MEMORY_MB.0, MEMORY_MB.1),
            ));
        }
        Ok(())
    }
}

/// Whether `source` has a line `def evaluate(` at the top level (the
/// worker runs the source; this only catches a missing function early).
fn defines_evaluate(source: &str) -> bool {
    source.lines().any(|line| {
        line.strip_prefix("def")
            .filter(|rest| rest.starts_with(char::is_whitespace))
            .map(str::trim_start)
            .and_then(|rest| rest.strip_prefix("evaluate"))
            .is_some_and(|rest| rest.trim_start().starts_with('('))
    })
}

/// An evaluator's definition: its kind and configuration.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "config", rename_all = "snake_case")]
pub enum EvaluatorConfig {
    /// An LLM-as-judge.
    LlmJudge(LlmJudgeConfig),
    /// Python code.
    Code(CodeConfig),
}

impl EvaluatorConfig {
    /// The kind.
    pub const fn kind(&self) -> EvaluatorKind {
        match self {
            Self::LlmJudge(_) => EvaluatorKind::LlmJudge,
            Self::Code(_) => EvaluatorKind::Code,
        }
    }

    /// Checks the configuration (fields named under `config`).
    pub fn validate(&self) -> Result<(), ValidationError> {
        match self {
            Self::LlmJudge(judge) => judge.validate(),
            Self::Code(code) => code.validate(),
        }
        .map_err(|e| e.within("config"))
    }

    /// The model a judge calls.
    pub fn model(&self) -> Option<&str> {
        match self {
            Self::LlmJudge(judge) => Some(&judge.model),
            Self::Code(_) => None,
        }
    }

    /// The tokens one evaluation is estimated to use, for the rate limits
    /// (corrected with the actual usage after each call): the completion
    /// limit and a typical prompt.
    pub fn estimated_tokens(&self) -> u32 {
        match self {
            Self::LlmJudge(judge) => judge.completion_limit().saturating_add(2_048),
            Self::Code(_) => 0,
        }
    }

    /// The configuration as stored: JSON text, properties in order.
    pub fn config_json(&self) -> Result<String, serde_json::Error> {
        match self {
            Self::LlmJudge(judge) => serde_json::to_string(judge),
            Self::Code(code) => serde_json::to_string(code),
        }
    }

    /// The configuration of `kind` stored as `text`.
    pub fn from_stored(kind: EvaluatorKind, text: &str) -> Result<Self, serde_json::Error> {
        Ok(match kind {
            EvaluatorKind::LlmJudge => Self::LlmJudge(serde_json::from_str(text)?),
            EvaluatorKind::Code => Self::Code(serde_json::from_str(text)?),
        })
    }

    /// The feedback keys the evaluator writes: a judge's come from its
    /// output schema (`declared`, when given, must name the same keys);
    /// code declares 1 to [`MAX_FEEDBACK_KEYS`] of them.
    pub fn feedback_keys(&self, declared: &[String]) -> Result<Vec<String>, ValidationError> {
        match self {
            Self::LlmJudge(judge) => {
                let keys = judge.feedback_keys();
                let same = declared.is_empty()
                    || (declared.len() == keys.len() && keys.iter().all(|k| declared.contains(k)));
                if !same {
                    return Err(ValidationError::new(
                        "feedback_keys",
                        "must be the output schema's properties (or be left out)",
                    ));
                }
                Ok(keys)
            }
            Self::Code(_) => {
                if declared.is_empty() || declared.len() > MAX_FEEDBACK_KEYS {
                    return Err(ValidationError::new(
                        "feedback_keys",
                        format!(
                            "a code evaluator declares the 1 to {MAX_FEEDBACK_KEYS} keys it writes"
                        ),
                    ));
                }
                for (i, key) in declared.iter().enumerate() {
                    if key.is_empty() || key.len() > MAX_KEY_LEN || key.contains('\0') {
                        return Err(ValidationError::new(
                            format!("feedback_keys[{i}]"),
                            format!("must be 1 to {MAX_KEY_LEN} bytes without NUL"),
                        ));
                    }
                    if declared.iter().take(i).any(|other| other == key) {
                        return Err(ValidationError::new(
                            format!("feedback_keys[{i}]"),
                            "is repeated",
                        ));
                    }
                }
                Ok(declared.to_vec())
            }
        }
    }
}

/// Checks an evaluator's name (1 to [`MAX_NAME_LEN`] bytes, no control
/// characters) and description.
pub fn validate_name(name: &str, description: Option<&str>) -> Result<(), ValidationError> {
    if name.trim().is_empty() || name.len() > MAX_NAME_LEN || name.chars().any(char::is_control) {
        return Err(ValidationError::new(
            "name",
            format!("must be 1 to {MAX_NAME_LEN} bytes without control characters"),
        ));
    }
    if description.is_some_and(|d| d.len() > MAX_DESCRIPTION_LEN || d.contains('\0')) {
        return Err(ValidationError::new(
            "description",
            format!("must be at most {MAX_DESCRIPTION_LEN} bytes without NUL"),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn judge() -> serde_json::Value {
        json!({
            "kind": "llm_judge",
            "config": {
                "messages": [
                    {"role": "system", "content": "You grade answers."},
                    {"role": "user", "content": "Q: {{inputs.q}}\nA: {{outputs.a}}\nRef: {{reference_outputs.a}}"}
                ],
                "output_schema": {"type": "object", "properties": {
                    "reasoning": {"type": "string"},
                    "correct": {"type": "boolean"}
                }},
                "comment_field": "reasoning",
                "model": "anthropic/claude-haiku-5.5",
                "temperature": 0,
                "max_tokens": 200
            }
        })
    }

    #[test]
    fn a_judge_is_checked_and_derives_its_keys() {
        let config: EvaluatorConfig = serde_json::from_value(judge()).unwrap();
        config.validate().unwrap();
        assert_eq!(config.kind(), EvaluatorKind::LlmJudge);
        assert_eq!(config.model(), Some("anthropic/claude-haiku-5.5"));
        assert_eq!(config.feedback_keys(&[]).unwrap(), ["correct"]);
        assert_eq!(
            config.feedback_keys(&["correct".to_owned()]).unwrap(),
            ["correct"]
        );
        assert!(config.feedback_keys(&["other".to_owned()]).is_err());
        assert_eq!(config.estimated_tokens(), 2_248);
        let stored = config.config_json().unwrap();
        assert!(!stored.contains("response_format"), "{stored}");
        let back = EvaluatorConfig::from_stored(EvaluatorKind::LlmJudge, &stored).unwrap();
        assert_eq!(back, config);
    }

    #[test]
    fn a_definition_keeps_its_output_order_whatever_comes_first() {
        for text in [
            r#"{"kind": "llm_judge", "config": {"model": "m",
                "messages": [{"role": "user", "content": "x"}],
                "output_schema": {"type": "object", "properties": {
                    "zeta": {"type": "string"}, "alpha": {"type": "boolean"}}}}}"#,
            r#"{"config": {"model": "m",
                "messages": [{"role": "user", "content": "x"}],
                "output_schema": {"type": "object", "properties": {
                    "zeta": {"type": "string"}, "alpha": {"type": "boolean"}}}},
                "kind": "llm_judge"}"#,
        ] {
            let config: EvaluatorConfig = serde_json::from_str(text).unwrap();
            let EvaluatorConfig::LlmJudge(judge) = &config else {
                panic!("not a judge")
            };
            let names: Vec<&str> = judge.output_schema.names().collect();
            assert_eq!(names, ["zeta", "alpha"]);
        }
    }

    #[test]
    fn invalid_judges_name_the_field() {
        let cases = [
            ("/config/messages", json!([]), "config.messages"),
            (
                "/config/messages",
                json!([{"role": "user", "content": "{{input}}"}]),
                "config.messages[0].content",
            ),
            (
                "/config/messages",
                json!([{"role": "system", "content": "only instructions"}]),
                "config.messages",
            ),
            (
                "/config/comment_field",
                json!("missing"),
                "config.comment_field",
            ),
            (
                "/config/comment_field",
                json!("correct"),
                "config.comment_field",
            ),
            ("/config/model", json!(""), "config.model"),
            ("/config/temperature", json!(3), "config.temperature"),
            ("/config/max_tokens", json!(0), "config.max_tokens"),
        ];
        for (pointer, value, field) in cases {
            let mut definition = judge();
            *definition.pointer_mut(pointer).unwrap() = value;
            let config: EvaluatorConfig = serde_json::from_value(definition).unwrap();
            assert_eq!(config.validate().unwrap_err().field, field, "{pointer}");
        }
        let mut unknown = judge();
        unknown["config"]["temprature"] = json!(0);
        assert!(serde_json::from_value::<EvaluatorConfig>(unknown).is_err());
        let mut decision = judge();
        decision["kind"] = json!("decision");
        assert!(serde_json::from_value::<EvaluatorConfig>(decision).is_err());
    }

    #[test]
    fn code_needs_evaluate_limits_and_declared_keys() {
        let code = |source: &str| {
            EvaluatorConfig::Code(CodeConfig {
                source: source.to_owned(),
                timeout_seconds: DEFAULT_TIMEOUT_SECONDS,
                memory_mb: DEFAULT_MEMORY_MB,
            })
        };
        let good = code("import json\n\ndef evaluate(run, example):\n    return {}\n");
        good.validate().unwrap();
        assert_eq!(good.model(), None);
        assert_eq!(good.estimated_tokens(), 0);
        assert!(
            code("def  evaluate (run, example): pass")
                .validate()
                .is_ok()
        );
        for bad in [
            "",
            "   ",
            "def evaluated(run, example): pass",
            "    def evaluate(run, example): pass",
            "evaluate = lambda run, example: {}",
            "def evaluate(run, example):\0",
        ] {
            assert!(code(bad).validate().is_err(), "{bad:?}");
        }
        let parsed: EvaluatorConfig = serde_json::from_value(json!({
            "kind": "code", "config": {"source": "def evaluate(r, e): pass"}}))
        .unwrap();
        let EvaluatorConfig::Code(defaults) = &parsed else {
            panic!("not code")
        };
        assert_eq!(defaults.timeout_seconds, DEFAULT_TIMEOUT_SECONDS);
        assert_eq!(defaults.memory_mb, DEFAULT_MEMORY_MB);
        let mut slow = defaults.clone();
        slow.timeout_seconds = 301;
        assert!(EvaluatorConfig::Code(slow).validate().is_err());
        assert!(parsed.feedback_keys(&[]).is_err());
        assert!(
            parsed
                .feedback_keys(&["a".to_owned(), "a".to_owned()])
                .is_err()
        );
        assert_eq!(parsed.feedback_keys(&["a".to_owned()]).unwrap(), ["a"]);
    }

    #[test]
    fn names_and_kinds() {
        assert!(validate_name("judge", Some("grades")).is_ok());
        assert!(validate_name(" ", None).is_err());
        assert!(validate_name("a\nb", None).is_err());
        assert!(validate_name(&"x".repeat(257), None).is_err());
        for kind in EvaluatorKind::ALL {
            assert_eq!(EvaluatorKind::parse(kind.as_str()), Some(kind));
        }
        assert_eq!(EvaluatorKind::parse("decision"), None);
    }

    #[test]
    fn a_stored_judge_keeps_a_response_format_other_than_the_default() {
        let mut definition = judge();
        definition["config"]["response_format"] = json!("json_object");
        let config: EvaluatorConfig = serde_json::from_value(definition).unwrap();
        config.validate().unwrap();
        let stored = config.config_json().unwrap();
        assert!(
            stored.contains(r#""response_format":"json_object""#),
            "{stored}"
        );
        assert_eq!(
            EvaluatorConfig::from_stored(EvaluatorKind::LlmJudge, &stored).unwrap(),
            config
        );
    }

    #[test]
    fn a_comment_field_must_leave_a_property_to_score() {
        let mut definition = judge();
        definition["config"]["output_schema"] =
            json!({"type": "object", "properties": {"reasoning": {"type": "string"}}});
        let lone: EvaluatorConfig = serde_json::from_value(definition).unwrap();
        assert_eq!(lone.validate().unwrap_err().field, "config.comment_field");

        let mut definition = judge();
        definition["config"]["output_schema"]["properties"]["confidence"] =
            json!({"type": "number"});
        let three: EvaluatorConfig = serde_json::from_value(definition).unwrap();
        three.validate().unwrap();
        let mut keys = three.feedback_keys(&[]).unwrap();
        keys.sort();
        assert_eq!(keys, ["confidence", "correct"]);
    }

    #[test]
    fn declared_keys_end_at_their_limit_and_at_nul() {
        let code = EvaluatorConfig::Code(CodeConfig {
            source: "def evaluate(r, e): pass".to_owned(),
            timeout_seconds: DEFAULT_TIMEOUT_SECONDS,
            memory_mb: DEFAULT_MEMORY_MB,
        });
        let longest = "k".repeat(MAX_KEY_LEN);
        let keys = code.feedback_keys(std::slice::from_ref(&longest)).unwrap();
        assert_eq!(keys, std::slice::from_ref(&longest));
        for bad in [String::new(), "k\0".to_owned(), "k".repeat(MAX_KEY_LEN + 1)] {
            let error = code.feedback_keys(std::slice::from_ref(&bad)).unwrap_err();
            assert_eq!(error.field, "feedback_keys[0]", "{bad:?}");
        }
    }
}
