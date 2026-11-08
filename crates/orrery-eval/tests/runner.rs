//! Runner windows and lifecycle against real Postgres, without a provider.
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::too_many_lines)]

use orrery_core::ids::CredentialId;
use orrery_core::secret::SecretString;
use orrery_core::{
    dataset::DataType,
    ids::{ExampleId, ProjectId, WorkspaceScope},
    job::JobKind,
    runner::{PinnedEvaluator, RunnerState},
};
use orrery_eval::runner::ExperimentRunner;
use orrery_meta::{
    CREDENTIAL_PINNED_IN_USE_CONSTRAINT, CREDENTIAL_TARGET_IN_USE_CONSTRAINT, CredentialUpdate,
    DatasetWrite, EvaluatorWrite, Evaluators, ExampleChange, ExampleValue, ExperimentDataset,
    ExperimentRunners, MetaError, NewCredential, NewDataset, NewExample, NewProject, NewRunner,
    testing::TestDatabase,
};
use orrery_queue::{Failure, Fence, Holder, JobQueue, LeaseRequest, QueueConfig};
use serde_json::{Map, json};
use std::{collections::BTreeMap, time::Duration};

async fn setup() -> (
    TestDatabase,
    JobQueue,
    ExperimentRunner,
    WorkspaceScope,
    NewRunner,
) {
    let db = TestDatabase::create().await;
    let org = db.meta.organizations().create("org").await.unwrap();
    let ws = db.meta.workspaces().create(org.id, "ws").await.unwrap();
    #[allow(clippy::disallowed_methods)]
    let scope = ws.scope();
    let dataset = db
        .meta
        .datasets()
        .create(
            &scope,
            NewDataset {
                name: "dataset".into(),
                data_type: DataType::Kv,
                ..NewDataset::default()
            },
        )
        .await
        .unwrap();
    db.meta
        .examples()
        .write(
            &scope,
            vec![DatasetWrite {
                dataset_id: dataset.id,
                changes: (0..3)
                    .map(|i| {
                        ExampleChange::Create(NewExample {
                            id: ExampleId::new_v7(),
                            created_at: None,
                            inputs: ExampleValue::Inline(format!(r#"{{"q":{i}}}"#)),
                            outputs: None,
                            metadata: Map::new(),
                            splits: vec!["test".into()],
                            source_run_id: None,
                            attachments: BTreeMap::new(),
                        })
                    })
                    .collect(),
            }],
        )
        .await
        .unwrap();
    let evaluator = db.meta.evaluators().create(&scope, &orrery_meta::EvaluatorWrite {
        name: "code".into(), description: None,
        config: serde_json::from_value(json!({"kind":"code", "config":{
            "source":"def evaluate(run, example): return {'score': True}", "timeout_seconds": 1, "memory_mb": 64
        }})).unwrap(), provider_credential_id: None, feedback_keys: vec!["score".into()],
    }).await.unwrap();
    let keys = orrery_core::crypto::LocalKeyWrapper::new(
        orrery_core::crypto::MasterKey::new(&[1; 32]).unwrap(),
        vec![],
    );
    let credential = db
        .meta
        .provider_credentials()
        .create(
            &scope,
            orrery_meta::NewCredential {
                name: "target".into(),
                base_url: "https://provider.example/v1".into(),
                default_model: None,
                extra_headers: BTreeMap::new(),
                requests_per_minute: None,
                tokens_per_minute: None,
                api_key: "fake-local-test-key".to_owned().into(),
            },
            &keys,
        )
        .await
        .unwrap();
    let config = NewRunner { project_id: ProjectId::new_v7(), dataset_id: dataset.id, dataset_version: 1,
        splits: Some(vec!["test".into()]), target: serde_json::from_value(json!({"kind":"chat_completion", "provider_credential_id":credential.id, "model":"fake", "messages":[{"role":"user", "content":"{{inputs.q}}"}]})).unwrap(),
        evaluators: vec![PinnedEvaluator { evaluator_id: evaluator.id, revision: 1, name: evaluator.name, feedback_keys: evaluator.feedback_keys }],
        repetitions: 2, max_concurrency: 2, planned_runs: 6,
    };
    let queue = JobQueue::new(db.meta.pool().clone(), QueueConfig::default());
    let runner = ExperimentRunner::new(db.meta.clone(), queue.clone());
    (db, queue, runner, scope, config)
}

fn project(config: &NewRunner) -> NewProject {
    NewProject {
        id: Some(config.project_id),
        experiment: Some(ExperimentDataset {
            dataset_id: config.dataset_id,
            version: Some(config.dataset_version),
        }),
        ..NewProject::named(config.project_id.to_string())
    }
}
fn request() -> LeaseRequest {
    LeaseRequest {
        holder: Holder::new("token", "worker").unwrap(),
        kinds: vec![
            JobKind::new(JobKind::RUN_EXPERIMENT_TARGET).unwrap(),
            JobKind::new(JobKind::EVALUATE_RUN).unwrap(),
        ],
        max_jobs: 32,
        lease_for: Duration::from_secs(60),
        wait: Duration::ZERO,
    }
}
fn fence(job: &orrery_queue::Job) -> Fence {
    Fence {
        job_id: job.id,
        holder: request().holder,
        attempt: job.attempts,
    }
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn concurrent_ticks_and_completions_keep_the_window_and_pin_evaluations() {
    let (db, queue, runner, scope, config) = setup().await;
    runner
        .create(&scope, project(&config), &config)
        .await
        .unwrap();
    let mut ticks = Vec::new();
    for _ in 0..8 {
        let runner = runner.clone();
        ticks.push(tokio::spawn(async move { runner.tick().await }));
    }
    for tick in ticks {
        tick.await.unwrap().unwrap();
    }
    assert_eq!(
        queue
            .experiment_stats(&scope, &[config.project_id])
            .await
            .unwrap()[&config.project_id]
            .targets
            .active(),
        2
    );
    // Deleting the evaluator retains the pinned revision for queued work.
    let mut tx = db.meta.pool().begin().await.unwrap();
    orrery_meta::Evaluators::delete_with(&mut tx, &scope, config.evaluators[0].evaluator_id)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mut completed_targets = 0;
    let mut completed_evaluations = 0;
    for _ in 0..20 {
        let jobs = queue.lease(&request()).await.unwrap();
        if jobs.is_empty() {
            break;
        }
        let mut completions = Vec::new();
        for leased in jobs {
            let fence = fence(&leased.job);
            let result = if leased.job.kind.as_str() == JobKind::RUN_EXPERIMENT_TARGET {
                assert!(
                    runner
                        .complete(&fence, &json!({"run_id": ProjectId::new_v7()}))
                        .await
                        .is_err()
                );
                assert!(
                    queue
                        .job_access(&leased.key, Some("token"))
                        .await
                        .unwrap()
                        .is_some()
                );
                completed_targets += 1;
                json!({"run_id": leased.job.payload["run_id"]})
            } else {
                assert_eq!(leased.job.payload["evaluator"]["revision"], 1);
                completed_evaluations += 1;
                json!({"feedback_ids": []})
            };
            let runner = runner.clone();
            completions.push(tokio::spawn(async move {
                runner.complete(&fence, &result).await
            }));
        }
        for completion in completions {
            completion.await.unwrap().unwrap();
        }
        let counts = queue
            .experiment_stats(&scope, &[config.project_id])
            .await
            .unwrap()[&config.project_id];
        assert!(counts.targets.active() <= 2);
    }
    runner.tick().await.unwrap();
    assert_eq!((completed_targets, completed_evaluations), (6, 6));
    let stored = db
        .meta
        .experiment_runners()
        .get(&scope, config.project_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.state, RunnerState::Finished);
    assert!(stored.exhausted && stored.finished_at.is_some());
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn failed_items_retry_in_the_window_and_cancellation_revokes_every_lease() {
    let (db, queue, runner, scope, mut config) = setup().await;
    config.max_concurrency = 1;
    config.evaluators.clear();
    runner
        .create(&scope, project(&config), &config)
        .await
        .unwrap();
    let first = queue.lease(&request()).await.unwrap().remove(0);
    runner
        .fail(
            &fence(&first.job),
            &Failure {
                error: "failure".into(),
                retryable: false,
                retry_after: None,
            },
        )
        .await
        .unwrap();
    runner.retry(&scope, config.project_id).await.unwrap();
    let counts = queue
        .experiment_stats(&scope, &[config.project_id])
        .await
        .unwrap()[&config.project_id];
    assert_eq!(counts.targets.active(), 1); // Existing next item fills the slot.
    assert_eq!(counts.targets.failed, 1);
    let second = queue.lease(&request()).await.unwrap().remove(0);
    runner
        .complete(
            &fence(&second.job),
            &json!({"run_id":second.job.payload["run_id"]}),
        )
        .await
        .unwrap();
    let retried = queue.lease(&request()).await.unwrap().remove(0);
    assert_eq!(retried.job.id, first.job.id);
    assert_eq!(retried.job.attempts, 2);
    runner.cancel(&scope, config.project_id).await.unwrap();
    assert!(
        queue
            .job_access(&retried.key, Some("token"))
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        runner
            .complete(
                &fence(&retried.job),
                &json!({"run_id":retried.job.payload["run_id"]})
            )
            .await
            .is_err()
    );
    assert!(runner.retry(&scope, config.project_id).await.is_err());
    runner.tick().await.unwrap();
    assert!(queue.lease(&request()).await.unwrap().is_empty());
    assert_eq!(
        db.meta
            .experiment_runners()
            .get(&scope, config.project_id)
            .await
            .unwrap()
            .unwrap()
            .state,
        RunnerState::Cancelled
    );
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn empty_split_finishes_without_jobs_and_project_deletion_cancels_work() {
    let (db, queue, runner, scope, mut config) = setup().await;
    config.splits = Some(vec!["absent".into()]);
    config.planned_runs = 0;
    runner
        .create(&scope, project(&config), &config)
        .await
        .unwrap();
    assert_eq!(
        db.meta
            .experiment_runners()
            .get(&scope, config.project_id)
            .await
            .unwrap()
            .unwrap()
            .state,
        RunnerState::Finished
    );
    assert!(queue.lease(&request()).await.unwrap().is_empty());
    config.project_id = ProjectId::new_v7();
    config.splits = None;
    config.planned_runs = 6;
    runner
        .create(&scope, project(&config), &config)
        .await
        .unwrap();
    db.meta
        .projects()
        .delete(&scope, config.project_id)
        .await
        .unwrap();
    runner.tick().await.unwrap();
    assert_eq!(
        db.meta
            .experiment_runners()
            .get(&scope, config.project_id)
            .await
            .unwrap()
            .unwrap()
            .state,
        RunnerState::Cancelled
    );
    assert!(queue.lease(&request()).await.unwrap().is_empty());
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn naturally_expired_runner_reports_do_not_complete_fail_or_refill() {
    let (db, queue, runner, scope, config) = setup().await;
    runner
        .create(&scope, project(&config), &config)
        .await
        .unwrap();
    runner.tick().await.unwrap();
    let mut lease = request();
    lease.lease_for = Duration::from_secs(10);
    let leased = queue.lease(&lease).await.unwrap().remove(0);
    let before = queue.get(&scope, leased.job.id).await.unwrap();
    let stats_before = queue
        .experiment_stats(&scope, &[config.project_id])
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(10_100)).await;
    let complete = runner
        .complete(
            &fence(&leased.job),
            &json!({"run_id":leased.job.payload["run_id"]}),
        )
        .await;
    let fail = runner
        .fail(
            &fence(&leased.job),
            &Failure {
                error: "late".into(),
                retryable: false,
                retry_after: None,
            },
        )
        .await;
    let after = queue.get(&scope, leased.job.id).await.unwrap();
    let stats_after = queue
        .experiment_stats(&scope, &[config.project_id])
        .await
        .unwrap();
    db.drop().await;
    assert!(matches!(
        complete,
        Err(orrery_eval::EvalError::Queue(
            orrery_queue::QueueError::LeaseLost
        ))
    ));
    assert!(matches!(
        fail,
        Err(orrery_eval::EvalError::Queue(
            orrery_queue::QueueError::LeaseLost
        ))
    ));
    assert_eq!(before, after);
    assert_eq!(
        stats_before, stats_after,
        "expired reports must not refill targets or enqueue evaluations"
    );
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn project_deletion_cancels_leases_and_clears_job_associations_before_acknowledgement() {
    let (db, queue, runner, scope, config) = setup().await;
    let keys = orrery_core::crypto::LocalKeyWrapper::new(
        orrery_core::crypto::MasterKey::new(&[1; 32]).unwrap(),
        vec![],
    );
    db.meta
        .provider_credentials()
        .update(
            &scope,
            config.target.llm().unwrap().0,
            orrery_meta::CredentialUpdate {
                requests_per_minute: orrery_core::patch::Patch::Set(2),
                ..Default::default()
            },
            &keys,
        )
        .await
        .unwrap();
    runner
        .create(&scope, project(&config), &config)
        .await
        .unwrap();
    let leased = queue.lease(&request()).await.unwrap();
    assert_eq!(leased.len(), 2);
    let bucket = orrery_core::job::RateLimit::requests(config.target.llm().unwrap().0, 2).key;
    assert!(queue.bucket_level(&bucket).await.unwrap() < 0.5);

    assert!(
        db.meta
            .projects()
            .delete(&scope, config.project_id)
            .await
            .unwrap()
    );
    assert!(queue.bucket_level(&bucket).await.unwrap() >= 1.99);
    for leased in leased {
        let job = queue.get(&scope, leased.job.id).await.unwrap().unwrap();
        assert_eq!(job.status, orrery_core::job::JobStatus::Cancelled);
        assert_eq!(job.experiment_id, None);
        assert!(queue.leased_job(&fence(&leased.job)).await.is_err());
    }
    assert!(queue.lease(&request()).await.unwrap().is_empty());
    assert_eq!(
        db.meta
            .experiment_runners()
            .get(&scope, config.project_id)
            .await
            .unwrap()
            .unwrap()
            .state,
        RunnerState::Cancelled
    );
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn dataset_deletion_stops_pending_targets_but_materialized_leased_work_can_finish() {
    let (db, queue, runner, scope, config) = setup().await;
    runner
        .create(&scope, project(&config), &config)
        .await
        .unwrap();
    let mut one = request();
    one.max_jobs = 1;
    let leased = queue.lease(&one).await.unwrap().remove(0);
    assert!(
        db.meta
            .datasets()
            .delete(&scope, config.dataset_id)
            .await
            .unwrap()
    );
    assert!(queue.lease(&request()).await.unwrap().is_empty());
    let result = json!({"run_id": leased.job.payload["run_id"]});
    let completed = runner.complete(&fence(&leased.job), &result).await.unwrap();
    assert_eq!(completed.status, orrery_core::job::JobStatus::Succeeded);
    runner.tick().await.unwrap();
    let counts = queue
        .experiment_stats(&scope, &[config.project_id])
        .await
        .unwrap();
    assert_eq!(counts[&config.project_id].targets.failed, 1);
    assert_eq!(counts[&config.project_id].evaluations.active(), 0);
    assert_eq!(
        db.meta
            .experiment_runners()
            .get(&scope, config.project_id)
            .await
            .unwrap()
            .unwrap()
            .state,
        RunnerState::Finished
    );
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_deleted_dataset_terminates_targets_that_never_got_a_job() {
    let (db, queue, runner, scope, mut config) = setup().await;
    config.max_concurrency = 1;
    runner
        .create(&scope, project(&config), &config)
        .await
        .unwrap();
    let leased = queue.lease(&request()).await.unwrap();
    assert_eq!(leased.len(), 1);
    db.meta
        .datasets()
        .delete(&scope, config.dataset_id)
        .await
        .unwrap();
    let key = &leased[0].job.idempotency_key;
    let run = orrery_core::runner::target_run_id(key);
    runner
        .complete(&fence(&leased[0].job), &json!({"run_id": run}))
        .await
        .unwrap();
    let stored = db
        .meta
        .experiment_runners()
        .get(&scope, config.project_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.state, RunnerState::Finished);
    // One of the six ran; the others are accounted for, not silently gone.
    assert_eq!(stored.abandoned_targets, 5);
    assert_eq!(stored.stop_reason.as_deref(), Some("dataset_deleted"));
    // The leased target kept its run, and got no evaluator jobs.
    assert_eq!(evaluations(&db, config.project_id).await, 0);
    db.drop().await;
}

/// Evaluator jobs of experiment `project`, whatever their status.
async fn evaluations(db: &TestDatabase, project: ProjectId) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM jobs WHERE origin_experiment_id = $1 AND kind = 'evaluate_run'",
    )
    .bind(project.as_uuid())
    .fetch_one(db.meta.pool())
    .await
    .unwrap()
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn the_stop_reason_survives_every_ending_of_a_running_experiment() {
    // Every item queued: no item is abandoned, the tick finishes it.
    let (db, _, runner, scope, mut config) = setup().await;
    config.max_concurrency = 6;
    runner
        .create(&scope, project(&config), &config)
        .await
        .unwrap();
    db.meta
        .datasets()
        .delete(&scope, config.dataset_id)
        .await
        .unwrap();
    runner.tick().await.unwrap();
    let stored = db
        .meta
        .experiment_runners()
        .get(&scope, config.project_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.state, RunnerState::Finished);
    assert_eq!(stored.abandoned_targets, 0);
    assert_eq!(stored.stop_reason.as_deref(), Some("dataset_deleted"));
    db.drop().await;

    // Cancelled before the next tick: nothing reached the refill.
    let (db, _, runner, scope, config) = setup().await;
    runner
        .create(&scope, project(&config), &config)
        .await
        .unwrap();
    db.meta
        .datasets()
        .delete(&scope, config.dataset_id)
        .await
        .unwrap();
    runner.cancel(&scope, config.project_id).await.unwrap();
    let stored = db
        .meta
        .experiment_runners()
        .get(&scope, config.project_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.state, RunnerState::Cancelled);
    assert_eq!(stored.stop_reason.as_deref(), Some("dataset_deleted"));
    // Row 6 holds for this ending too: what the window held back is failed.
    assert_eq!(
        stored.abandoned_targets,
        stored.planned_runs - u64::from(config.max_concurrency)
    );
    assert!(stored.abandoned_targets > 0);
    db.drop().await;

    // Ended before the deletion: that deletion did not stop it.
    let (db, _, runner, scope, config) = setup().await;
    runner
        .create(&scope, project(&config), &config)
        .await
        .unwrap();
    runner.cancel(&scope, config.project_id).await.unwrap();
    db.meta
        .datasets()
        .delete(&scope, config.dataset_id)
        .await
        .unwrap();
    // Cancelling again changes nothing: the deletion stopped no running work.
    runner.cancel(&scope, config.project_id).await.unwrap();
    let stored = db
        .meta
        .experiment_runners()
        .get(&scope, config.project_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.stop_reason, None);
    assert_eq!(stored.abandoned_targets, 0);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn expired_targets_of_a_deleted_dataset_fail_without_retry() {
    let (db, queue, runner, scope, config) = setup().await;
    runner
        .create(&scope, project(&config), &config)
        .await
        .unwrap();
    let leased = queue.lease(&request()).await.unwrap();
    db.meta
        .datasets()
        .delete(&scope, config.dataset_id)
        .await
        .unwrap();
    for lease in &leased {
        queue.expire_lease(lease.job.id).await;
    }
    assert_eq!(queue.reap().await.unwrap(), 2);
    for lease in &leased {
        let job = queue.get(&scope, lease.job.id).await.unwrap().unwrap();
        assert_eq!(job.status, orrery_core::job::JobStatus::Failed);
        assert_eq!(job.last_error.as_deref(), Some("dataset_deleted"));
        assert!(queue.retry(&scope, job.id).await.is_err());
    }
    assert!(queue.lease(&request()).await.unwrap().is_empty());
    runner.tick().await.unwrap();
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn retention_protects_running_dependencies_and_preserves_finished_progress() {
    let (db, queue, runner, scope, mut config) = setup().await;
    config.repetitions = 1;
    config.planned_runs = 3;
    config.max_concurrency = 3;
    config.evaluators.clear();
    runner
        .create(&scope, project(&config), &config)
        .await
        .unwrap();
    let jobs = queue.lease(&request()).await.unwrap();
    assert_eq!(jobs.len(), 3);
    let before = orrery_core::time::Timestamp::parse("2100-01-01T00:00:00Z").unwrap();
    let failure = Failure {
        error: "terminal test failure".into(),
        retryable: false,
        retry_after: None,
    };
    runner.fail(&fence(&jobs[0].job), &failure).await.unwrap();
    assert_eq!(queue.compact_before(before, 500).await.unwrap(), 0);
    // The backlog gauge shares the pin: a running experiment's failure is
    // no backlog, since no pass would take it.
    let run = queue
        .compact_backlog(Duration::ZERO, Duration::from_secs(60))
        .await;
    assert_eq!((run.compacted, run.backlog), (0, Some(0)));
    assert_eq!(
        orrery_core::metrics::metrics()
            .queue_compaction_backlog
            .get(),
        0
    );
    assert!(queue.get(&scope, jobs[0].job.id).await.unwrap().is_some());
    for job in &jobs[1..] {
        runner.fail(&fence(&job.job), &failure).await.unwrap();
    }
    runner.tick().await.unwrap();
    let counts = queue
        .experiment_stats(&scope, &[config.project_id])
        .await
        .unwrap();
    assert_eq!(counts[&config.project_id].targets.failed, 3);
    assert_eq!(queue.compact_before(before, 1).await.unwrap(), 1);
    assert_eq!(
        queue
            .experiment_stats(&scope, &[config.project_id])
            .await
            .unwrap(),
        counts
    );
    assert_eq!(queue.compact_before(before, 500).await.unwrap(), 2);
    assert!(runner.retry(&scope, config.project_id).await.is_err());
    assert_eq!(
        queue
            .experiment_stats(&scope, &[config.project_id])
            .await
            .unwrap(),
        counts
    );
    assert_eq!(
        db.meta
            .experiment_runners()
            .get(&scope, config.project_id)
            .await
            .unwrap()
            .unwrap()
            .state,
        RunnerState::Finished
    );
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn an_experiment_keeps_its_failures_a_full_retention_period_after_it_ends() {
    let (db, queue, runner, scope, mut config) = setup().await;
    config.repetitions = 1;
    config.planned_runs = 3;
    config.max_concurrency = 3;
    config.evaluators.clear();
    runner
        .create(&scope, project(&config), &config)
        .await
        .unwrap();
    let jobs = queue.lease(&request()).await.unwrap();
    assert_eq!(jobs.len(), 3);
    let failure = Failure {
        error: "terminal test failure".into(),
        retryable: false,
        retry_after: None,
    };
    for job in &jobs {
        runner.fail(&fence(&job.job), &failure).await.unwrap();
    }
    runner.tick().await.unwrap();
    // The experiment outlived the retention period: its failures finished
    // forty days before it did.
    let pool = db.meta.pool();
    let ended: i64 = sqlx::query_scalar(
        "SELECT (extract(epoch FROM finished_at) * 1000000)::bigint FROM experiment_runners \
         WHERE project_id = $1 AND state = 'finished'",
    )
    .bind(config.project_id.as_uuid())
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE jobs SET finished_at = (SELECT finished_at FROM experiment_runners \
         WHERE project_id = $1) - interval '40 days' WHERE experiment_id = $1",
    )
    .bind(config.project_id.as_uuid())
    .execute(pool)
    .await
    .unwrap();
    let ended = orrery_core::time::Timestamp::from_micros(ended);
    let retryable = || async {
        let mut conn = pool.acquire().await.unwrap();
        queue
            .ensure_experiment_retryable_with(&mut conn, &scope, config.project_id)
            .await
    };

    // Up to the runner's own horizon, nothing goes and a retry may run.
    assert_eq!(queue.compact_before(ended, 500).await.unwrap(), 0);
    let run = queue
        .compact_backlog(Duration::from_secs(30 * 86_400), Duration::from_secs(60))
        .await;
    assert_eq!((run.compacted, run.backlog), (0, Some(0)));
    for job in &jobs {
        assert!(queue.get(&scope, job.job.id).await.unwrap().is_some());
    }
    assert!(retryable().await.is_ok());

    // Strictly past it, the failures are compacted and retry is refused.
    assert_eq!(
        queue
            .compact_before(ended.saturating_add_micros(1), 500)
            .await
            .unwrap(),
        3
    );
    assert!(matches!(
        retryable().await,
        Err(orrery_queue::QueueError::Conflict(_))
    ));
    assert!(runner.retry(&scope, config.project_id).await.is_err());
    db.drop().await;
}

/// Both sides of the runner rule at the exact cutoff: the candidate query
/// (alone, since one candidate is taken before the job of no runner), and
/// the recheck under the runner lock (alone, since the runner finishes
/// again between candidate selection and that lock).
#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn compaction_rechecks_a_runner_that_finished_again_under_its_lock() {
    let (db, queue, runner, scope, mut config) = setup().await;
    config.repetitions = 1;
    config.planned_runs = 3;
    config.max_concurrency = 3;
    config.evaluators.clear();
    runner
        .create(&scope, project(&config), &config)
        .await
        .unwrap();
    let jobs = queue.lease(&request()).await.unwrap();
    assert_eq!(jobs.len(), 3);
    let failure = Failure {
        error: "terminal test failure".into(),
        retryable: false,
        retry_after: None,
    };
    for job in &jobs {
        runner.fail(&fence(&job.job), &failure).await.unwrap();
    }
    runner.tick().await.unwrap();
    let pool = db.meta.pool();
    let project_id = config.project_id.as_uuid();
    let ended: i64 = sqlx::query_scalar(
        "SELECT (extract(epoch FROM finished_at) * 1000000)::bigint FROM experiment_runners \
         WHERE project_id = $1 AND state = 'finished'",
    )
    .bind(project_id)
    .fetch_one(pool)
    .await
    .unwrap();
    let ended = orrery_core::time::Timestamp::from_micros(ended);
    sqlx::query(
        "UPDATE jobs SET finished_at = (SELECT finished_at FROM experiment_runners \
         WHERE project_id = $1) - interval '40 days' WHERE experiment_id = $1",
    )
    .bind(project_id)
    .execute(pool)
    .await
    .unwrap();
    // A job of no runner, finished after the runner's jobs and before the
    // runner itself.
    let other = queue
        .enqueue(
            &scope,
            &[orrery_queue::NewJob::new(
                orrery_core::job::JobKind::new(orrery_core::job::JobKind::CREDENTIAL_CHECK)
                    .unwrap(),
                "no-runner",
            )],
        )
        .await
        .unwrap()[0]
        .id;
    queue.cancel(&scope, other).await.unwrap();
    sqlx::query("UPDATE jobs SET finished_at = $2 - interval '1 day' WHERE id = $1")
        .bind(other.as_uuid())
        .bind(ended.to_datetime())
        .execute(pool)
        .await
        .unwrap();

    // A runner that finished exactly at the cutoff keeps its jobs out of
    // the candidates, so the one candidate taken is the other job.
    assert_eq!(queue.compact_before(ended, 1).await.unwrap(), 1);
    assert!(queue.get(&scope, other).await.unwrap().is_none());
    for job in &jobs {
        assert!(queue.get(&scope, job.job.id).await.unwrap().is_some());
    }

    // Past the runner's end its jobs are candidates, but before the
    // compactor locks the runner it finishes again, exactly at the cutoff:
    // the recheck under the lock keeps every job.
    let before = ended.saturating_add_micros(1);
    let mut finisher = pool.begin().await.unwrap();
    sqlx::query(
        "UPDATE experiment_runners SET finished_at = $2 WHERE workspace_id = $1 AND project_id = $3",
    )
    .bind(scope.workspace_id().as_uuid())
    .bind(before.to_datetime())
    .bind(project_id)
    .execute(&mut *finisher)
    .await
    .unwrap();
    let compactor = {
        let queue = queue.clone();
        tokio::spawn(async move { queue.compact_before(before, 500).await })
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let waiting: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE datname = current_database() \
             AND wait_event_type = 'Lock' AND query LIKE '%FROM experiment_runners%FOR SHARE%')",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        if waiting {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the compactor never waited for the runner lock"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    finisher.commit().await.unwrap();
    assert_eq!(compactor.await.unwrap().unwrap(), 0);
    for job in &jobs {
        assert!(queue.get(&scope, job.job.id).await.unwrap().is_some());
    }
    // Strictly past the runner's new end, they go.
    assert_eq!(
        queue
            .compact_before(before.saturating_add_micros(1), 500)
            .await
            .unwrap(),
        3
    );
    db.drop().await;
}

fn keys() -> orrery_core::crypto::LocalKeyWrapper {
    orrery_core::crypto::LocalKeyWrapper::new(
        orrery_core::crypto::MasterKey::new(&[1; 32]).unwrap(),
        vec![],
    )
}

async fn credential(db: &TestDatabase, scope: &WorkspaceScope, name: &str) -> CredentialId {
    db.meta
        .provider_credentials()
        .create(
            scope,
            NewCredential {
                name: name.into(),
                base_url: "https://provider.example/v1".into(),
                default_model: None,
                extra_headers: BTreeMap::new(),
                requests_per_minute: None,
                tokens_per_minute: None,
                api_key: "fake-local-test-key".to_owned().into(),
            },
            &keys(),
        )
        .await
        .unwrap()
        .id
}

fn judge_write(name: &str, credential: CredentialId) -> EvaluatorWrite {
    let config = json!({"kind": "llm_judge", "config": {
        "messages": [{"role": "user", "content": "Grade {{outputs.answer}}"}],
        "output_schema": {"type": "object", "properties": {"correct": {"type": "boolean"}}},
        "model": "fake"}});
    EvaluatorWrite {
        name: name.into(),
        description: None,
        config: serde_json::from_value(config).unwrap(),
        provider_credential_id: Some(credential),
        feedback_keys: vec!["correct".into()],
    }
}

/// Pins a judge on `first`, then moves the judge to `second`: its live
/// reference on `first` is gone, and only the pin can retain it.
async fn pin_replaced_judge(
    db: &TestDatabase,
    scope: &WorkspaceScope,
    config: &mut NewRunner,
    first: CredentialId,
    second: CredentialId,
) -> orrery_core::ids::EvaluatorId {
    let judge = db
        .meta
        .evaluators()
        .create(scope, &judge_write("judge", first))
        .await
        .unwrap();
    config.evaluators.push(PinnedEvaluator {
        evaluator_id: judge.id,
        revision: 1,
        name: judge.name.clone(),
        feedback_keys: judge.feedback_keys.clone(),
    });
    db.meta
        .evaluators()
        .replace(scope, judge.id, &judge_write("judge", second))
        .await
        .unwrap()
        .unwrap();
    judge.id
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_running_experiment_retains_the_credentials_of_its_pinned_judges() {
    let (db, _, runner, scope, mut config) = setup().await;
    let (first, second) = (
        credential(&db, &scope, "first").await,
        credential(&db, &scope, "second").await,
    );
    let judge = pin_replaced_judge(&db, &scope, &mut config, first, second).await;
    runner
        .create(&scope, project(&config), &config)
        .await
        .unwrap();
    let credentials = db.meta.provider_credentials();

    // Replacing the evaluator moved its live reference; the pin retains the
    // revision's credential.
    let refused = credentials.delete(&scope, first).await.unwrap_err();
    assert!(
        refused.violates(CREDENTIAL_PINNED_IN_USE_CONSTRAINT),
        "{refused}"
    );
    // So does deleting the evaluator, while its new credential goes free.
    let mut tx = db.meta.pool().begin().await.unwrap();
    assert!(
        Evaluators::delete_with(&mut tx, &scope, judge)
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
    assert!(credentials.delete(&scope, second).await.unwrap());
    let refused = credentials.delete(&scope, first).await.unwrap_err();
    assert!(
        refused.violates(CREDENTIAL_PINNED_IN_USE_CONSTRAINT),
        "{refused}"
    );
    assert_eq!(
        credentials
            .running_experiments(&scope, first)
            .await
            .unwrap(),
        [config.project_id]
    );
    let target = config.target.llm().unwrap().0;
    let refused = credentials.delete(&scope, target).await.unwrap_err();
    assert!(
        refused.violates(CREDENTIAL_TARGET_IN_USE_CONSTRAINT),
        "{refused}"
    );
    assert_eq!(
        credentials
            .running_experiments(&scope, target)
            .await
            .unwrap(),
        [config.project_id]
    );

    // Emergency response stays open: rotating the secret and shredding the
    // workspace's keys are updates, not deletions.
    credentials
        .update(
            &scope,
            first,
            CredentialUpdate {
                api_key: Some(SecretString::new("rotated-local-test-key".to_owned())),
                ..CredentialUpdate::default()
            },
            &keys(),
        )
        .await
        .unwrap()
        .unwrap();
    assert!(credentials.shred(&scope).await.unwrap() > 0);
    let refused = credentials.delete(&scope, first).await.unwrap_err();
    assert!(refused.violates(CREDENTIAL_PINNED_IN_USE_CONSTRAINT));

    // Cancelling releases both.
    runner.cancel(&scope, config.project_id).await.unwrap();
    assert!(credentials.delete(&scope, first).await.unwrap());
    assert!(credentials.delete(&scope, target).await.unwrap());
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn finishing_an_experiment_releases_its_pinned_credentials_and_a_retry_needs_them() {
    let (db, _, runner, scope, mut config) = setup().await;
    let (first, second) = (
        credential(&db, &scope, "first").await,
        credential(&db, &scope, "second").await,
    );
    pin_replaced_judge(&db, &scope, &mut config, first, second).await;
    runner
        .create(&scope, project(&config), &config)
        .await
        .unwrap();
    let mut tx = db.meta.pool().begin().await.unwrap();
    ExperimentRunners::set_state_with(&mut tx, &scope, config.project_id, RunnerState::Finished)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(
        db.meta
            .provider_credentials()
            .delete(&scope, first)
            .await
            .unwrap()
    );
    // Running again would need what it pinned: a 404 at the API, as for a
    // deleted target credential.
    let refused = runner.retry(&scope, config.project_id).await.unwrap_err();
    assert!(
        matches!(&refused, orrery_eval::EvalError::Meta(error)
            if error.violates(CREDENTIAL_PINNED_IN_USE_CONSTRAINT)),
        "{refused}"
    );
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn deleting_a_credential_and_pinning_it_serialize_in_both_orders() {
    // Deletion first: the experiment's pin finds the credential gone.
    let (db, _, runner, scope, mut config) = setup().await;
    let (first, second) = (
        credential(&db, &scope, "first").await,
        credential(&db, &scope, "second").await,
    );
    pin_replaced_judge(&db, &scope, &mut config, first, second).await;
    let mut deleting = db.meta.pool().begin().await.unwrap();
    sqlx::query("DELETE FROM provider_credentials WHERE id = $1")
        .bind(first.as_uuid())
        .execute(&mut *deleting)
        .await
        .unwrap();
    let scope_copy = scope;
    let pinned = config.clone();
    let mut create = tokio::spawn(async move {
        runner
            .create(&scope_copy, project(&pinned), &pinned)
            .await
            .map(|_| ())
    });
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut create)
            .await
            .is_err()
    );
    deleting.commit().await.unwrap();
    let refused = create.await.unwrap().unwrap_err();
    assert!(
        matches!(&refused, orrery_eval::EvalError::Meta(error)
            if error.violates(CREDENTIAL_PINNED_IN_USE_CONSTRAINT)),
        "{refused}"
    );
    db.drop().await;

    // The pin first: the deletion waits for it, then is refused.
    let (db, _, _, scope, mut config) = setup().await;
    let (first, second) = (
        credential(&db, &scope, "first").await,
        credential(&db, &scope, "second").await,
    );
    pin_replaced_judge(&db, &scope, &mut config, first, second).await;
    let mut pinning = db.meta.pool().begin().await.unwrap();
    orrery_meta::Projects::create_with(&mut pinning, &scope, project(&config))
        .await
        .unwrap();
    ExperimentRunners::create_with(&mut pinning, &scope, &config)
        .await
        .unwrap();
    let meta = db.meta.clone();
    let mut deletion =
        tokio::spawn(async move { meta.provider_credentials().delete(&scope, first).await });
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut deletion)
            .await
            .is_err()
    );
    pinning.commit().await.unwrap();
    let refused: MetaError = deletion.await.unwrap().unwrap_err();
    assert!(
        refused.violates(CREDENTIAL_PINNED_IN_USE_CONSTRAINT),
        "{refused}"
    );
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_deleted_evaluator_keeps_judging_a_running_experiment_with_its_pinned_revision() {
    let (db, queue, runner, scope, config) = setup().await;
    runner
        .create(&scope, project(&config), &config)
        .await
        .unwrap();
    let pinned = config.evaluators[0].clone();
    let mut tx = db.meta.pool().begin().await.unwrap();
    assert!(
        Evaluators::delete_with(&mut tx, &scope, pinned.evaluator_id)
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();

    let leased = queue.lease(&request()).await.unwrap();
    let key = &leased[0].job.idempotency_key;
    let run = orrery_core::runner::target_run_id(key);
    runner
        .complete(&fence(&leased[0].job), &json!({"run_id": run}))
        .await
        .unwrap();
    let revisions: Vec<serde_json::Value> = sqlx::query_scalar(
        "SELECT payload -> 'evaluator' FROM jobs \
         WHERE origin_experiment_id = $1 AND kind = 'evaluate_run'",
    )
    .bind(config.project_id.as_uuid())
    .fetch_all(db.meta.pool())
    .await
    .unwrap();
    assert_eq!(revisions.len(), 1);
    assert_eq!(revisions[0]["id"], json!(pinned.evaluator_id));
    assert_eq!(revisions[0]["revision"], json!(pinned.revision));
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn an_evaluator_job_already_queued_outlives_its_datasets_deletion() {
    let (db, queue, runner, scope, config) = setup().await;
    runner
        .create(&scope, project(&config), &config)
        .await
        .unwrap();
    let leased = queue.lease(&request()).await.unwrap();
    let key = &leased[0].job.idempotency_key;
    let run = orrery_core::runner::target_run_id(key);
    runner
        .complete(&fence(&leased[0].job), &json!({"run_id": run}))
        .await
        .unwrap();
    db.meta
        .datasets()
        .delete(&scope, config.dataset_id)
        .await
        .unwrap();
    let statuses: Vec<String> = sqlx::query_scalar(
        "SELECT status FROM jobs WHERE origin_experiment_id = $1 AND kind = 'evaluate_run'",
    )
    .bind(config.project_id.as_uuid())
    .fetch_all(db.meta.pool())
    .await
    .unwrap();
    assert_eq!(statuses, ["queued"]);
    db.drop().await;
}
