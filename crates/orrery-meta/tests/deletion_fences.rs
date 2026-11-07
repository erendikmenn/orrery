//! Transactional deletion/admission order against real Postgres.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]
mod common;

use common::TestDb;
use orrery_core::ids::{DatasetId, ExampleId, ProjectId, RuleId, WorkspaceScope};
use orrery_core::time::Timestamp;
use orrery_meta::{
    DatasetWrite, EvaluatorWrite, ExampleChange, ExampleValue, Examples, MetaError, NewDataset,
    NewExample, NewProject, RULE_DATASET_CONSTRAINT, RULE_PROJECT_CONSTRAINT, WriteError,
    WriteRejection,
};
use serde_json::json;
use sqlx::{PgConnection, PgPool};
use std::collections::BTreeMap;
use std::time::Duration;
use uuid::Uuid;

async fn rule(
    db: &TestDb,
    scope: &WorkspaceScope,
    project: Option<ProjectId>,
    dataset: Option<DatasetId>,
) -> Uuid {
    let evaluator = db.meta.evaluators().create(scope, &EvaluatorWrite {
        name: Uuid::now_v7().to_string(), description: None,
        config: serde_json::from_value(json!({"kind":"code","config":{"source":"def evaluate(run, example): return {'score': True}","timeout_seconds":1,"memory_mb":64}})).unwrap(),
        provider_credential_id: None, feedback_keys: vec!["score".into()],
    }).await.unwrap();
    sqlx::query_scalar("INSERT INTO evaluator_rules (workspace_id,evaluator_id,name,target_kind,project_id,dataset_id,watermark,settle_watermark) VALUES ($1,$2,'fence',$3,$4,$5,now(),now()) RETURNING id")
        .bind(scope.workspace_id().as_uuid()).bind(evaluator.id.as_uuid())
        .bind(if project.is_some() { "project" } else { "dataset" })
        .bind(project.map(|id| id.as_uuid())).bind(dataset.map(|id| id.as_uuid()))
        .fetch_one(db.pool()).await.unwrap()
}

async fn group(pool: &PgPool, scope: &WorkspaceScope) {
    sqlx::query("INSERT INTO job_groups(fairness_key,workspace_id) VALUES ($1,$2)")
        .bind(scope.workspace_id().to_string())
        .bind(scope.workspace_id().as_uuid())
        .execute(pool)
        .await
        .unwrap();
}

async fn enqueue(
    conn: &mut PgConnection,
    scope: WorkspaceScope,
    rule: Uuid,
) -> Result<Uuid, sqlx::Error> {
    sqlx::query_scalar("INSERT INTO jobs(workspace_id,kind,fairness_key,idempotency_key,rule_id) VALUES ($1,'evaluate_run',$2,$3,$4) RETURNING id")
        .bind(scope.workspace_id().as_uuid()).bind(scope.workspace_id().to_string())
        .bind(Uuid::now_v7().to_string()).bind(rule).fetch_one(conn).await
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn project_deletion_and_job_admission_serialize_in_both_orders() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    group(db.pool(), &scope).await;
    let first = db
        .meta
        .projects()
        .create(&scope, NewProject::named("delete-first"))
        .await
        .unwrap();
    let rule_id = rule(&db, &scope, Some(first.id), None).await;
    let mut deleting = db.pool().begin().await.unwrap();
    sqlx::query("UPDATE projects SET deleted_at=clock_timestamp() WHERE id=$1")
        .bind(first.id.as_uuid())
        .execute(&mut *deleting)
        .await
        .unwrap();
    let pool = db.pool().clone();
    let mut admission =
        tokio::spawn(
            async move { enqueue(&mut pool.acquire().await.unwrap(), scope, rule_id).await },
        );
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut admission)
            .await
            .is_err()
    );
    deleting.commit().await.unwrap();
    let error = MetaError::from(admission.await.unwrap().unwrap_err());
    assert!(error.violates("job_live_dependency"));
    let enabled: bool = sqlx::query_scalar("SELECT enabled FROM evaluator_rules WHERE id=$1")
        .bind(rule_id)
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert!(!enabled);

    let second = db
        .meta
        .projects()
        .create(&scope, NewProject::named("enqueue-first"))
        .await
        .unwrap();
    let rule_id = rule(&db, &scope, Some(second.id), None).await;
    let mut inserting = db.pool().begin().await.unwrap();
    let job = enqueue(&mut inserting, scope, rule_id).await.unwrap();
    let meta = db.meta.clone();
    let mut deletion = tokio::spawn(async move { meta.projects().delete(&scope, second.id).await });
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut deletion)
            .await
            .is_err()
    );
    inserting.commit().await.unwrap();
    assert!(deletion.await.unwrap().unwrap());
    let status: String = sqlx::query_scalar("SELECT status FROM jobs WHERE id=$1")
        .bind(job)
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(status, "cancelled");
    sqlx::query("DELETE FROM evaluator_rules WHERE id=$1")
        .bind(rule_id)
        .execute(db.pool())
        .await
        .unwrap();
    let provenance: (Option<Uuid>, Option<Uuid>) =
        sqlx::query_as("SELECT rule_id,origin_rule_id FROM jobs WHERE id=$1")
            .bind(job)
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(provenance, (None, Some(rule_id)));
    assert!(
        sqlx::query("UPDATE jobs SET origin_rule_id=NULL WHERE id=$1")
            .bind(job)
            .execute(db.pool())
            .await
            .is_err()
    );
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn dataset_deletion_disables_rules_cancels_pending_work_and_fences_new_work() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    group(db.pool(), &scope).await;
    let dataset = db
        .meta
        .datasets()
        .create(
            &scope,
            NewDataset {
                name: "deleted".into(),
                ..NewDataset::default()
            },
        )
        .await
        .unwrap();
    let rule_id = rule(&db, &scope, None, Some(dataset.id)).await;
    let job = enqueue(&mut db.pool().acquire().await.unwrap(), scope, rule_id)
        .await
        .unwrap();
    assert!(db.meta.datasets().delete(&scope, dataset.id).await.unwrap());
    let state: (String, Option<String>) =
        sqlx::query_as("SELECT status,last_error FROM jobs WHERE id=$1")
            .bind(job)
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(state, ("cancelled".into(), Some("dataset_deleted".into())));
    let enabled: bool = sqlx::query_scalar("SELECT enabled FROM evaluator_rules WHERE id=$1")
        .bind(rule_id)
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert!(!enabled);
    assert!(
        enqueue(&mut db.pool().acquire().await.unwrap(), scope, rule_id)
            .await
            .is_err()
    );
    db.drop().await;
}

/// The backfill columns of `rule`: status, finished, stop reason.
async fn backfill_of(pool: &PgPool, rule: Uuid) -> (String, bool, Option<String>) {
    sqlx::query_as(
        "SELECT backfill_status, backfill_finished_at IS NOT NULL, backfill_stop_reason \
         FROM evaluator_rules WHERE id=$1",
    )
    .bind(rule)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// What starting a backfill writes, for a transaction of the test's own.
const START_BACKFILL: &str = "UPDATE evaluator_rules SET backfill_from=now()-interval '1 hour', \
    backfill_to=now(), backfill_status='running', backfill_started_at=now(), \
    backfill_finished_at=NULL WHERE id=$1";

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn deleting_a_target_ends_its_running_backfills_with_a_reason() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    let rules = db.meta.evaluator_rules();
    let (from, to) = (Timestamp::from_micros(1), Timestamp::from_micros(2));
    let project = db
        .meta
        .projects()
        .create(&scope, NewProject::named("backfilled"))
        .await
        .unwrap();
    let dataset = db
        .meta
        .datasets()
        .create(
            &scope,
            NewDataset {
                name: "backfilled".into(),
                ..NewDataset::default()
            },
        )
        .await
        .unwrap();
    let of_project = rule(&db, &scope, Some(project.id), None).await;
    let of_dataset = rule(&db, &scope, None, Some(dataset.id)).await;
    for id in [of_project, of_dataset] {
        let id = RuleId::from_uuid(id);
        rules.start_backfill(&scope, id, from, to).await.unwrap();
    }
    assert!(db.meta.projects().delete(&scope, project.id).await.unwrap());
    assert!(db.meta.datasets().delete(&scope, dataset.id).await.unwrap());
    let ended = ("done".to_owned(), true, Some("target_deleted".to_owned()));
    assert_eq!(backfill_of(db.pool(), of_project).await, ended);
    assert_eq!(backfill_of(db.pool(), of_dataset).await, ended);
    // A deleted target takes no new backfill, and keeps the reason.
    let refused = rules
        .start_backfill(&scope, RuleId::from_uuid(of_project), from, to)
        .await
        .unwrap_err();
    assert!(refused.violates(RULE_PROJECT_CONSTRAINT), "{refused}");
    let refused = rules
        .start_backfill(&scope, RuleId::from_uuid(of_dataset), from, to)
        .await
        .unwrap_err();
    assert!(refused.violates(RULE_DATASET_CONSTRAINT), "{refused}");
    assert_eq!(backfill_of(db.pool(), of_project).await, ended);

    // Pointed at a live target it may run again, and that clears the reason.
    let live = db
        .meta
        .projects()
        .create(&scope, NewProject::named("backfilled-again"))
        .await
        .unwrap();
    sqlx::query("UPDATE evaluator_rules SET project_id=$2 WHERE id=$1")
        .bind(of_project)
        .bind(live.id.as_uuid())
        .execute(db.pool())
        .await
        .unwrap();
    rules
        .start_backfill(&scope, RuleId::from_uuid(of_project), from, to)
        .await
        .unwrap();
    assert_eq!(
        backfill_of(db.pool(), of_project).await,
        ("running".to_owned(), false, None)
    );

    // A backfill that had finished its range keeps its plain ending.
    let finished = db
        .meta
        .projects()
        .create(&scope, NewProject::named("backfilled-whole"))
        .await
        .unwrap();
    let whole = rule(&db, &scope, Some(finished.id), None).await;
    rules
        .start_backfill(&scope, RuleId::from_uuid(whole), from, to)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE evaluator_rules SET backfill_status='done', backfill_finished_at=now() WHERE id=$1",
    )
    .bind(whole)
    .execute(db.pool())
    .await
    .unwrap();
    assert!(
        db.meta
            .projects()
            .delete(&scope, finished.id)
            .await
            .unwrap()
    );
    assert_eq!(
        backfill_of(db.pool(), whole).await,
        ("done".to_owned(), true, None)
    );
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn project_deletion_and_backfill_start_serialize_in_both_orders() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    let first = db
        .meta
        .projects()
        .create(&scope, NewProject::named("delete-first"))
        .await
        .unwrap();
    let rule_id = rule(&db, &scope, Some(first.id), None).await;
    let mut deleting = db.pool().begin().await.unwrap();
    sqlx::query("UPDATE projects SET deleted_at=clock_timestamp() WHERE id=$1")
        .bind(first.id.as_uuid())
        .execute(&mut *deleting)
        .await
        .unwrap();
    let pool = db.pool().clone();
    let mut start = tokio::spawn(async move {
        sqlx::query(START_BACKFILL)
            .bind(rule_id)
            .execute(&pool)
            .await
            .map(|_| ())
    });
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut start)
            .await
            .is_err()
    );
    deleting.commit().await.unwrap();
    let refused = MetaError::from(start.await.unwrap().unwrap_err());
    assert!(refused.violates(RULE_PROJECT_CONSTRAINT), "{refused}");

    let second = db
        .meta
        .projects()
        .create(&scope, NewProject::named("start-first"))
        .await
        .unwrap();
    let rule_id = rule(&db, &scope, Some(second.id), None).await;
    let mut starting = db.pool().begin().await.unwrap();
    sqlx::query(START_BACKFILL)
        .bind(rule_id)
        .execute(&mut *starting)
        .await
        .unwrap();
    let meta = db.meta.clone();
    let mut deletion = tokio::spawn(async move { meta.projects().delete(&scope, second.id).await });
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut deletion)
            .await
            .is_err()
    );
    starting.commit().await.unwrap();
    assert!(deletion.await.unwrap().unwrap());
    assert_eq!(
        backfill_of(db.pool(), rule_id).await,
        ("done".to_owned(), true, Some("target_deleted".to_owned()))
    );
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn experiment_deletion_cancels_queued_jobs_of_dataset_rules() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    group(db.pool(), &scope).await;
    let dataset = db
        .meta
        .datasets()
        .create(
            &scope,
            NewDataset {
                name: "kept".into(),
                ..NewDataset::default()
            },
        )
        .await
        .unwrap();
    let experiment = db
        .meta
        .projects()
        .create(&scope, NewProject::named("experiment"))
        .await
        .unwrap();
    let rule_id = rule(&db, &scope, None, Some(dataset.id)).await;
    // A dataset rule's job on an experiment's run: not the runner's own.
    let job: Uuid = sqlx::query_scalar("INSERT INTO jobs(workspace_id,kind,fairness_key,idempotency_key,rule_id,experiment_id) VALUES ($1,'evaluate_run',$2,$3,$4,$5) RETURNING id")
        .bind(scope.workspace_id().as_uuid()).bind(scope.workspace_id().to_string())
        .bind(Uuid::now_v7().to_string()).bind(rule_id).bind(experiment.id.as_uuid())
        .fetch_one(db.pool()).await.unwrap();
    assert!(
        db.meta
            .projects()
            .delete(&scope, experiment.id)
            .await
            .unwrap()
    );
    let state: (String, Option<String>, Option<Uuid>, Option<Uuid>) = sqlx::query_as(
        "SELECT status,last_error,experiment_id,origin_experiment_id FROM jobs WHERE id=$1",
    )
    .bind(job)
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(
        state,
        (
            "cancelled".into(),
            Some("project_deleted".into()),
            None,
            Some(experiment.id.as_uuid())
        )
    );
    // The rule itself is the dataset's, which lives on.
    let enabled: bool = sqlx::query_scalar("SELECT enabled FROM evaluator_rules WHERE id=$1")
        .bind(rule_id)
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert!(enabled);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn serialization_conflicts_are_retryable_and_roll_back_the_losing_operation() {
    use orrery_core::error::{ErrorCode, HasErrorCode as _};
    let db = TestDb::new().await;
    let scope = db.scope().await;
    let project = db
        .meta
        .projects()
        .create(&scope, NewProject::named("original"))
        .await
        .unwrap();
    let mut old = db.pool().begin().await.unwrap();
    sqlx::query("SET TRANSACTION ISOLATION LEVEL SERIALIZABLE")
        .execute(&mut *old)
        .await
        .unwrap();
    let _: String = sqlx::query_scalar("SELECT name FROM projects WHERE id=$1")
        .bind(project.id.as_uuid())
        .fetch_one(&mut *old)
        .await
        .unwrap();
    sqlx::query("UPDATE projects SET name='committed' WHERE id=$1")
        .bind(project.id.as_uuid())
        .execute(db.pool())
        .await
        .unwrap();
    let error = sqlx::query("UPDATE projects SET name='loser' WHERE id=$1")
        .bind(project.id.as_uuid())
        .execute(&mut *old)
        .await
        .unwrap_err();
    assert_eq!(MetaError::from(error).error_code(), ErrorCode::Unavailable);
    old.rollback().await.unwrap();
    assert_eq!(
        db.meta
            .projects()
            .get(&scope, project.id)
            .await
            .unwrap()
            .unwrap()
            .name,
        "committed"
    );
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn dataset_deletion_and_example_commit_serialize_in_both_orders() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    let create = |dataset, id| DatasetWrite {
        dataset_id: dataset,
        changes: vec![ExampleChange::Create(NewExample {
            id,
            created_at: None,
            inputs: ExampleValue::Inline("{}".to_owned()),
            outputs: None,
            metadata: serde_json::Map::new(),
            splits: vec!["base".to_owned()],
            source_run_id: None,
            attachments: BTreeMap::new(),
        })],
    };

    // Deletion first: the waiting write sees the tombstone and leaves nothing.
    let first = db
        .meta
        .datasets()
        .create(
            &scope,
            NewDataset {
                name: "delete-first".to_owned(),
                ..NewDataset::default()
            },
        )
        .await
        .unwrap();
    let mut deleting = db.pool().begin().await.unwrap();
    sqlx::query("UPDATE datasets SET deleted_at=clock_timestamp() WHERE id=$1")
        .bind(first.id.as_uuid())
        .execute(&mut *deleting)
        .await
        .unwrap();
    let (meta, id) = (db.meta.clone(), ExampleId::new_v7());
    let write = create(first.id, id);
    let mut writing = tokio::spawn(async move { meta.examples().write(&scope, vec![write]).await });
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut writing)
            .await
            .is_err()
    );
    deleting.commit().await.unwrap();
    assert!(matches!(
        writing.await.unwrap(),
        Err(WriteError::Rejected(WriteRejection::DatasetNotFound(_)))
    ));
    let examples: i64 = sqlx::query_scalar("SELECT count(*) FROM examples WHERE dataset_id=$1")
        .bind(first.id.as_uuid())
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(examples, 0);

    // Commit first: the write succeeds, then deletion hides what it wrote.
    let second = db
        .meta
        .datasets()
        .create(
            &scope,
            NewDataset {
                name: "commit-first".to_owned(),
                ..NewDataset::default()
            },
        )
        .await
        .unwrap();
    let id = ExampleId::new_v7();
    let mut committing = db.pool().begin().await.unwrap();
    Examples::write_with(&mut committing, &scope, vec![create(second.id, id)])
        .await
        .unwrap();
    let meta = db.meta.clone();
    let mut deletion = tokio::spawn(async move { meta.datasets().delete(&scope, second.id).await });
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut deletion)
            .await
            .is_err()
    );
    committing.commit().await.unwrap();
    assert!(deletion.await.unwrap().unwrap());
    assert_eq!(
        db.meta.examples().dataset_of(&scope, id).await.unwrap(),
        None
    );
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn soft_deleting_an_experiment_clears_its_jobs_association_and_keeps_their_provenance() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    group(db.pool(), &scope).await;
    let dataset = db
        .meta
        .datasets()
        .create(
            &scope,
            NewDataset {
                name: "associated".into(),
                ..NewDataset::default()
            },
        )
        .await
        .unwrap();
    let experiment = db
        .meta
        .projects()
        .create(
            &scope,
            NewProject {
                experiment: Some(orrery_meta::ExperimentDataset {
                    dataset_id: dataset.id,
                    version: None,
                }),
                ..NewProject::named("associated")
            },
        )
        .await
        .unwrap();
    let job: Uuid = sqlx::query_scalar("INSERT INTO jobs(workspace_id,kind,fairness_key,idempotency_key,experiment_id,status,finished_at) VALUES ($1,'evaluate_run',$2,$3,$4,'succeeded',now()) RETURNING id")
        .bind(scope.workspace_id().as_uuid()).bind(scope.workspace_id().to_string())
        .bind(Uuid::now_v7().to_string()).bind(experiment.id.as_uuid())
        .fetch_one(db.pool()).await.unwrap();
    assert!(
        db.meta
            .projects()
            .delete(&scope, experiment.id)
            .await
            .unwrap()
    );
    let kept: (String, Option<Uuid>, Option<Uuid>) =
        sqlx::query_as("SELECT status,experiment_id,origin_experiment_id FROM jobs WHERE id=$1")
            .bind(job)
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(
        kept,
        ("succeeded".into(), None, Some(experiment.id.as_uuid()))
    );
    db.drop().await;
}
