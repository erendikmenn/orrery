//! Evaluators, their revisions and evaluator rules against a real
//! Postgres (`docs/adr/0016-evaluator-revisions-rules-and-the-rule-scheduler.md`,
//! `docs/contracts/data-model.md` section 12), and the scheduler's
//! leadership lock.

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]
// The scenarios read best as one block each.
#![allow(clippy::too_many_lines)]

mod common;

use std::collections::BTreeMap;
use std::time::Duration;

use common::TestDb;
use orrery_core::crypto::{LocalKeyWrapper, MasterKey};
use orrery_core::dataset::DataType;
use orrery_core::evaluator::EvaluatorConfig;
use orrery_core::filter::RunFilter;
use orrery_core::ids::{CredentialId, RunId, WorkspaceScope};
use orrery_core::rule::{RuleCursor, RuleTarget};
use orrery_core::secret::SecretString;
use orrery_core::time::Timestamp;
use orrery_meta::{
    BackfillStatus, CREDENTIAL_IN_USE_CONSTRAINT, EVALUATOR_CREDENTIAL_CONSTRAINT,
    EVALUATOR_NAME_CONSTRAINT, EvaluatorRules, EvaluatorWrite, Evaluators, ExperimentDataset,
    LeaderLock, MetaError, NewCredential, NewDataset, NewProject, RULE_EVALUATOR_CONSTRAINT,
    RULE_PROJECT_CONSTRAINT, RuleFilter, RuleWrite, ScanPass,
};
use serde_json::json;

fn keys() -> LocalKeyWrapper {
    LocalKeyWrapper::new(MasterKey::new(&[7; 32]).unwrap(), Vec::new())
}

async fn credential(db: &TestDb, scope: &WorkspaceScope, name: &str) -> CredentialId {
    db.meta
        .provider_credentials()
        .create(
            scope,
            NewCredential {
                name: name.to_owned(),
                base_url: "https://openrouter.ai/api/v1".to_owned(),
                default_model: None,
                extra_headers: BTreeMap::new(),
                requests_per_minute: None,
                tokens_per_minute: None,
                api_key: SecretString::new("sk-test".to_owned()),
            },
            &keys(),
        )
        .await
        .unwrap()
        .id
}

/// A judge whose properties are written out of alphabetical order.
fn judge(credential: CredentialId, name: &str) -> EvaluatorWrite {
    let config: EvaluatorConfig = serde_json::from_str(
        r#"{"kind": "llm_judge", "config": {
            "messages": [{"role": "user", "content": "Grade {{outputs.answer}}"}],
            "output_schema": {"type": "object", "properties": {
                "reasoning": {"type": "string"}, "correct": {"type": "boolean"},
                "accuracy": {"type": "number", "minimum": 0, "maximum": 1}}},
            "comment_field": "reasoning", "model": "anthropic/claude-haiku-5.5"}}"#,
    )
    .unwrap();
    let feedback_keys = config.feedback_keys(&[]).unwrap();
    EvaluatorWrite {
        name: name.to_owned(),
        description: Some("grades answers".to_owned()),
        config,
        provider_credential_id: Some(credential),
        feedback_keys,
    }
}

fn code(name: &str) -> EvaluatorWrite {
    let config: EvaluatorConfig = serde_json::from_value(json!({"kind": "code", "config": {
        "source": "def evaluate(run, example):\n    return {'key': 'len', 'score': 1}\n"}}))
    .unwrap();
    EvaluatorWrite {
        name: name.to_owned(),
        description: None,
        config,
        provider_credential_id: None,
        feedback_keys: vec!["len".to_owned()],
    }
}

fn order(write: &EvaluatorConfig) -> Vec<String> {
    match write {
        EvaluatorConfig::LlmJudge(judge) => {
            judge.output_schema.names().map(str::to_owned).collect()
        }
        EvaluatorConfig::Code(_) => Vec::new(),
    }
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn evaluators_keep_every_revision_and_their_output_order() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    let other = db.scope().await;
    let evaluators = db.meta.evaluators();
    let cred = credential(&db, &scope, "or").await;

    let created = evaluators
        .create(&scope, &judge(cred, "judge"))
        .await
        .unwrap();
    assert_eq!(created.revision, 1);
    assert_eq!(created.feedback_keys, ["correct", "accuracy"]);
    assert_eq!(order(&created.config), ["reasoning", "correct", "accuracy"]);
    let read = evaluators.get(&scope, created.id).await.unwrap().unwrap();
    assert_eq!(read, created);
    assert_eq!(order(&read.config), ["reasoning", "correct", "accuracy"]);
    assert!(evaluators.get(&other, created.id).await.unwrap().is_none());

    // A taken name, and a credential of another workspace.
    let taken = evaluators.create(&scope, &judge(cred, "judge")).await;
    assert!(taken.unwrap_err().violates(EVALUATOR_NAME_CONSTRAINT));
    let foreign = evaluators.create(&other, &judge(cred, "judge")).await;
    assert!(
        foreign
            .unwrap_err()
            .violates(EVALUATOR_CREDENTIAL_CONSTRAINT)
    );

    // A replace writes revision 2; revision 1 stays as it was.
    let mut next = judge(cred, "judge v2");
    next.description = None;
    let replaced = evaluators
        .replace(&scope, created.id, &next)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(replaced.revision, 2);
    assert_eq!(replaced.name, "judge v2");
    assert_eq!(replaced.created_at, created.created_at);
    let first = evaluators
        .revision(&scope, created.id, 1, false)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.name, "judge");
    assert_eq!(first.provider_credential_id, Some(cred));
    assert_eq!(order(&first.config), ["reasoning", "correct", "accuracy"]);
    assert!(
        evaluators
            .revision(&scope, created.id, 3, false)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        evaluators
            .revision(&other, created.id, 1, true)
            .await
            .unwrap()
            .is_none()
    );
    // The kind cannot change; an unknown evaluator is none.
    let kind = evaluators
        .replace(&scope, created.id, &code("judge v2"))
        .await;
    assert!(matches!(kind, Err(MetaError::Invalid { .. })));
    assert!(
        evaluators
            .replace(&other, created.id, &next)
            .await
            .unwrap()
            .is_none()
    );

    // Pages, newest first.
    let coded = evaluators.create(&scope, &code("length")).await.unwrap();
    let (page, cursor) = evaluators.list(&scope, 1, None).await.unwrap();
    assert_eq!(page[0].id, coded.id);
    let (rest, end) = evaluators.list(&scope, 1, cursor.as_deref()).await.unwrap();
    assert_eq!(rest[0].id, created.id);
    assert_eq!(end, None);

    // The credential is in use until the judge is deleted.
    let in_use = db.meta.provider_credentials().delete(&scope, cred).await;
    assert!(in_use.unwrap_err().violates(CREDENTIAL_IN_USE_CONSTRAINT));
    let mut tx = db.pool().begin().await.unwrap();
    let rules = Evaluators::lock_rules_with(&mut tx, &scope, created.id)
        .await
        .unwrap()
        .unwrap();
    assert!(rules.is_empty());
    assert!(
        Evaluators::delete_with(&mut tx, &scope, created.id)
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
    assert!(evaluators.get(&scope, created.id).await.unwrap().is_none());
    // Jobs that name a revision can still read it; others cannot.
    assert!(
        evaluators
            .revision(&scope, created.id, 2, false)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        evaluators
            .revision(&scope, created.id, 2, true)
            .await
            .unwrap()
            .is_some()
    );
    // Its name is free and its credential deletable.
    evaluators.create(&scope, &code("judge v2")).await.unwrap();
    assert!(
        db.meta
            .provider_credentials()
            .delete(&scope, cred)
            .await
            .unwrap()
    );
    db.drop().await;
}

fn rule(evaluator: orrery_core::ids::EvaluatorId, target: RuleTarget) -> RuleWrite {
    RuleWrite {
        name: "rule".to_owned(),
        evaluator_id: evaluator,
        enabled: true,
        target,
        filter: None,
        sampling_rate: 1.0,
        grace_seconds: 10,
    }
}

/// Ten minutes before the start of 2026: a process clock far from Postgres's.
fn skewed_clock() -> Timestamp {
    Timestamp::parse("2025-12-31T23:50:00Z").unwrap()
}

/// A new rule's cursors start at the process wall clock that stamps receive
/// times and drives the scheduler (ADR 0026), not at Postgres `now()`: with
/// orrery 10 min behind Postgres, chaos scenario C-CLK-06 saw a new rule
/// evaluate 0 of 24 runs because its cursors started ahead of their receive
/// times.
#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_new_rules_cursors_start_at_the_process_clock_not_postgres() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    let evaluator = db
        .meta
        .evaluators()
        .create(&scope, &code("e"))
        .await
        .unwrap();
    let project = db
        .meta
        .projects()
        .create(&scope, NewProject::named("p"))
        .await
        .unwrap();
    let rules = db.meta.evaluator_rules().with_clock(skewed_clock);
    let created = rules
        .create(&scope, &rule(evaluator.id, RuleTarget::Project(project.id)))
        .await
        .unwrap();
    assert_eq!(created.fresh.received_at, skewed_clock());
    assert_eq!(created.settle.received_at, skewed_clock());
    // A new target restarts the cursors, again at the process clock.
    let moved = db
        .meta
        .projects()
        .create(&scope, NewProject::named("q"))
        .await
        .unwrap();
    let replaced = rules
        .replace(
            &scope,
            created.id,
            &rule(evaluator.id, RuleTarget::Project(moved.id)),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(replaced.fresh.received_at, skewed_clock());
    assert_eq!(replaced.settle.received_at, skewed_clock());
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn rules_start_their_cursors_and_move_them_once() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    let other = db.scope().await;
    let rules = db.meta.evaluator_rules();
    let evaluator = db
        .meta
        .evaluators()
        .create(&scope, &code("e"))
        .await
        .unwrap();
    let project = db
        .meta
        .projects()
        .create(&scope, NewProject::named("p"))
        .await
        .unwrap();
    let before = Timestamp::now();

    let online = rules
        .create(&scope, &rule(evaluator.id, RuleTarget::Project(project.id)))
        .await
        .unwrap();
    assert!(online.fresh.received_at >= before.saturating_add_micros(-1_000_000));
    assert_eq!(online.fresh, online.settle);
    assert_eq!(online.backfill, None);
    assert_eq!(online.last_tick_at, None);
    assert!(rules.get(&other, online.id).await.unwrap().is_none());

    // An experiment rule starts at the beginning of time.
    let dataset = db
        .meta
        .datasets()
        .create(
            &scope,
            NewDataset {
                name: "d".to_owned(),
                description: None,
                data_type: DataType::Kv,
                inputs_schema: None,
                outputs_schema: None,
                transformations: None,
                metadata: serde_json::Map::new(),
            },
        )
        .await
        .unwrap();
    let mut first = NewProject::named("x1");
    first.experiment = Some(ExperimentDataset {
        dataset_id: dataset.id,
        version: None,
    });
    let experiment = db.meta.projects().create(&scope, first).await.unwrap();
    let mut second = NewProject::named("x2");
    second.experiment = Some(ExperimentDataset {
        dataset_id: dataset.id,
        version: None,
    });
    let experiment2 = db.meta.projects().create(&scope, second).await.unwrap();
    let whole = rules
        .create(
            &scope,
            &rule(evaluator.id, RuleTarget::Experiment(experiment.id)),
        )
        .await
        .unwrap();
    assert_eq!(whole.fresh.received_at, Timestamp::from_micros(0));
    let by_dataset = rules
        .create(&scope, &rule(evaluator.id, RuleTarget::Dataset(dataset.id)))
        .await
        .unwrap();
    let projects = db.meta.projects();
    assert_eq!(
        projects
            .experiments_of(&scope, dataset.id, 10)
            .await
            .unwrap(),
        [experiment2.id, experiment.id]
    );
    let (low, high) = if experiment.id < experiment2.id {
        (experiment.id, experiment2.id)
    } else {
        (experiment2.id, experiment.id)
    };
    assert_eq!(
        projects
            .next_experiment(&scope, dataset.id, None)
            .await
            .unwrap(),
        Some(low)
    );
    assert_eq!(
        projects
            .next_experiment(&scope, dataset.id, Some(low))
            .await
            .unwrap(),
        Some(high)
    );
    assert_eq!(
        projects
            .next_experiment(&scope, dataset.id, Some(high))
            .await
            .unwrap(),
        None
    );
    let datasets = projects
        .experiment_datasets(&scope, &[project.id, experiment.id])
        .await
        .unwrap();
    assert_eq!(datasets.len(), 1);
    assert_eq!(datasets[&experiment.id].0, dataset.id);

    // Targets and evaluators of another workspace do not exist.
    let foreign_project = rules
        .create(&other, &rule(evaluator.id, RuleTarget::Project(project.id)))
        .await;
    assert!(
        foreign_project
            .unwrap_err()
            .violates(RULE_EVALUATOR_CONSTRAINT)
    );
    let other_evaluator = db
        .meta
        .evaluators()
        .create(&other, &code("e"))
        .await
        .unwrap();
    let foreign_target = rules
        .create(
            &other,
            &rule(other_evaluator.id, RuleTarget::Project(project.id)),
        )
        .await;
    assert!(
        foreign_target
            .unwrap_err()
            .violates(RULE_PROJECT_CONSTRAINT)
    );

    // Lists and filters.
    let (all, _) = rules
        .list(&scope, RuleFilter::default(), 10, None)
        .await
        .unwrap();
    assert_eq!(all.len(), 3);
    let (on_project, _) = rules
        .list(
            &scope,
            RuleFilter {
                project_id: Some(project.id),
                ..RuleFilter::default()
            },
            10,
            None,
        )
        .await
        .unwrap();
    assert_eq!(on_project.len(), 1);
    assert_eq!(on_project[0].id, online.id);
    let due = rules.due(10).await.unwrap();
    assert!(due.iter().any(|r| r.id == by_dataset.id));

    // A page moves the cursor once: a second scheduler that read the same
    // page loses.
    let run = RunId::new_v7();
    let to = RuleCursor {
        received_at: online.fresh.received_at.saturating_add_micros(5),
        last: Some((Timestamp::from_micros(42), run)),
    };
    let mut tx = db.pool().begin().await.unwrap();
    assert!(
        EvaluatorRules::advance_with(&mut tx, online.id, ScanPass::Fresh, online.fresh, to, 7, 3)
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
    let mut tx = db.pool().begin().await.unwrap();
    assert!(
        !EvaluatorRules::advance_with(&mut tx, online.id, ScanPass::Fresh, online.fresh, to, 7, 3)
            .await
            .unwrap()
    );
    tx.rollback().await.unwrap();
    let moved = rules.get(&scope, online.id).await.unwrap().unwrap();
    assert_eq!(moved.fresh, to);
    assert_eq!(moved.settle, online.settle);
    assert_eq!((moved.runs_scanned, moved.jobs_enqueued), (7, 3));
    let mut tx = db.pool().begin().await.unwrap();
    assert!(
        EvaluatorRules::advance_with(
            &mut tx,
            online.id,
            ScanPass::Settle,
            online.settle,
            RuleCursor::at(to.received_at),
            1,
            0
        )
        .await
        .unwrap()
    );
    tx.commit().await.unwrap();

    // Re-enabling a disabled rule starts it at the present.
    let mut disabled = rule(evaluator.id, RuleTarget::Project(project.id));
    disabled.enabled = false;
    disabled.filter = Some(RunFilter::HasTag("prod".to_owned()));
    let off = rules
        .replace(&scope, online.id, &disabled)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(off.fresh, to);
    assert_eq!(off.filter, disabled.filter);
    assert!(
        rules
            .due(10)
            .await
            .unwrap()
            .iter()
            .all(|r| r.id != online.id)
    );
    tokio::time::sleep(Duration::from_millis(5)).await;
    let on = rules
        .replace(
            &scope,
            online.id,
            &rule(evaluator.id, RuleTarget::Project(project.id)),
        )
        .await
        .unwrap()
        .unwrap();
    assert!(on.fresh.received_at > to.received_at);
    assert_eq!(on.fresh.last, None);
    assert_eq!(on.settle, on.fresh);
    // A disabled rule's cursor does not move.
    let mut tx = db.pool().begin().await.unwrap();
    let off = rules
        .replace(&scope, whole.id, &{
            let mut write = rule(evaluator.id, RuleTarget::Experiment(experiment.id));
            write.enabled = false;
            write
        })
        .await
        .unwrap()
        .unwrap();
    assert!(
        !EvaluatorRules::advance_with(
            &mut tx,
            whole.id,
            ScanPass::Fresh,
            off.fresh,
            RuleCursor::at(Timestamp::now()),
            0,
            0
        )
        .await
        .unwrap()
    );
    tx.rollback().await.unwrap();

    // Backfills start, move once per position, and finish.
    let from = Timestamp::now().saturating_add_micros(-3_600_000_000);
    let to_time = Timestamp::now();
    let started = rules
        .start_backfill(&scope, by_dataset.id, from, to_time)
        .await
        .unwrap()
        .unwrap();
    let backfill = started.backfill.clone().unwrap();
    assert_eq!(backfill.status, BackfillStatus::Running);
    assert_eq!((backfill.from, backfill.to), (from, to_time));
    let mut tx = db.pool().begin().await.unwrap();
    assert!(
        EvaluatorRules::advance_backfill_with(
            &mut tx,
            by_dataset.id,
            backfill.started_at,
            (None, None),
            (Some(low), Some("cursor-1")),
            false,
            200,
            10,
        )
        .await
        .unwrap()
    );
    tx.commit().await.unwrap();
    let mut tx = db.pool().begin().await.unwrap();
    assert!(
        !EvaluatorRules::advance_backfill_with(
            &mut tx,
            by_dataset.id,
            backfill.started_at,
            (None, None),
            (Some(low), Some("cursor-1")),
            false,
            200,
            10,
        )
        .await
        .unwrap()
    );
    tx.rollback().await.unwrap();
    let mut tx = db.pool().begin().await.unwrap();
    assert!(
        EvaluatorRules::advance_backfill_with(
            &mut tx,
            by_dataset.id,
            backfill.started_at,
            (Some(low), Some("cursor-1")),
            (Some(high), None),
            true,
            5,
            1,
        )
        .await
        .unwrap()
    );
    tx.commit().await.unwrap();
    let done = rules
        .get(&scope, by_dataset.id)
        .await
        .unwrap()
        .unwrap()
        .backfill
        .unwrap();
    assert_eq!(done.status, BackfillStatus::Done);
    assert_eq!((done.runs_scanned, done.jobs_enqueued), (205, 11));
    assert!(done.finished_at.is_some());
    // An empty range is refused by the store.
    assert!(
        rules
            .start_backfill(&scope, by_dataset.id, to_time, from)
            .await
            .is_err()
    );

    // Ticks record their time and the last error.
    rules
        .record_tick(by_dataset.id, Some("boom"))
        .await
        .unwrap();
    rules.record_tick(by_dataset.id, None).await.unwrap();
    let ticked = rules.get(&scope, by_dataset.id).await.unwrap().unwrap();
    assert_eq!(ticked.last_error.as_deref(), Some("boom"));
    assert!(ticked.last_tick_at >= ticked.last_error_at);
    assert_eq!(
        rules.due(10).await.unwrap().last().unwrap().id,
        by_dataset.id
    );

    // Deleting an evaluator deletes its rules.
    let mut tx = db.pool().begin().await.unwrap();
    let locked = Evaluators::lock_rules_with(&mut tx, &scope, evaluator.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(locked.len(), 3);
    assert!(
        Evaluators::delete_with(&mut tx, &scope, evaluator.id)
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
    assert!(rules.get(&scope, online.id).await.unwrap().is_none());
    assert!(
        rules
            .create(&scope, &rule(evaluator.id, RuleTarget::Project(project.id)))
            .await
            .unwrap_err()
            .violates(RULE_EVALUATOR_CONSTRAINT)
    );
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn one_process_leads_until_its_session_ends() {
    let db = TestDb::new().await;
    let key = 0x7465_7374_6c6f_636b;
    let mut first = LeaderLock::try_acquire(db.pool(), key)
        .await
        .unwrap()
        .expect("the first process leads");
    assert!(first.check().await);
    assert!(
        LeaderLock::try_acquire(db.pool(), key)
            .await
            .unwrap()
            .is_none()
    );
    first.release().await;
    let mut second = LeaderLock::try_acquire(db.pool(), key)
        .await
        .unwrap()
        .expect("the lock is free again");
    // A leader whose session is killed sees it, and the lock frees.
    sqlx::query(
        "SELECT pg_terminate_backend(pid) FROM pg_locks \
         WHERE locktype = 'advisory' AND objid = ($1::bigint & x'ffffffff'::bigint)::oid",
    )
    .bind(key)
    .execute(db.pool())
    .await
    .unwrap();
    assert!(!second.check().await);
    let mut third = None;
    for _ in 0..50 {
        third = LeaderLock::try_acquire(db.pool(), key).await.unwrap();
        if third.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let third = third.expect("another process takes over");
    third.release().await;
    db.drop().await;
}
