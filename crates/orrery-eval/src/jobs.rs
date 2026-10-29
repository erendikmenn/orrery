//! `evaluate_run` jobs (`docs/architecture.md` section 5.4,
//! `docs/adr/0016-evaluator-revisions-rules-and-the-rule-scheduler.md`):
//! what the rule scheduler, the dry run and (later) the experiment runner
//! enqueue so that a worker evaluates one run with one evaluator.
//!
//! The job's payload names the run, its reference example, the evaluator
//! revision (or, for a dry run, carries the definition) and the evaluator
//! run the worker writes; its grants let its key read exactly that run,
//! example and revision, write that evaluator run's trace into the
//! `evaluators` project and the job's feedback on the run, and call the
//! judge's model through the LLM proxy within the credential's limits.

use orrery_core::evaluator::EvaluatorConfig;
use orrery_core::ids::{
    CredentialId, DatasetId, EvaluatorId, ExampleId, ProjectId, RuleId, RunId, TraceId,
};
use orrery_core::job::{
    EvaluatorGrant, ExampleGrant, JobGrants, JobKind, LlmGrant, Priority, ProjectGrant, RateLimit,
    TraceGrant,
};
use orrery_core::rule::EVALUATORS_PROJECT;
use orrery_core::run::RunSummary;
use orrery_core::time::Timestamp;
use orrery_meta::{EvaluatorRevision, ProviderCredential};
use orrery_queue::NewJob;
use serde_json::{Map, Value, json};

use crate::error::EvalError;

/// Leases an evaluation may have: retries of provider rate limits and
/// outages.
pub const MAX_ATTEMPTS: u32 = 5;
/// Leases a dry run may have: it is interactive, so it fails fast.
pub const DRY_RUN_ATTEMPTS: u32 = 2;

/// The rate limits a call of `model` with `credential` draws from: its
/// calls per minute, and its tokens per minute of that model.
pub fn credential_limits(credential: &ProviderCredential, model: &str) -> Vec<RateLimit> {
    let mut limits = Vec::new();
    if let Some(rpm) = credential.requests_per_minute {
        limits.push(RateLimit::requests(credential.id, rpm));
    }
    if let Some(tpm) = credential.tokens_per_minute {
        limits.push(RateLimit::tokens(credential.id, model, tpm));
    }
    limits
}

/// Where the evaluator's definition comes from.
#[derive(Clone, Debug, PartialEq)]
pub enum EvaluatorSource {
    /// A stored revision, which the worker reads with the job's key.
    Revision {
        /// The evaluator.
        evaluator_id: EvaluatorId,
        /// The revision.
        revision: u32,
    },
    /// A definition that is not stored (a dry run), carried in the payload.
    Inline,
}

/// The evaluator a job evaluates with.
#[derive(Clone, Debug, PartialEq)]
pub struct EvaluatorSpec {
    /// Where the definition comes from.
    pub source: EvaluatorSource,
    /// The evaluator's name (its runs' name).
    pub name: String,
    /// The definition.
    pub config: EvaluatorConfig,
    /// The feedback keys it writes.
    pub feedback_keys: Vec<String>,
    /// The credential id of an immutable revision. Keep the grant even
    /// if the credential was later deleted: the job fails through the
    /// proxy instead of preventing its parent target from completing.
    pub pinned_credential_id: Option<CredentialId>,
    /// A judge's live credential, for rate limits.
    pub credential: Option<ProviderCredential>,
}

impl EvaluatorSpec {
    /// A stored revision, with its credential (a judge's).
    pub fn of_revision(
        revision: &EvaluatorRevision,
        credential: Option<ProviderCredential>,
    ) -> Self {
        Self {
            source: EvaluatorSource::Revision {
                evaluator_id: revision.evaluator_id,
                revision: revision.revision,
            },
            name: revision.name.clone(),
            config: revision.config.clone(),
            feedback_keys: revision.feedback_keys.clone(),
            pinned_credential_id: revision.provider_credential_id,
            credential,
        }
    }

    /// The id the idempotency keys of its jobs name: the evaluator's, or
    /// `inline` for a definition that is not stored.
    pub fn key_id(&self) -> String {
        match &self.source {
            EvaluatorSource::Revision { evaluator_id, .. } => evaluator_id.to_string(),
            EvaluatorSource::Inline => "inline".to_owned(),
        }
    }

    /// The credential grant a judge needs. A missing live credential
    /// is still represented by the pinned id of a stored revision.
    fn llm(&self) -> Result<Option<(CredentialId, &str)>, EvalError> {
        match self.config.model() {
            None => Ok(None),
            Some(model) => self
                .pinned_credential_id
                .or_else(|| self.credential.as_ref().map(|c| c.id))
                .map(|id| Some((id, model)))
                .ok_or(EvalError::MissingCredential),
        }
    }
}

/// The reference example of a run (experiment runs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExampleRef {
    /// Its dataset.
    pub dataset_id: DatasetId,
    /// The example.
    pub example_id: ExampleId,
    /// The dataset version the experiment ran on.
    pub version: Option<i64>,
}

/// The run a job evaluates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TargetRun {
    /// The run.
    pub run_id: RunId,
    /// Its trace.
    pub trace_id: TraceId,
    /// Its project.
    pub project_id: ProjectId,
    /// Its start time.
    pub start_time: Timestamp,
    /// Its reference example.
    pub example: Option<ExampleRef>,
}

impl TargetRun {
    /// The target of `run`, with its example in `dataset` (at `version`)
    /// when it references one.
    pub fn of(run: &RunSummary, dataset: Option<(DatasetId, Option<i64>)>) -> Self {
        Self {
            run_id: run.id,
            trace_id: run.trace_id,
            project_id: run.project_id,
            start_time: run.start_time,
            example: run.reference_example_id.zip(dataset).map(
                |(example_id, (dataset_id, version))| ExampleRef {
                    dataset_id,
                    example_id,
                    version,
                },
            ),
        }
    }
}

/// Why a job is enqueued.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JobOrigin {
    /// The rule that enqueues it.
    pub rule_id: Option<RuleId>,
    /// The experiment its run belongs to.
    pub experiment_id: Option<ProjectId>,
    /// Its priority class.
    pub priority: Priority,
    /// A dry run: it writes no feedback and reports it in its result.
    pub dry_run: bool,
}

fn evaluator_payload(spec: &EvaluatorSpec) -> Result<Value, EvalError> {
    Ok(match &spec.source {
        EvaluatorSource::Revision {
            evaluator_id,
            revision,
        } => json!({"id": evaluator_id, "revision": revision}),
        // jsonb (the payload column) reorders object keys: the definition
        // travels as JSON text, so a judge's output properties keep their
        // order.
        EvaluatorSource::Inline => json!({
            "definition": {
                "name": spec.name,
                "kind": spec.config.kind().as_str(),
                "config_json": spec.config.config_json().map_err(|_| EvalError::Invalid(
                    "the evaluator definition does not serialize"
                ))?,
                "feedback_keys": spec.feedback_keys,
            }
        }),
    })
}

/// The `evaluate_run` job with `idempotency_key` that evaluates `target`
/// with `spec`.
pub fn evaluate_run(
    idempotency_key: String,
    spec: &EvaluatorSpec,
    target: &TargetRun,
    origin: &JobOrigin,
) -> Result<NewJob, EvalError> {
    let kind = JobKind::new(JobKind::EVALUATE_RUN)
        .map_err(|_| EvalError::Invalid("evaluate_run is not a job kind"))?;
    let evaluator_run = RunId::for_job(&idempotency_key);
    let llm = spec.llm()?;
    let mut payload = Map::new();
    payload.insert("evaluator".to_owned(), evaluator_payload(spec)?);
    payload.insert(
        "run".to_owned(),
        json!({
            "id": target.run_id,
            "trace_id": target.trace_id,
            "project_id": target.project_id,
            "start_time": target.start_time,
        }),
    );
    if let Some(example) = target.example {
        payload.insert(
            "example".to_owned(),
            json!({
                "dataset_id": example.dataset_id,
                "id": example.example_id,
                "version": example.version,
            }),
        );
    }
    payload.insert("evaluator_run_id".to_owned(), json!(evaluator_run));
    payload.insert("evaluators_project".to_owned(), json!(EVALUATORS_PROJECT));
    payload.insert("rule_id".to_owned(), json!(origin.rule_id));
    payload.insert("experiment_id".to_owned(), json!(origin.experiment_id));
    payload.insert("dry_run".to_owned(), json!(origin.dry_run));

    let grants = JobGrants {
        runs: vec![target.run_id],
        examples: target
            .example
            .map(|example| ExampleGrant {
                dataset_id: example.dataset_id,
                example_id: example.example_id,
            })
            .into_iter()
            .collect(),
        trace: Some(TraceGrant {
            trace_id: TraceId::from_uuid(evaluator_run.as_uuid()),
            project: ProjectGrant::Name(EVALUATORS_PROJECT.to_owned()),
            reference_example_id: None,
        }),
        feedback_runs: if origin.dry_run {
            Vec::new()
        } else {
            vec![target.run_id]
        },
        llm: llm.map(|(credential, model)| LlmGrant {
            credential_id: credential,
            model: model.to_owned(),
        }),
        evaluator: match spec.source {
            EvaluatorSource::Revision {
                evaluator_id,
                revision,
            } => Some(EvaluatorGrant {
                evaluator_id,
                revision,
            }),
            EvaluatorSource::Inline => None,
        },
        ..JobGrants::default()
    };

    let mut job = NewJob::new(kind, idempotency_key);
    job.payload = payload;
    job.grants = grants;
    job.priority = origin.priority;
    job.rate_limits = spec
        .credential
        .as_ref()
        .zip(spec.config.model())
        .map(|(credential, model)| credential_limits(credential, model))
        .unwrap_or_default();
    job.estimated_units = spec.config.estimated_tokens();
    job.max_attempts = if origin.dry_run {
        DRY_RUN_ATTEMPTS
    } else {
        MAX_ATTEMPTS
    };
    job.rule_id = origin.rule_id;
    job.experiment_id = origin.experiment_id;
    Ok(job)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use orrery_core::evaluator::CodeConfig;
    use orrery_core::ids::{CredentialId, WorkspaceId};

    use super::*;

    fn credential() -> ProviderCredential {
        ProviderCredential {
            id: CredentialId::new_v7(),
            workspace_id: WorkspaceId::new_v7(),
            name: "c".to_owned(),
            provider: "openai_compatible".to_owned(),
            base_url: "https://openrouter.ai/api/v1".to_owned(),
            default_model: None,
            extra_headers: BTreeMap::new(),
            requests_per_minute: Some(60),
            tokens_per_minute: Some(10_000),
            created_at: Timestamp::from_micros(0),
            updated_at: Timestamp::from_micros(0),
            last_used_at: None,
        }
    }

    fn judge() -> EvaluatorConfig {
        serde_json::from_value(json!({"kind": "llm_judge", "config": {
            "messages": [{"role": "user", "content": "{{outputs}}"}],
            "output_schema": {"type": "object", "properties": {"ok": {"type": "boolean"}}},
            "model": "m", "max_tokens": 100}}))
        .unwrap()
    }

    fn target(example: bool) -> TargetRun {
        TargetRun {
            run_id: RunId::new_v7(),
            trace_id: TraceId::new_v7(),
            project_id: ProjectId::new_v7(),
            start_time: Timestamp::from_micros(1_000_000),
            example: example.then(|| ExampleRef {
                dataset_id: DatasetId::new_v7(),
                example_id: ExampleId::new_v7(),
                version: Some(3),
            }),
        }
    }

    #[test]
    fn a_rule_job_names_its_revision_and_grants_only_what_it_needs() {
        let spec = EvaluatorSpec {
            source: EvaluatorSource::Revision {
                evaluator_id: EvaluatorId::new_v7(),
                revision: 4,
            },
            name: "judge".to_owned(),
            config: judge(),
            feedback_keys: vec!["ok".to_owned()],
            pinned_credential_id: None,
            credential: Some(credential()),
        };
        let target = target(true);
        let rule = RuleId::new_v7();
        let origin = JobOrigin {
            rule_id: Some(rule),
            experiment_id: Some(target.project_id),
            priority: Priority::Experiment,
            dry_run: false,
        };
        let key = orrery_core::rule::idempotency_key(rule, target.run_id, spec.key_id());
        let job = evaluate_run(key.clone(), &spec, &target, &origin).unwrap();
        assert_eq!(job.kind.as_str(), "evaluate_run");
        assert_eq!(job.payload["evaluator"]["revision"], 4);
        assert_eq!(job.payload["run"]["id"], json!(target.run_id));
        assert_eq!(job.payload["example"]["version"], 3);
        assert_eq!(job.payload["evaluator_run_id"], json!(RunId::for_job(&key)));
        assert_eq!(job.payload["dry_run"], false);
        assert!(job.grants.allows_run(target.run_id));
        assert!(job.grants.allows_feedback_on(target.run_id));
        let example = target.example.unwrap();
        assert!(
            job.grants
                .allows_example(example.dataset_id, example.example_id)
        );
        assert!(job.grants.allows_evaluator(
            match spec.source {
                EvaluatorSource::Revision { evaluator_id, .. } => evaluator_id,
                EvaluatorSource::Inline => panic!("inline"),
            },
            4
        ));
        assert_eq!(job.grants.trace_root(), Some(RunId::for_job(&key)));
        assert_eq!(job.grants.llm.as_ref().unwrap().model, "m");
        assert_eq!(job.rate_limits.len(), 2);
        assert_eq!(job.estimated_units, 2_148);
        assert_eq!(job.max_attempts, MAX_ATTEMPTS);
        assert_eq!(job.rule_id, Some(rule));
        assert_eq!(job.priority, Priority::Experiment);
    }

    #[test]
    fn a_dry_run_carries_its_definition_and_writes_no_feedback() {
        let spec = EvaluatorSpec {
            source: EvaluatorSource::Inline,
            name: "draft".to_owned(),
            config: EvaluatorConfig::Code(CodeConfig {
                source: "def evaluate(run, example): return {}".to_owned(),
                timeout_seconds: 5,
                memory_mb: 256,
            }),
            feedback_keys: vec!["k".to_owned()],
            pinned_credential_id: None,
            credential: None,
        };
        assert_eq!(spec.key_id(), "inline");
        let origin = JobOrigin {
            rule_id: None,
            experiment_id: None,
            priority: Priority::Interactive,
            dry_run: true,
        };
        let job = evaluate_run("dry:1".to_owned(), &spec, &target(false), &origin).unwrap();
        let definition = &job.payload["evaluator"]["definition"];
        assert_eq!(definition["kind"], "code");
        assert!(
            definition["config_json"]
                .as_str()
                .unwrap()
                .contains("evaluate")
        );
        assert!(job.payload.get("example").is_none());
        assert!(job.grants.feedback_runs.is_empty());
        assert!(job.grants.llm.is_none());
        assert!(job.grants.evaluator.is_none());
        assert!(job.rate_limits.is_empty());
        assert_eq!(job.max_attempts, DRY_RUN_ATTEMPTS);
    }

    #[test]
    fn a_judge_without_its_credential_is_refused() {
        let spec = EvaluatorSpec {
            source: EvaluatorSource::Inline,
            name: "judge".to_owned(),
            config: judge(),
            feedback_keys: vec!["ok".to_owned()],
            pinned_credential_id: None,
            credential: None,
        };
        let origin = JobOrigin {
            rule_id: None,
            experiment_id: None,
            priority: Priority::Interactive,
            dry_run: true,
        };
        assert!(matches!(
            evaluate_run("k".to_owned(), &spec, &target(false), &origin),
            Err(EvalError::MissingCredential)
        ));
    }
}
