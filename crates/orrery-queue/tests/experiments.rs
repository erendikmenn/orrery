//! Transactional experiment operations against real Postgres.
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::too_many_lines)]

use orrery_core::ids::{CredentialId, ProjectId, WorkspaceScope};
use orrery_core::job::{JobKind, JobStatus, RateLimit};
use orrery_core::time::Timestamp;
use orrery_meta::NewProject;
use orrery_meta::testing::TestDatabase;
use orrery_queue::{
    Failure, Fence, Holder, JobQueue, LeaseRequest, NewJob, QueueConfig, QueueError,
};
use serde_json::json;
use std::time::Duration;

async fn setup() -> (TestDatabase, JobQueue, WorkspaceScope, ProjectId) {
    let db = TestDatabase::create().await;
    let org = db.meta.organizations().create("test").await.unwrap();
    let ws = db.meta.workspaces().create(org.id, "test").await.unwrap();
    #[allow(clippy::disallowed_methods)]
    let scope = ws.scope();
    let project = db
        .meta
        .projects()
        .create(&scope, NewProject::named("experiment"))
        .await
        .unwrap();
    let queue = JobQueue::new(db.meta.pool().clone(), QueueConfig::default());
    (db, queue, scope, project.id)
}

fn target(project: ProjectId, key: &str) -> NewJob {
    let mut job = NewJob::new(JobKind::new(JobKind::RUN_EXPERIMENT_TARGET).unwrap(), key);
    job.experiment_id = Some(project);
    job.runner_owned = true;
    job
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
async fn completion_and_failure_roll_back_with_the_surrounding_transaction() {
    let (db, q, scope, project) = setup().await;
    q.enqueue(&scope, &[target(project, "one")]).await.unwrap();
    let leased = q.lease(&request()).await.unwrap().remove(0);
    let fence = fence(&leased.job);
    assert_eq!(q.leased_job(&fence).await.unwrap().id, leased.job.id);
    let mut wrong = fence.clone();
    wrong.attempt += 1;
    assert!(matches!(
        q.leased_job(&wrong).await,
        Err(QueueError::LeaseLost)
    ));
    let mut tx = db.meta.pool().begin().await.unwrap();
    q.complete_with(&mut tx, &fence, &json!({"run_id": "r"}))
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    assert!(
        q.job_access(&leased.key, Some("token"))
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(
        q.leased_job(&fence).await.unwrap().status,
        JobStatus::Leased
    );
    let failure = Failure {
        error: "failed".into(),
        retryable: false,
        retry_after: None,
    };
    let mut tx = db.meta.pool().begin().await.unwrap();
    q.fail_with(&mut tx, &fence, &failure).await.unwrap();
    tx.rollback().await.unwrap();
    assert!(
        q.job_access(&leased.key, Some("token"))
            .await
            .unwrap()
            .is_some()
    );
    q.complete(&fence, &json!({})).await.unwrap();
    assert!(
        q.job_access(&leased.key, Some("token"))
            .await
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        q.leased_job(&fence).await,
        Err(QueueError::LeaseLost)
    ));
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn retry_counts_and_cutoffs_keep_target_retries_bounded() {
    let (db, q, scope, project) = setup().await;
    let mut eval = target(project, "eval");
    eval.kind = JobKind::new(JobKind::EVALUATE_RUN).unwrap();
    q.enqueue(&scope, &[target(project, "a"), target(project, "b"), eval])
        .await
        .unwrap();
    let jobs = q.lease(&request()).await.unwrap();
    for job in jobs {
        q.fail(
            &fence(&job.job),
            &Failure {
                error: "failure".into(),
                retryable: false,
                retry_after: None,
            },
        )
        .await
        .unwrap();
    }
    let counts = q.experiment_stats(&scope, &[project]).await.unwrap()[&project];
    assert_eq!(counts.targets.failed, 2);
    assert_eq!(counts.evaluations.failed, 1);
    let mut tx = db.meta.pool().begin().await.unwrap();
    assert_eq!(
        q.retry_experiment_targets_with(&mut tx, &scope, project, Timestamp::from_micros(0), 100)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        q.retry_experiment_targets_with(&mut tx, &scope, project, Timestamp::now(), 1)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        q.retry_experiment_evaluations_with(&mut tx, &scope, project)
            .await
            .unwrap(),
        1
    );
    let counts = orrery_queue::experiment_stats_with(&mut tx, &scope, &[project])
        .await
        .unwrap()[&project];
    assert_eq!(counts.targets.queued, 1);
    assert_eq!(counts.targets.failed, 1);
    assert_eq!(counts.evaluations.queued, 1);
    tx.rollback().await.unwrap();
    assert_eq!(
        q.experiment_stats(&scope, &[project]).await.unwrap()[&project]
            .targets
            .failed,
        2
    );
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn cancellation_refunds_leases_revokes_keys_and_is_tenant_scoped() {
    let (db, q, scope, project) = setup().await;
    let credential = CredentialId::new_v7();
    let limit = RateLimit::requests(credential, 2);
    let mut a = target(project, "a");
    a.rate_limits = vec![limit.clone()];
    let mut b = target(project, "b");
    b.rate_limits = vec![limit.clone()];
    q.enqueue(&scope, &[a, b, target(project, "queued")])
        .await
        .unwrap();
    let mut req = request();
    req.max_jobs = 2;
    let leased = q.lease(&req).await.unwrap();
    assert_eq!(leased.len(), 2);
    let org = db.meta.organizations().create("other").await.unwrap();
    let other = db.meta.workspaces().create(org.id, "other").await.unwrap();
    #[allow(clippy::disallowed_methods)]
    let other_scope = other.scope();
    let mut tx = db.meta.pool().begin().await.unwrap();
    assert_eq!(
        q.cancel_experiment_with(&mut tx, &other_scope, project)
            .await
            .unwrap(),
        0
    );
    assert!(
        orrery_queue::experiment_stats_with(&mut tx, &other_scope, &[project])
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        q.cancel_experiment_with(&mut tx, &scope, project)
            .await
            .unwrap(),
        3
    );
    tx.rollback().await.unwrap();
    for job in &leased {
        assert!(
            q.job_access(&job.key, Some("token"))
                .await
                .unwrap()
                .is_some()
        );
    }
    let mut tx = db.meta.pool().begin().await.unwrap();
    assert_eq!(
        q.cancel_experiment_with(&mut tx, &scope, project)
            .await
            .unwrap(),
        3
    );
    tx.commit().await.unwrap();
    for job in &leased {
        assert!(
            q.job_access(&job.key, Some("token"))
                .await
                .unwrap()
                .is_none()
        );
    }
    assert_eq!(
        q.experiment_stats(&scope, &[project]).await.unwrap()[&project]
            .targets
            .cancelled,
        3
    );
    assert!(q.bucket_level(&limit.key).await.unwrap() > 1.99);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn deleting_a_rule_does_not_transfer_its_jobs_to_the_experiment_runner() {
    let (db, q, scope, project) = setup().await;
    let evaluator = db.meta.evaluators().create(&scope, &orrery_meta::EvaluatorWrite {
        name: "code".into(), description: None,
        config: serde_json::from_value(json!({"kind":"code", "config":{
            "source":"def evaluate(run, example): return {'ok': True}", "timeout_seconds": 1, "memory_mb": 64
        }})).unwrap(),
        provider_credential_id: None, feedback_keys: vec!["ok".into()],
    }).await.unwrap();
    let rule = db
        .meta
        .evaluator_rules()
        .create(
            &scope,
            &orrery_meta::RuleWrite {
                name: "rule".into(),
                evaluator_id: evaluator.id,
                enabled: true,
                target: orrery_core::rule::RuleTarget::Experiment(project),
                filter: None,
                sampling_rate: 1.0,
                grace_seconds: 0,
            },
        )
        .await
        .unwrap();
    let mut job = target(project, "rule-job");
    job.kind = JobKind::new(JobKind::EVALUATE_RUN).unwrap();
    job.runner_owned = false;
    job.rule_id = Some(rule.id);
    let id = q.enqueue(&scope, &[job]).await.unwrap()[0].id;
    let mut tx = db.meta.pool().begin().await.unwrap();
    orrery_meta::EvaluatorRules::delete_with(&mut tx, &scope, rule.id)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let stored = q.get(&scope, id).await.unwrap().unwrap();
    assert!(stored.rule_id.is_none() && !stored.runner_owned);
    assert!(
        q.experiment_stats(&scope, &[project])
            .await
            .unwrap()
            .is_empty()
    );
    let mut tx = db.meta.pool().begin().await.unwrap();
    assert_eq!(
        q.cancel_experiment_with(&mut tx, &scope, project)
            .await
            .unwrap(),
        0
    );
    tx.commit().await.unwrap();
    assert_eq!(
        q.get(&scope, id).await.unwrap().unwrap().status,
        JobStatus::Cancelled
    );
    db.drop().await;
}
