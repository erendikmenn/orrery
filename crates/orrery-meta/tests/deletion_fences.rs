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
use sqlx::{AssertSqlSafe, PgConnection, PgPool};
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

/// One row of the race matrix: the admission of dependent work and the
/// deletion that fences it, as the statements each side runs.
struct Race {
    admit: String,
    delete: String,
}

impl Race {
    async fn run(pool: &PgPool, sql: &str) -> Result<(), sqlx::Error> {
        sqlx::query(AssertSqlSafe(sql.to_owned()))
            .execute(pool)
            .await
            .map(|_| ())
    }

    /// Runs `first` in an open transaction, checks that `second` waits for
    /// it, commits, and returns what `second` did.
    async fn second_of(pool: &PgPool, first: &str, second: &str) -> Result<(), sqlx::Error> {
        let mut tx = pool.begin().await.unwrap();
        sqlx::query(AssertSqlSafe(first.to_owned()))
            .execute(&mut *tx)
            .await
            .unwrap();
        let (waiting, sql) = (pool.clone(), second.to_owned());
        let mut task = tokio::spawn(async move { Self::run(&waiting, &sql).await });
        assert!(
            tokio::time::timeout(Duration::from_millis(100), &mut task)
                .await
                .is_err(),
            "{second} did not wait for {first}"
        );
        tx.commit().await.unwrap();
        task.await.unwrap()
    }

    /// Deletion first: the admission waits for it, then is refused.
    async fn delete_first(&self, pool: &PgPool) {
        let refused = Self::second_of(pool, &self.delete, &self.admit)
            .await
            .unwrap_err();
        let refused = MetaError::from(refused);
        assert!(refused.violates("job_live_dependency"), "{refused}");
    }

    /// Admission first: the deletion waits for it, then fences what it did.
    async fn admit_first(&self, pool: &PgPool) {
        Self::second_of(pool, &self.admit, &self.delete)
            .await
            .unwrap();
    }
}

fn job_sql(
    scope: &WorkspaceScope,
    key: &str,
    kind: &str,
    rule: Option<Uuid>,
    experiment: Option<ProjectId>,
    runner_owned: bool,
) -> String {
    let id = |value: Option<String>| value.map_or("NULL".to_owned(), |id| format!("'{id}'"));
    format!(
        "INSERT INTO jobs (workspace_id, kind, fairness_key, idempotency_key, rule_id, \
             experiment_id, runner_owned) VALUES ('{ws}', '{kind}', '{ws}', '{key}', {rule}, \
             {experiment}, {runner_owned})",
        ws = scope.workspace_id(),
        rule = id(rule.map(|rule| rule.to_string())),
        experiment = id(experiment.map(|project| project.to_string())),
    )
}

/// The status and error of the job with idempotency key `key`.
async fn job_state(pool: &PgPool, key: &str) -> (String, Option<String>) {
    sqlx::query_as("SELECT status, last_error FROM jobs WHERE idempotency_key = $1")
        .bind(key)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn dataset_named(db: &TestDb, scope: &WorkspaceScope, name: &str) -> DatasetId {
    db.meta
        .datasets()
        .create(
            scope,
            NewDataset {
                name: name.into(),
                ..NewDataset::default()
            },
        )
        .await
        .unwrap()
        .id
}

async fn experiment_of(
    db: &TestDb,
    scope: &WorkspaceScope,
    dataset: DatasetId,
    name: &str,
) -> ProjectId {
    db.meta
        .projects()
        .create(
            scope,
            NewProject {
                experiment: Some(orrery_meta::ExperimentDataset {
                    dataset_id: dataset,
                    version: None,
                }),
                ..NewProject::named(name)
            },
        )
        .await
        .unwrap()
        .id
}

fn delete_project(id: ProjectId) -> String {
    format!("UPDATE projects SET deleted_at = clock_timestamp() WHERE id = '{id}'")
}

fn delete_dataset(id: DatasetId) -> String {
    format!("UPDATE datasets SET deleted_at = clock_timestamp() WHERE id = '{id}'")
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn row_3_experiment_deletion_and_its_job_admission_race_in_both_orders() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    group(db.pool(), &scope).await;
    let dataset = dataset_named(&db, &scope, "row-3").await;
    let first = experiment_of(&db, &scope, dataset, "row-3-a").await;
    let job = job_sql(&scope, "row-3-a", "evaluate_run", None, Some(first), false);
    Race {
        admit: job,
        delete: delete_project(first),
    }
    .delete_first(db.pool())
    .await;
    let second = experiment_of(&db, &scope, dataset, "row-3-b").await;
    let job = job_sql(&scope, "row-3-b", "evaluate_run", None, Some(second), false);
    Race {
        admit: job,
        delete: delete_project(second),
    }
    .admit_first(db.pool())
    .await;
    assert_eq!(
        job_state(db.pool(), "row-3-b").await,
        ("cancelled".into(), Some("project_deleted".into()))
    );
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn row_5_dataset_deletion_and_its_rule_job_admission_race_in_both_orders() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    group(db.pool(), &scope).await;
    let first = dataset_named(&db, &scope, "row-5-a").await;
    let rule_a = rule(&db, &scope, None, Some(first)).await;
    Race {
        admit: job_sql(&scope, "row-5-a", "evaluate_run", Some(rule_a), None, false),
        delete: delete_dataset(first),
    }
    .delete_first(db.pool())
    .await;
    let second = dataset_named(&db, &scope, "row-5-b").await;
    let rule_b = rule(&db, &scope, None, Some(second)).await;
    Race {
        admit: job_sql(&scope, "row-5-b", "evaluate_run", Some(rule_b), None, false),
        delete: delete_dataset(second),
    }
    .admit_first(db.pool())
    .await;
    assert_eq!(
        job_state(db.pool(), "row-5-b").await,
        ("cancelled".into(), Some("dataset_deleted".into()))
    );
    db.drop().await;
}

/// A running runner of experiment `project` on `dataset`.
async fn runner(db: &TestDb, scope: &WorkspaceScope, project: ProjectId, dataset: DatasetId) {
    sqlx::query(
        "INSERT INTO experiment_runners (project_id, workspace_id, dataset_id, dataset_version, \
             target, repetitions, max_concurrency, planned_runs) \
         VALUES ($1, $2, $3, 1, '{}', 1, 1, 1)",
    )
    .bind(project.as_uuid())
    .bind(scope.workspace_id().as_uuid())
    .bind(dataset.as_uuid())
    .execute(db.pool())
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn row_6_dataset_deletion_and_a_target_job_race_in_both_orders() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    group(db.pool(), &scope).await;
    let target = "run_experiment_target";
    let first = dataset_named(&db, &scope, "row-6-a").await;
    let experiment_a = experiment_of(&db, &scope, first, "row-6-a").await;
    runner(&db, &scope, experiment_a, first).await;
    Race {
        admit: job_sql(&scope, "row-6-a", target, None, Some(experiment_a), true),
        delete: delete_dataset(first),
    }
    .delete_first(db.pool())
    .await;
    let second = dataset_named(&db, &scope, "row-6-b").await;
    let experiment_b = experiment_of(&db, &scope, second, "row-6-b").await;
    runner(&db, &scope, experiment_b, second).await;
    Race {
        admit: job_sql(&scope, "row-6-b", target, None, Some(experiment_b), true),
        delete: delete_dataset(second),
    }
    .admit_first(db.pool())
    .await;
    assert_eq!(
        job_state(db.pool(), "row-6-b").await,
        ("failed".into(), Some("dataset_deleted".into()))
    );
    let reason: Option<String> =
        sqlx::query_scalar("SELECT stop_reason FROM experiment_runners WHERE project_id = $1")
            .bind(experiment_b.as_uuid())
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(reason.as_deref(), Some("dataset_deleted"));
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn row_9_evaluator_deletion_and_its_rule_job_admission_race_in_both_orders() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    group(db.pool(), &scope).await;
    let project = db
        .meta
        .projects()
        .create(&scope, NewProject::named("row-9"))
        .await
        .unwrap();
    let evaluator_of = async |rule: Uuid| -> Uuid {
        sqlx::query_scalar("SELECT evaluator_id FROM evaluator_rules WHERE id = $1")
            .bind(rule)
            .fetch_one(db.pool())
            .await
            .unwrap()
    };
    let delete_evaluator = |id: Uuid| {
        format!(
            "UPDATE evaluators SET deleted_at = clock_timestamp(), provider_credential_id = NULL WHERE id = '{id}'"
        )
    };
    let rule_a = rule(&db, &scope, Some(project.id), None).await;
    // The rule goes with its evaluator, which is what admission finds.
    Race {
        admit: job_sql(&scope, "row-9-a", "evaluate_run", Some(rule_a), None, false),
        delete: delete_evaluator(evaluator_of(rule_a).await),
    }
    .delete_first(db.pool())
    .await;
    let rule_b = rule(&db, &scope, Some(project.id), None).await;
    Race {
        admit: job_sql(&scope, "row-9-b", "evaluate_run", Some(rule_b), None, false),
        delete: delete_evaluator(evaluator_of(rule_b).await),
    }
    .admit_first(db.pool())
    .await;
    assert_eq!(
        job_state(db.pool(), "row-9-b").await,
        ("cancelled".into(), Some("rule_deleted".into()))
    );
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn row_18_a_dataset_rule_job_of_a_deleted_experiment_races_in_both_orders() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    group(db.pool(), &scope).await;
    let dataset = dataset_named(&db, &scope, "row-18").await;
    let dataset_rule = rule(&db, &scope, None, Some(dataset)).await;
    let first = experiment_of(&db, &scope, dataset, "row-18-a").await;
    Race {
        admit: job_sql(
            &scope,
            "row-18-a",
            "evaluate_run",
            Some(dataset_rule),
            Some(first),
            false,
        ),
        delete: delete_project(first),
    }
    .delete_first(db.pool())
    .await;
    let second = experiment_of(&db, &scope, dataset, "row-18-b").await;
    Race {
        admit: job_sql(
            &scope,
            "row-18-b",
            "evaluate_run",
            Some(dataset_rule),
            Some(second),
            false,
        ),
        delete: delete_project(second),
    }
    .admit_first(db.pool())
    .await;
    assert_eq!(
        job_state(db.pool(), "row-18-b").await,
        ("cancelled".into(), Some("project_deleted".into()))
    );
    let enabled: bool = sqlx::query_scalar("SELECT enabled FROM evaluator_rules WHERE id = $1")
        .bind(dataset_rule)
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert!(enabled, "a rule of a live dataset stays enabled");
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_deletion_fences_only_its_own_workspace() {
    let db = TestDb::new().await;
    let (mine, theirs) = (db.scope().await, db.scope().await);
    assert_ne!(mine.workspace_id(), theirs.workspace_id());
    group(db.pool(), &mine).await;
    group(db.pool(), &theirs).await;
    let rules = db.meta.evaluator_rules();
    let (from, to) = (Timestamp::from_micros(1), Timestamp::from_micros(2));
    let mut targets = Vec::new();
    for scope in [&mine, &theirs] {
        let project = db
            .meta
            .projects()
            .create(scope, NewProject::named("same-name"))
            .await
            .unwrap();
        let dataset = dataset_named(&db, scope, "same-name").await;
        let of_project = rule(&db, scope, Some(project.id), None).await;
        let of_dataset = rule(&db, scope, None, Some(dataset)).await;
        for id in [of_project, of_dataset] {
            rules
                .start_backfill(scope, RuleId::from_uuid(id), from, to)
                .await
                .unwrap();
        }
        let key = scope.workspace_id().to_string();
        let job = job_sql(scope, &key, "evaluate_run", Some(of_project), None, false);
        Race::run(db.pool(), &job).await.unwrap();
        targets.push((project.id, dataset, of_project, of_dataset, key));
    }
    let (project, dataset, ..) = &targets[0];
    assert!(db.meta.projects().delete(&mine, *project).await.unwrap());
    assert!(db.meta.datasets().delete(&mine, *dataset).await.unwrap());
    // The ids of one workspace mean nothing in the other.
    let foreign = &targets[1];
    assert!(!db.meta.projects().delete(&mine, foreign.0).await.unwrap());
    assert!(!db.meta.datasets().delete(&mine, foreign.1).await.unwrap());

    // A name's deletion and tombstones are per workspace too (row 4).
    let projects = db.meta.projects();
    let state = projects.name_state(&mine, "same-name").await.unwrap();
    assert_eq!(state.live, None);
    assert!(state.deleted_at.is_some());
    let state = projects.name_state(&theirs, "same-name").await.unwrap();
    assert_eq!(state.live, Some(foreign.0));
    assert_eq!(state.deleted_at, None);
    let of = |scope, id| projects.is_tombstone_of(scope, id, "same-name");
    assert!(of(&mine, *project).await.unwrap());
    assert!(!of(&theirs, *project).await.unwrap());

    let (_, _, of_project, of_dataset, key) = &targets[1];
    for rule in [of_project, of_dataset] {
        assert_eq!(
            backfill_of(db.pool(), *rule).await,
            ("running".to_owned(), false, None)
        );
    }
    assert_eq!(job_state(db.pool(), key).await, ("queued".into(), None));
    db.drop().await;
}
