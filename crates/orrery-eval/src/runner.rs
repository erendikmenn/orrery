//! The bounded, transactional experiment runner (ADR 0017).
//! All SQL stays in the metadata and queue crates. Every mutation of a
//! runner takes its row lock before touching its jobs.

use orrery_core::ids::{ProjectId, RunId, TraceId, WorkspaceScope};
use orrery_core::job::{
    ExampleGrant, JobGrants, JobKind, LlmGrant, Priority, ProjectGrant, TraceGrant,
};
use orrery_core::runner::{self, Item, RunnerState};
use orrery_meta::{
    ExperimentRunners, MetaError, MetaStore, NewProject, NewRunner, Project, Projects,
    ProviderCredential, Runner, Transaction,
};
use orrery_queue::{
    Failure, Fence, Job, JobQueue, NewJob, QueueError, enqueue_with, experiment_stats_with,
};
use serde_json::{Value, json};

use crate::{
    EvalError,
    jobs::{self, EvaluatorSpec, ExampleRef, JobOrigin, TargetRun},
};

/// Stateless orchestration over shared stores; safe in several processes.
#[derive(Clone)]
pub struct ExperimentRunner {
    meta: MetaStore,
    queue: JobQueue,
}

/// The target job of one pinned item, including only that item's grants.
pub fn target_job(
    runner: &Runner,
    item: &Item,
    credential: Option<&ProviderCredential>,
) -> Result<NewJob, EvalError> {
    let key = runner::target_job_key(runner.project_id, item.example_id, item.repetition);
    let run_id = runner::target_run_id(&key);
    let mut job = NewJob::new(
        JobKind::new(JobKind::RUN_EXPERIMENT_TARGET)
            .map_err(|_| EvalError::Invalid("invalid target job kind"))?,
        key,
    );
    job.payload = json!({
        "target_json": runner.target.to_json().map_err(|_| EvalError::Invalid("invalid target"))?,
        "experiment_id": runner.project_id,
        "example": {"dataset_id": runner.dataset_id, "id": item.example_id, "version": runner.dataset_version},
        "repetition": item.repetition,
        "run_id": run_id,
    }).as_object().cloned().unwrap_or_default();
    let llm = runner.target.llm();
    job.grants = JobGrants {
        examples: vec![ExampleGrant {
            dataset_id: runner.dataset_id,
            example_id: item.example_id,
        }],
        trace: Some(TraceGrant {
            trace_id: TraceId::from_uuid(run_id.as_uuid()),
            project: ProjectGrant::Id(runner.project_id),
            reference_example_id: Some(item.example_id),
        }),
        llm: llm.map(|(credential_id, model)| LlmGrant {
            credential_id,
            model: model.to_owned(),
        }),
        ..JobGrants::default()
    };
    job.rate_limits = credential
        .zip(llm)
        .map(|(credential, (_, model))| jobs::credential_limits(credential, model))
        .unwrap_or_default();
    job.estimated_units = runner.target.estimated_tokens();
    job.priority = Priority::Experiment;
    job.experiment_id = Some(runner.project_id);
    job.runner_owned = true;
    job.max_attempts = jobs::MAX_ATTEMPTS;
    Ok(job)
}

impl ExperimentRunner {
    /// Uses the same pool as the queue so metadata and jobs commit together.
    pub const fn new(meta: MetaStore, queue: JobQueue) -> Self {
        Self { meta, queue }
    }

    async fn credential(&self, runner: &Runner) -> Result<Option<ProviderCredential>, EvalError> {
        match runner.target.llm() {
            Some((id, _)) => Ok(self
                .meta
                .provider_credentials()
                .get(&runner.scope(), id)
                .await?),
            None => Ok(None),
        }
    }

    /// Creates the project, configuration and first window atomically.
    /// Input validation and revision pinning belong to the API boundary.
    pub async fn create(
        &self,
        scope: &WorkspaceScope,
        project: NewProject,
        runner: &NewRunner,
    ) -> Result<Project, EvalError> {
        let credential = match runner.target.llm() {
            Some((id, _)) => self.meta.provider_credentials().get(scope, id).await?,
            None => None,
        };
        let mut tx = self.meta.pool().begin().await.map_err(MetaError::from)?;
        let project = Projects::create_with(&mut tx, scope, project).await?;
        if project.id != runner.project_id {
            return Err(EvalError::Invalid("runner and project ids differ"));
        }
        let runner = ExperimentRunners::create_with(&mut tx, scope, runner).await?;
        self.refill(&mut tx, &runner, credential.as_ref()).await?;
        tx.commit().await.map_err(MetaError::from)?;
        self.queue.wake();
        Ok(project)
    }

    async fn refill(
        &self,
        tx: &mut Transaction<'_>,
        runner: &Runner,
        credential: Option<&ProviderCredential>,
    ) -> Result<(), EvalError> {
        if runner.state != RunnerState::Running {
            return Ok(());
        }
        let scope = runner.scope();
        let counts = experiment_stats_with(tx, &scope, &[runner.project_id])
            .await?
            .remove(&runner.project_id)
            .unwrap_or_default();
        if !ExperimentRunners::dataset_live_with(tx, runner).await? {
            ExperimentRunners::advance_with(tx, &scope, runner.project_id, None, true).await?;
            if counts.targets.active() == 0 && counts.evaluations.active() == 0 {
                let abandoned = runner.planned_runs.saturating_sub(counts.targets.total());
                ExperimentRunners::abandon_with(tx, &scope, runner.project_id, abandoned).await?;
                ExperimentRunners::set_state_with(
                    tx,
                    &scope,
                    runner.project_id,
                    RunnerState::Finished,
                )
                .await?;
            }
            return Ok(());
        }
        let mut free = runner
            .max_concurrency
            .saturating_sub(u32::try_from(counts.targets.active()).unwrap_or(u32::MAX));
        let retried = if let Some(through) = runner.retry_requested_at {
            self.queue
                .retry_experiment_targets_with(tx, &scope, runner.project_id, through, free)
                .await?
        } else {
            0
        };
        free = free.saturating_sub(u32::try_from(retried).unwrap_or(u32::MAX));
        let (items, exhausted) = ExperimentRunners::next_items_with(tx, runner, free).await?;
        let jobs = items
            .iter()
            .map(|item| target_job(runner, item, credential))
            .collect::<Result<Vec<_>, _>>()?;
        enqueue_with(tx, &scope, &jobs).await?;
        ExperimentRunners::advance_with(tx, &scope, runner.project_id, items.last(), exhausted)
            .await?;
        if exhausted
            && jobs.is_empty()
            && retried == 0
            && counts.targets.active() == 0
            && counts.evaluations.active() == 0
        {
            ExperimentRunners::set_state_with(tx, &scope, runner.project_id, RunnerState::Finished)
                .await?;
        }
        Ok(())
    }

    fn limits(
        runner: &Runner,
        credential: Option<&ProviderCredential>,
        specs: &[EvaluatorSpec],
    ) -> Vec<orrery_core::job::RateLimit> {
        let mut limits = credential
            .zip(runner.target.llm())
            .map(|(credential, (_, model))| jobs::credential_limits(credential, model))
            .unwrap_or_default();
        for spec in specs {
            if let Some((credential, model)) = spec.credential.as_ref().zip(spec.config.model()) {
                limits.extend(jobs::credential_limits(credential, model));
            }
        }
        limits
    }

    async fn specifications(&self, runner: &Runner) -> Result<Vec<EvaluatorSpec>, EvalError> {
        let mut specs = Vec::with_capacity(runner.evaluators.len());
        for pinned in &runner.evaluators {
            let revision = self
                .meta
                .evaluators()
                .revision(&runner.scope(), pinned.evaluator_id, pinned.revision, true)
                .await?
                .ok_or(EvalError::MissingEvaluator)?;
            let credential = match revision.provider_credential_id {
                Some(id) => {
                    self.meta
                        .provider_credentials()
                        .get(&runner.scope(), id)
                        .await?
                }
                None => None,
            };
            specs.push(EvaluatorSpec::of_revision(&revision, credential));
        }
        Ok(specs)
    }

    async fn of_job(&self, job: &Job) -> Result<Option<Runner>, EvalError> {
        if !job.runner_owned {
            return Ok(None);
        }
        let Some(id) = job.experiment_id else {
            return Ok(None);
        };
        #[allow(clippy::disallowed_methods)]
        let scope = WorkspaceScope::new(job.workspace_id);
        Ok(self.meta.experiment_runners().get(&scope, id).await?)
    }

    /// Completes the fenced job. A target's evaluator jobs and refill are
    /// part of the same transaction; a lost lease cannot enqueue anything.
    pub async fn complete(&self, fence: &Fence, result: &Value) -> Result<Job, EvalError> {
        let job = self.queue.leased_job(fence).await?;
        let Some(runner) = self.of_job(&job).await? else {
            return Ok(self.queue.complete(fence, result).await?);
        };
        let target = job.kind.as_str() == JobKind::RUN_EXPERIMENT_TARGET;
        let specs = if target {
            self.specifications(&runner).await?
        } else {
            Vec::new()
        };
        let credential = self.credential(&runner).await?;
        let expected_run = runner::target_run_id(&job.idempotency_key);
        if target
            && result
                .get("run_id")
                .and_then(Value::as_str)
                .and_then(|id| id.parse::<RunId>().ok())
                != Some(expected_run)
        {
            return Err(EvalError::Invalid(
                "result.run_id must name the target job's run",
            ));
        }
        let mut tx = self.meta.pool().begin().await.map_err(MetaError::from)?;
        let locked = ExperimentRunners::lock_with(&mut tx, &runner.scope(), runner.project_id)
            .await?
            .ok_or(EvalError::Invalid("experiment runner disappeared"))?;
        self.queue
            .prepare_completion_with(
                &mut tx,
                &runner.scope(),
                fence,
                &Self::limits(&runner, credential.as_ref(), &specs),
            )
            .await?;
        let completed = self.queue.complete_with(&mut tx, fence, result).await?;
        if target
            && locked.state == RunnerState::Running
            && ExperimentRunners::dataset_live_with(&mut tx, &locked).await?
        {
            let example_id = job
                .payload
                .get("example")
                .and_then(|e| e.get("id"))
                .and_then(Value::as_str)
                .and_then(|id| id.parse().ok())
                .ok_or(EvalError::Invalid("target job has no example"))?;
            let target = TargetRun {
                run_id: expected_run,
                trace_id: TraceId::from_uuid(expected_run.as_uuid()),
                project_id: runner.project_id,
                start_time: job
                    .first_leased_at
                    .ok_or(EvalError::Invalid("target job has no first lease"))?,
                example: Some(ExampleRef {
                    dataset_id: runner.dataset_id,
                    example_id,
                    version: Some(runner.dataset_version),
                }),
            };
            let origin = JobOrigin {
                rule_id: None,
                experiment_id: Some(runner.project_id),
                priority: Priority::Experiment,
                dry_run: false,
            };
            let jobs = specs
                .iter()
                .zip(&runner.evaluators)
                .map(|(spec, pinned)| {
                    let mut job = jobs::evaluate_run(
                        runner::evaluation_job_key(
                            runner.project_id,
                            expected_run,
                            pinned.evaluator_id,
                        ),
                        spec,
                        &target,
                        &origin,
                    )?;
                    job.runner_owned = true;
                    Ok::<_, EvalError>(job)
                })
                .collect::<Result<Vec<_>, _>>()?;
            enqueue_with(&mut tx, &runner.scope(), &jobs).await?;
        }
        self.refill(&mut tx, &locked, credential.as_ref()).await?;
        tx.commit().await.map_err(MetaError::from)?;
        orrery_queue::record_outcome(completed.kind.metric_label(), "succeeded");
        self.queue.wake();
        Ok(completed)
    }

    /// Fails a fenced attempt and immediately refills a freed target slot.
    pub async fn fail(&self, fence: &Fence, failure: &Failure) -> Result<Job, EvalError> {
        let job = self.queue.leased_job(fence).await?;
        let Some(runner) = self.of_job(&job).await? else {
            return Ok(self.queue.fail(fence, failure).await?);
        };
        let credential = self.credential(&runner).await?;
        let mut tx = self.meta.pool().begin().await.map_err(MetaError::from)?;
        let locked = ExperimentRunners::lock_with(&mut tx, &runner.scope(), runner.project_id)
            .await?
            .ok_or(EvalError::Invalid("experiment runner disappeared"))?;
        self.queue
            .prepare_completion_with(
                &mut tx,
                &runner.scope(),
                fence,
                &Self::limits(&runner, credential.as_ref(), &[]),
            )
            .await?;
        let failed = self.queue.fail_with(&mut tx, fence, failure).await?;
        self.refill(&mut tx, &locked, credential.as_ref()).await?;
        tx.commit().await.map_err(MetaError::from)?;
        orrery_queue::record_outcome(
            failed.kind.metric_label(),
            if failed.status == orrery_core::job::JobStatus::Queued {
                "retried"
            } else {
                "failed"
            },
        );
        self.queue.wake();
        Ok(failed)
    }

    /// Cancels the runner and its own jobs. Rule jobs remain independent.
    pub async fn cancel(&self, scope: &WorkspaceScope, id: ProjectId) -> Result<(), EvalError> {
        let mut tx = self.meta.pool().begin().await.map_err(MetaError::from)?;
        let runner = ExperimentRunners::lock_with(&mut tx, scope, id)
            .await?
            .ok_or(QueueError::Conflict(
                "only orrery-runner experiments can be cancelled",
            ))?;
        let counts = self.cancel_locked(&mut tx, &runner).await?;
        tx.commit().await.map_err(MetaError::from)?;
        Self::record_cancelled(counts);
        Ok(())
    }

    async fn cancel_locked(
        &self,
        tx: &mut Transaction<'_>,
        runner: &Runner,
    ) -> Result<runner::ExperimentJobs, EvalError> {
        let counts = experiment_stats_with(tx, &runner.scope(), &[runner.project_id])
            .await?
            .remove(&runner.project_id)
            .unwrap_or_default();
        self.queue
            .cancel_experiment_with(tx, &runner.scope(), runner.project_id)
            .await?;
        // A cancel can beat the tick that would have counted the items its
        // dataset's deletion left without a job.
        if runner.state == RunnerState::Running
            && !ExperimentRunners::dataset_live_with(tx, runner).await?
        {
            let abandoned = runner.planned_runs.saturating_sub(counts.targets.total());
            ExperimentRunners::abandon_with(tx, &runner.scope(), runner.project_id, abandoned)
                .await?;
        }
        if runner.state != RunnerState::Cancelled {
            ExperimentRunners::set_state_with(
                tx,
                &runner.scope(),
                runner.project_id,
                RunnerState::Cancelled,
            )
            .await?;
        }
        Ok(counts)
    }

    fn record_cancelled(counts: runner::ExperimentJobs) {
        for (kind, count) in [
            (JobKind::RUN_EXPERIMENT_TARGET, counts.targets.active()),
            (JobKind::EVALUATE_RUN, counts.evaluations.active()),
        ] {
            orrery_queue::record_outcomes(kind, "cancelled", count);
        }
    }

    /// Retries failures; target failures reenter only within the window.
    pub async fn retry(&self, scope: &WorkspaceScope, id: ProjectId) -> Result<(), EvalError> {
        let runner =
            self.meta
                .experiment_runners()
                .get(scope, id)
                .await?
                .ok_or(QueueError::Conflict(
                    "only orrery-runner experiments can be retried",
                ))?;
        let credential = self.credential(&runner).await?;
        let mut tx = self.meta.pool().begin().await.map_err(MetaError::from)?;
        let mut locked = ExperimentRunners::lock_with(&mut tx, scope, id)
            .await?
            .ok_or(QueueError::Conflict("experiment runner disappeared"))?;
        if locked.state == RunnerState::Cancelled {
            return Err(QueueError::Conflict("a cancelled experiment cannot be retried").into());
        }
        if !ExperimentRunners::dataset_live_with(&mut tx, &locked).await? {
            return Err(QueueError::Conflict("the experiment's dataset is deleted").into());
        }
        self.queue
            .ensure_experiment_retryable_with(&mut tx, scope, id)
            .await?;
        locked.retry_requested_at =
            Some(ExperimentRunners::request_retry_with(&mut tx, scope, id).await?);
        locked.state = RunnerState::Running;
        self.queue
            .retry_experiment_evaluations_with(&mut tx, scope, id)
            .await?;
        self.refill(&mut tx, &locked, credential.as_ref()).await?;
        tx.commit().await.map_err(MetaError::from)?;
        self.queue.wake();
        Ok(())
    }

    /// Visits a bounded set of runners, least recently visited first.
    /// Locked runners are skipped; an individual error cannot starve others.
    #[tracing::instrument(name = "experiment_runner_tick", skip_all)]
    pub async fn tick(&self) -> Result<(), EvalError> {
        let started = std::time::Instant::now();
        let result = self.tick_inner().await;
        let metrics = orrery_core::metrics::metrics();
        metrics
            .experiment_runner_ticks
            .get_or_create(&orrery_core::metrics::OutcomeLabels {
                outcome: if result.is_ok() { "ok" } else { "error" },
            })
            .inc();
        metrics
            .experiment_runner_tick_duration
            .observe(started.elapsed().as_secs_f64());
        result
    }

    async fn tick_inner(&self) -> Result<(), EvalError> {
        let mut last_error = None;
        for due in self.meta.experiment_runners().due(100).await? {
            if let Err(error) = self.tick_one(due).await {
                // Keep a malformed individual runner from occupying the
                // front of every bounded walk. Database outages may also
                // prevent this timestamp update; then the next tick retries.
                #[allow(clippy::disallowed_methods)]
                let scope = WorkspaceScope::new(due.workspace_id);
                if let Ok(mut conn) = self.meta.pool().acquire().await {
                    let _ = ExperimentRunners::advance_with(
                        &mut conn,
                        &scope,
                        due.project_id,
                        None,
                        false,
                    )
                    .await;
                }
                tracing::warn!(experiment = %due.project_id, error = %error, "experiment refill failed");
                last_error = Some(error);
            }
        }
        last_error.map_or(Ok(()), Err)
    }

    async fn tick_one(&self, due: orrery_meta::DueRunner) -> Result<(), EvalError> {
        #[allow(clippy::disallowed_methods)]
        let scope = WorkspaceScope::new(due.workspace_id);
        let Some(runner) = self
            .meta
            .experiment_runners()
            .get(&scope, due.project_id)
            .await?
        else {
            return Ok(());
        };
        let credential = if due.project_deleted {
            None
        } else {
            self.credential(&runner).await?
        };
        let mut tx = self.meta.pool().begin().await.map_err(MetaError::from)?;
        let mut cancelled = runner::ExperimentJobs::default();
        if let Some(locked) =
            ExperimentRunners::try_lock_with(&mut tx, &scope, due.project_id).await?
        {
            if due.project_deleted {
                cancelled = self.cancel_locked(&mut tx, &locked).await?;
            } else {
                self.refill(&mut tx, &locked, credential.as_ref()).await?;
            }
        }
        tx.commit().await.map_err(MetaError::from)?;
        Self::record_cancelled(cancelled);
        self.queue.wake();
        Ok(())
    }
}
