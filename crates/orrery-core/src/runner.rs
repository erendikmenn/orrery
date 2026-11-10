//! orrery's experiment runner (`docs/adr/0017-orrery-s-experiment-runner.md`):
//! what an experiment runs (its target), how (repetitions, the
//! concurrency window, splits), the evaluator revisions it pins, the
//! idempotency keys and run ids of its items, and its state and progress.
//!
//! The target kind is an open enumeration: v1 runs one chat completion
//! per item through the LLM proxy; an HTTP endpoint target comes later
//! as another variant.

use serde::{Deserialize, Serialize};

use crate::error::ValidationError;
use crate::evaluator::template::{self, Root};
use crate::evaluator::{
    DEFAULT_MAX_TOKENS, MAX_COMPLETION_TOKENS, MAX_MESSAGES, MAX_MODEL_LEN, MAX_TEMPLATE_BYTES,
    MessageRole, MessageTemplate,
};
use crate::ids::{CredentialId, EvaluatorId, ExampleId, ProjectId, RunId};
use crate::job::JobStatus;
use crate::time::Timestamp;

/// The most evaluators an experiment runs on its target runs.
pub const MAX_EVALUATORS: usize = 10;
/// The most runs per example.
pub const MAX_REPETITIONS: u32 = 10;
/// The largest concurrency window.
pub const MAX_CONCURRENCY: u32 = 100;
/// The concurrency window of an experiment that sets none.
pub const DEFAULT_CONCURRENCY: u32 = 10;
/// The most stop sequences of a chat target.
pub const MAX_STOP_SEQUENCES: usize = 4;
/// The longest stop sequence.
pub const MAX_STOP_BYTES: usize = 256;
/// The metadata key of target runs: the job that wrote them. Unlike
/// [`crate::rule::JOB_METADATA_KEY`], rules evaluate runs that carry it.
pub const TARGET_JOB_METADATA_KEY: &str = "orrery_target_job_id";
/// The longest experiment name (a project name).
pub const MAX_NAME_LEN: usize = 1_024;

/// A chat completion target: the messages (templates over the example's
/// `inputs` and `metadata`), the model of a provider credential and the
/// call's parameters.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatTarget {
    /// The provider credential the call uses (through the LLM proxy).
    pub provider_credential_id: CredentialId,
    /// The model.
    pub model: String,
    /// The messages, contents with `{{ path }}` variables.
    pub messages: Vec<MessageTemplate>,
    /// Sampling temperature.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "crate::json::deserialize_optional_f64")]
    pub temperature: Option<f64>,
    /// Nucleus sampling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "crate::json::deserialize_optional_f64")]
    pub top_p: Option<f64>,
    /// The completion limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    /// A sampling seed (providers that support one).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<i64>,
    /// Stop sequences.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop: Option<Vec<String>>,
}

impl ChatTarget {
    fn validate(&self) -> Result<(), ValidationError> {
        if self.model.trim().is_empty()
            || self.model.len() > MAX_MODEL_LEN
            || self.model.chars().any(char::is_control)
        {
            return Err(ValidationError::new(
                "model",
                format!("must be 1 to {MAX_MODEL_LEN} bytes without control characters"),
            ));
        }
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
            let variables = template::variables(&message.content).map_err(|e| e.within(&field))?;
            if variables
                .iter()
                .any(|v| !matches!(v.root, Root::Inputs | Root::Metadata))
            {
                return Err(ValidationError::new(
                    field,
                    "may only read the example's inputs and metadata ({{ inputs.<key> }}, {{ metadata.<key> }})",
                ));
            }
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
        if let Some(temperature) = self.temperature
            && !(temperature.is_finite() && (0.0..=2.0).contains(&temperature))
        {
            return Err(ValidationError::new("temperature", "must be 0 to 2"));
        }
        if let Some(top_p) = self.top_p
            && !(top_p.is_finite() && top_p > 0.0 && top_p <= 1.0)
        {
            return Err(ValidationError::new(
                "top_p",
                "must be above 0 and at most 1",
            ));
        }
        if let Some(max) = self.max_tokens
            && !(1..=MAX_COMPLETION_TOKENS).contains(&max)
        {
            return Err(ValidationError::new(
                "max_tokens",
                format!("must be 1 to {MAX_COMPLETION_TOKENS}"),
            ));
        }
        if let Some(stop) = &self.stop {
            if stop.is_empty() || stop.len() > MAX_STOP_SEQUENCES {
                return Err(ValidationError::new(
                    "stop",
                    format!("must have 1 to {MAX_STOP_SEQUENCES} sequences"),
                ));
            }
            if stop
                .iter()
                .any(|s| s.is_empty() || s.len() > MAX_STOP_BYTES || s.contains('\0'))
            {
                return Err(ValidationError::new(
                    "stop",
                    format!("sequences must be 1 to {MAX_STOP_BYTES} bytes without NUL"),
                ));
            }
        }
        Ok(())
    }

    /// The completion limit of the call.
    pub fn completion_limit(&self) -> u32 {
        self.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS)
    }

    /// The tokens one call is estimated to use, for the rate limits
    /// (corrected with the actual usage): the templates (about four bytes
    /// a token), room for the example's values, and the completion limit.
    pub fn estimated_tokens(&self) -> u32 {
        let template: usize = self.messages.iter().map(|m| m.content.len()).sum();
        let prompt = u32::try_from(template / 4).unwrap_or(u32::MAX);
        prompt
            .saturating_add(1_024)
            .saturating_add(self.completion_limit())
    }
}

/// What an experiment runs per example and repetition.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ExperimentTarget {
    /// One chat completion through the LLM proxy.
    ChatCompletion(ChatTarget),
}

impl ExperimentTarget {
    /// The kind's name.
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::ChatCompletion(_) => "chat_completion",
        }
    }

    /// Checks the target (fields named under `target`).
    pub fn validate(&self) -> Result<(), ValidationError> {
        match self {
            Self::ChatCompletion(chat) => chat.validate(),
        }
        .map_err(|e| e.within("target"))
    }

    /// The credential and model a target calls.
    pub fn llm(&self) -> Option<(CredentialId, &str)> {
        match self {
            Self::ChatCompletion(chat) => Some((chat.provider_credential_id, chat.model.as_str())),
        }
    }

    /// The tokens one item is estimated to use.
    pub fn estimated_tokens(&self) -> u32 {
        match self {
            Self::ChatCompletion(chat) => chat.estimated_tokens(),
        }
    }

    /// The target as stored and carried by its jobs: JSON text.
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }
}

/// How an experiment runs its items.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunnerSettings {
    /// Runs per example.
    pub repetitions: u32,
    /// The most target jobs queued or leased at once.
    pub max_concurrency: u32,
    /// Only examples in at least one of these splits (all when `None`).
    pub splits: Option<Vec<String>>,
}

impl RunnerSettings {
    /// Checks the settings, with the splits normalized (duplicates
    /// dropped).
    pub fn validate(mut self) -> Result<Self, ValidationError> {
        if !(1..=MAX_REPETITIONS).contains(&self.repetitions) {
            return Err(ValidationError::new(
                "repetitions",
                format!("must be 1 to {MAX_REPETITIONS}"),
            ));
        }
        if !(1..=MAX_CONCURRENCY).contains(&self.max_concurrency) {
            return Err(ValidationError::new(
                "max_concurrency",
                format!("must be 1 to {MAX_CONCURRENCY}"),
            ));
        }
        if let Some(splits) = self.splits.take() {
            if splits.is_empty() {
                return Err(ValidationError::new(
                    "splits",
                    format!("must name 1 to {} splits", crate::dataset::MAX_SPLITS),
                ));
            }
            self.splits = Some(crate::dataset::normalize_splits("splits", splits)?);
        }
        Ok(self)
    }
}

/// An evaluator revision an experiment runs on its target runs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinnedEvaluator {
    /// The evaluator.
    pub evaluator_id: EvaluatorId,
    /// Its revision when the experiment was created.
    pub revision: u32,
    /// Its name then.
    pub name: String,
    /// The feedback keys it writes.
    pub feedback_keys: Vec<String>,
}

/// Checks the evaluators an experiment names: at most
/// [`MAX_EVALUATORS`], each once.
pub fn validate_evaluators(ids: &[EvaluatorId]) -> Result<(), ValidationError> {
    if ids.len() > MAX_EVALUATORS {
        return Err(ValidationError::new(
            "evaluator_ids",
            format!("must name at most {MAX_EVALUATORS} evaluators"),
        ));
    }
    for (i, id) in ids.iter().enumerate() {
        if ids.iter().take(i).any(|other| other == id) {
            return Err(ValidationError::new(
                format!("evaluator_ids[{i}]"),
                "is repeated",
            ));
        }
    }
    Ok(())
}

/// Checks an experiment's name (1 to [`MAX_NAME_LEN`] bytes, not blank,
/// no NUL).
pub fn validate_name(name: &str) -> Result<(), ValidationError> {
    if name.trim().is_empty() || name.len() > MAX_NAME_LEN || name.contains('\0') {
        return Err(ValidationError::new(
            "name",
            format!("must be 1 to {MAX_NAME_LEN} bytes, not blank, without NUL"),
        ));
    }
    Ok(())
}

/// The name of an experiment that names none: the dataset's name (cut
/// to fit) and `suffix`.
pub fn default_name(dataset_name: &str, suffix: &str) -> String {
    let room = MAX_NAME_LEN.saturating_sub(suffix.len() + 1);
    let mut end = dataset_name.len().min(room);
    while !dataset_name.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}-{suffix}", dataset_name.get(..end).unwrap_or_default())
}

/// One run an experiment plans: an example of its version and a
/// repetition (from 1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Item {
    /// The example.
    pub example_id: ExampleId,
    /// The example's creation time (its place in the dataset's order).
    pub created_at: Timestamp,
    /// The repetition, from 1.
    pub repetition: u32,
}

/// The idempotency key of the target job of item (`example_id`,
/// `repetition`) of `experiment`.
pub fn target_job_key(experiment: ProjectId, example_id: ExampleId, repetition: u32) -> String {
    format!("experiment:{experiment}:example:{example_id}:rep:{repetition}")
}

/// The root run (and trace) of the target job with `key`.
pub fn target_run_id(key: &str) -> RunId {
    RunId::for_job(key)
}

/// The idempotency key of the job of `experiment`'s evaluator
/// `evaluator_id` on its target run `run_id`.
pub fn evaluation_job_key(
    experiment: ProjectId,
    run_id: RunId,
    evaluator_id: EvaluatorId,
) -> String {
    format!("experiment:{experiment}:run:{run_id}:evaluator:{evaluator_id}")
}

/// Where an experiment of orrery's runner is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunnerState {
    /// Items remain or its own jobs are queued or leased.
    Running,
    /// Every item ran and none of its own jobs is queued or leased.
    Finished,
    /// Cancelled by a user.
    Cancelled,
}

impl RunnerState {
    /// Every state.
    pub const ALL: [Self; 3] = [Self::Running, Self::Finished, Self::Cancelled];

    /// The stored and API name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Finished => "finished",
            Self::Cancelled => "cancelled",
        }
    }

    /// The state stored as `text`.
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|state| state.as_str() == text)
    }
}

/// Jobs by status.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct JobCounts {
    /// Queued.
    pub queued: u64,
    /// Leased.
    pub leased: u64,
    /// Succeeded.
    pub succeeded: u64,
    /// Failed.
    pub failed: u64,
    /// Cancelled.
    pub cancelled: u64,
}

impl JobCounts {
    /// Adds `n` jobs of `status`.
    pub fn add(&mut self, status: JobStatus, n: u64) {
        let slot = match status {
            JobStatus::Queued => &mut self.queued,
            JobStatus::Leased => &mut self.leased,
            JobStatus::Succeeded => &mut self.succeeded,
            JobStatus::Failed => &mut self.failed,
            JobStatus::Cancelled => &mut self.cancelled,
        };
        *slot = slot.saturating_add(n);
    }

    /// Queued or leased.
    pub const fn active(&self) -> u64 {
        self.queued.saturating_add(self.leased)
    }

    /// Every job.
    pub const fn total(&self) -> u64 {
        self.active()
            .saturating_add(self.succeeded)
            .saturating_add(self.failed)
            .saturating_add(self.cancelled)
    }
}

/// An experiment's own jobs by kind and status.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExperimentJobs {
    /// Its `run_experiment_target` jobs.
    pub targets: JobCounts,
    /// Its evaluators' `evaluate_run` jobs (not those of rules).
    pub evaluations: JobCounts,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn target(messages: &serde_json::Value) -> Result<ExperimentTarget, serde_json::Error> {
        serde_json::from_value(json!({
            "kind": "chat_completion",
            "provider_credential_id": CredentialId::new_v7(),
            "model": "m",
            "messages": messages,
        }))
    }

    #[test]
    fn a_chat_target_reads_the_examples_inputs_and_metadata() {
        let ok = target(&json!([
            {"role": "system", "content": "Answer as {{metadata.persona}}."},
            {"role": "user", "content": "{{ inputs.question }}"}
        ]))
        .unwrap();
        ok.validate().unwrap();
        assert_eq!(ok.kind(), "chat_completion");
        assert_eq!(ok.llm().unwrap().1, "m");
        let text = ok.to_json().unwrap();
        assert!(text.starts_with(r#"{"kind":"chat_completion""#), "{text}");
        assert_eq!(serde_json::from_str::<ExperimentTarget>(&text).unwrap(), ok);
        for content in ["{{outputs.answer}}", "{{reference_outputs}}", "{{inputs"] {
            let refused = target(&json!([{"role": "user", "content": content}])).unwrap();
            let err = refused.validate().unwrap_err();
            assert_eq!(err.field, "target.messages[0].content", "{content}");
        }
        let no_user = target(&json!([{"role": "system", "content": "x"}])).unwrap();
        assert_eq!(no_user.validate().unwrap_err().field, "target.messages");
    }

    #[test]
    fn unknown_kinds_and_fields_are_refused() {
        assert!(
            serde_json::from_value::<ExperimentTarget>(json!({
                "kind": "http", "url": "https://x"
            }))
            .is_err()
        );
        let mut body = json!({
            "kind": "chat_completion",
            "provider_credential_id": CredentialId::new_v7(),
            "model": "m",
            "messages": [{"role": "user", "content": "q"}],
            "response_format": {"type": "json_object"},
        });
        assert!(serde_json::from_value::<ExperimentTarget>(body.clone()).is_err());
        body.as_object_mut().unwrap().remove("response_format");
        assert!(serde_json::from_value::<ExperimentTarget>(body).is_ok());
    }

    #[test]
    fn fractional_sampling_parameters_decode_through_tagged_targets() {
        let body = format!(
            r#"{{"kind":"chat_completion","provider_credential_id":"{}","model":"m","messages":[{{"role":"user","content":"q"}}],"temperature":0.25,"top_p":0.75}}"#,
            CredentialId::new_v7()
        );
        let ExperimentTarget::ChatCompletion(target) = serde_json::from_str(&body).unwrap();
        assert_eq!(target.temperature, Some(0.25));
        assert_eq!(target.top_p, Some(0.75));
    }

    /// A change of a valid target that makes it invalid.
    type Change = fn(&mut ChatTarget);

    #[test]
    fn call_parameters_are_bounded() {
        let base = || match target(&json!([{"role": "user", "content": "q"}])).unwrap() {
            ExperimentTarget::ChatCompletion(chat) => chat,
        };
        let cases: [(Change, &str); 7] = [
            (|t| t.temperature = Some(2.5), "target.temperature"),
            (|t| t.top_p = Some(0.0), "target.top_p"),
            (|t| t.max_tokens = Some(0), "target.max_tokens"),
            (|t| t.stop = Some(Vec::new()), "target.stop"),
            (|t| t.stop = Some(vec![String::new()]), "target.stop"),
            (|t| t.model = " ".to_owned(), "target.model"),
            (|t| t.messages.clear(), "target.messages"),
        ];
        for (change, field) in cases {
            let mut chat = base();
            change(&mut chat);
            let err = ExperimentTarget::ChatCompletion(chat)
                .validate()
                .unwrap_err();
            assert_eq!(err.field, field);
        }
        let mut chat = base();
        chat.max_tokens = Some(100);
        assert_eq!(chat.estimated_tokens(), 1_124);
    }

    #[test]
    fn settings_and_evaluators_are_checked() {
        let settings = |repetitions, max_concurrency, splits| RunnerSettings {
            repetitions,
            max_concurrency,
            splits,
        };
        assert_eq!(
            settings(0, 1, None).validate().unwrap_err().field,
            "repetitions"
        );
        assert_eq!(
            settings(1, 101, None).validate().unwrap_err().field,
            "max_concurrency"
        );
        assert_eq!(
            settings(1, 1, Some(Vec::new()))
                .validate()
                .unwrap_err()
                .field,
            "splits"
        );
        let normalized = settings(2, 5, Some(vec!["a".into(), "a".into(), "b".into()]))
            .validate()
            .unwrap();
        assert_eq!(normalized.splits.unwrap(), ["a", "b"]);
        let id = EvaluatorId::new_v7();
        assert_eq!(
            validate_evaluators(&[id, id]).unwrap_err().field,
            "evaluator_ids[1]"
        );
        let many: Vec<EvaluatorId> = (0..=MAX_EVALUATORS)
            .map(|_| EvaluatorId::new_v7())
            .collect();
        assert!(validate_evaluators(&many).is_err());
    }

    #[test]
    fn keys_and_names_are_deterministic() {
        let experiment = ProjectId::new_v7();
        let example = ExampleId::new_v7();
        let key = target_job_key(experiment, example, 2);
        assert_eq!(
            key,
            format!("experiment:{experiment}:example:{example}:rep:2")
        );
        assert_eq!(target_run_id(&key), RunId::for_job(&key));
        let run = target_run_id(&key);
        let evaluator = EvaluatorId::new_v7();
        assert_eq!(
            evaluation_job_key(experiment, run, evaluator),
            format!("experiment:{experiment}:run:{run}:evaluator:{evaluator}")
        );
        assert_eq!(default_name("qa", "1a2b3c4d"), "qa-1a2b3c4d");
        let long = "é".repeat(600);
        let name = default_name(&long, "1a2b3c4d");
        assert!(name.len() <= MAX_NAME_LEN && name.ends_with("-1a2b3c4d"));
        validate_name(&name).unwrap();
        assert!(validate_name(" ").is_err());
    }

    #[test]
    fn counts_add_up() {
        let mut counts = JobCounts::default();
        counts.add(JobStatus::Queued, 2);
        counts.add(JobStatus::Leased, 1);
        counts.add(JobStatus::Failed, 4);
        assert_eq!(counts.active(), 3);
        assert_eq!(counts.total(), 7);
        for state in RunnerState::ALL {
            assert_eq!(RunnerState::parse(state.as_str()), Some(state));
        }
    }

    fn chat_with(change: impl FnOnce(&mut ChatTarget)) -> Result<(), ValidationError> {
        let ExperimentTarget::ChatCompletion(mut chat) =
            target(&json!([{"role": "user", "content": "q"}])).unwrap();
        change(&mut chat);
        ExperimentTarget::ChatCompletion(chat).validate()
    }

    #[test]
    fn a_chat_target_accepts_each_limit_exactly() {
        let allowed: [(&str, Change); 10] = [
            ("model", |t| t.model = "m".repeat(MAX_MODEL_LEN)),
            ("messages", |t| {
                let message = t.messages[0].clone();
                t.messages = vec![message; MAX_MESSAGES];
            }),
            ("bytes", |t| {
                t.messages[0].content = "x".repeat(MAX_TEMPLATE_BYTES);
            }),
            ("top_p one", |t| t.top_p = Some(1.0)),
            ("top_p fraction", |t| t.top_p = Some(0.5)),
            ("temperature", |t| t.temperature = Some(2.0)),
            ("stop one", |t| t.stop = Some(vec!["s".to_owned()])),
            ("stop most", |t| {
                t.stop = Some(vec!["s".to_owned(); MAX_STOP_SEQUENCES]);
            }),
            ("stop bytes", |t| {
                t.stop = Some(vec!["s".repeat(MAX_STOP_BYTES)]);
            }),
            ("max_tokens", |t| t.max_tokens = Some(MAX_COMPLETION_TOKENS)),
        ];
        for (case, change) in allowed {
            assert!(chat_with(change).is_ok(), "{case}");
        }
    }

    #[test]
    fn a_chat_target_refuses_one_past_each_limit() {
        let refused: [(Change, &str); 7] = [
            (|t| t.model = "m".repeat(MAX_MODEL_LEN + 1), "target.model"),
            (
                |t| {
                    let message = t.messages[0].clone();
                    t.messages = vec![message; MAX_MESSAGES + 1];
                },
                "target.messages",
            ),
            (
                |t| t.messages[0].content = "x".repeat(MAX_TEMPLATE_BYTES + 1),
                "target.messages",
            ),
            (|t| t.top_p = Some(1.5), "target.top_p"),
            (
                |t| t.stop = Some(vec!["s".to_owned(); MAX_STOP_SEQUENCES + 1]),
                "target.stop",
            ),
            (
                |t| t.stop = Some(vec!["s".repeat(MAX_STOP_BYTES + 1)]),
                "target.stop",
            ),
            (|t| t.stop = Some(vec!["a\0b".to_owned()]), "target.stop"),
        ];
        for (change, field) in refused {
            assert_eq!(chat_with(change).unwrap_err().field, field);
        }
    }

    #[test]
    fn evaluator_lists_names_and_estimates_hold_at_their_edges() {
        let ids: Vec<EvaluatorId> = (0..MAX_EVALUATORS).map(|_| EvaluatorId::new_v7()).collect();
        assert!(validate_evaluators(&ids).is_ok());
        assert!(validate_name(&"n".repeat(MAX_NAME_LEN)).is_ok());
        assert!(validate_name(&"n".repeat(MAX_NAME_LEN + 1)).is_err());
        assert!(validate_name("a\0b").is_err());
        assert!(validate_name(" ").is_err());
        let ExperimentTarget::ChatCompletion(mut chat) =
            target(&json!([{"role": "user", "content": "q"}])).unwrap();
        chat.max_tokens = Some(100);
        assert_eq!(
            ExperimentTarget::ChatCompletion(chat).estimated_tokens(),
            1_124
        );
    }
}
