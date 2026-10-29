//! The experiments of orrery's runner against a real Postgres
//! (`docs/adr/0017-orrery-s-experiment-runner.md`, migration 0016): the
//! runner row created with its project, items in the dataset's order at
//! the pinned version and splits, the cursor, states and the tick's walk,
//! the lock refills take, and tenant isolation.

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

use common::TestDb;
use orrery_core::dataset::DataType;
use orrery_core::ids::{DatasetId, EvaluatorId, ExampleId, ProjectId, WorkspaceScope};
use orrery_core::runner::{ExperimentTarget, PinnedEvaluator, RunnerState};
use orrery_meta::{
    DatasetWrite, ExampleChange, ExampleValue, ExperimentDataset, ExperimentRunners, NewDataset,
    NewExample, NewProject, NewRunner, Projects, Runner,
};
use serde_json::{Map, json};

async fn target(db: &TestDb, scope: &WorkspaceScope) -> ExperimentTarget {
    use orrery_core::crypto::{LocalKeyWrapper, MasterKey};
    use orrery_meta::NewCredential;
    let keys = LocalKeyWrapper::new(MasterKey::new(&[1; 32]).unwrap(), vec![]);
    let credential = db
        .meta
        .provider_credentials()
        .create(
            scope,
            NewCredential {
                name: format!("target-{}", uuid::Uuid::now_v7()),
                base_url: "https://provider.example/v1".into(),
                default_model: Some("m".into()),
                extra_headers: BTreeMap::new(),
                requests_per_minute: None,
                tokens_per_minute: None,
                api_key: "fake-local-test-key".to_owned().into(),
            },
            &keys,
        )
        .await
        .unwrap();
    serde_json::from_value(json!({
        "kind": "chat_completion",
        "provider_credential_id": credential.id,
        "model": "m",
        "messages": [{"role": "user", "content": "{{inputs.q}}"}],
    }))
    .unwrap()
}

async fn dataset(db: &TestDb, scope: &WorkspaceScope) -> DatasetId {
    db.meta
        .datasets()
        .create(
            scope,
            NewDataset {
                name: format!("d-{}", uuid::Uuid::now_v7().simple()),
                data_type: DataType::Kv,
                ..NewDataset::default()
            },
        )
        .await
        .unwrap()
        .id
}

/// Writes `n` examples (splits `even`/`odd` by position) as one version.
async fn examples(
    db: &TestDb,
    scope: &WorkspaceScope,
    dataset: DatasetId,
    n: usize,
) -> Vec<ExampleId> {
    let ids: Vec<ExampleId> = (0..n).map(|_| ExampleId::new_v7()).collect();
    let changes = ids
        .iter()
        .enumerate()
        .map(|(i, id)| {
            ExampleChange::Create(NewExample {
                id: *id,
                created_at: None,
                inputs: ExampleValue::Inline(format!(r#"{{"q":{i}}}"#)),
                outputs: None,
                metadata: Map::new(),
                splits: vec![if i % 2 == 0 { "even" } else { "odd" }.to_owned()],
                source_run_id: None,
                attachments: BTreeMap::new(),
            })
        })
        .collect();
    db.meta
        .examples()
        .write(
            scope,
            vec![DatasetWrite {
                dataset_id: dataset,
                changes,
            }],
        )
        .await
        .unwrap();
    ids
}

async fn create(
    db: &TestDb,
    scope: &WorkspaceScope,
    dataset: DatasetId,
    version: i64,
    repetitions: u32,
    splits: Option<Vec<String>>,
) -> Runner {
    let target = target(db, scope).await;
    let mut tx = db.meta.pool().begin().await.unwrap();
    let project = Projects::create_with(
        &mut tx,
        scope,
        NewProject {
            experiment: Some(ExperimentDataset {
                dataset_id: dataset,
                version: Some(version),
            }),
            ..NewProject::named(format!("e-{}", uuid::Uuid::now_v7().simple()))
        },
    )
    .await
    .unwrap();
    let runner = ExperimentRunners::create_with(
        &mut tx,
        scope,
        &NewRunner {
            project_id: project.id,
            dataset_id: dataset,
            dataset_version: version,
            splits,
            target,
            evaluators: vec![PinnedEvaluator {
                evaluator_id: EvaluatorId::new_v7(),
                revision: 3,
                name: "judge".to_owned(),
                feedback_keys: vec!["correct".to_owned()],
            }],
            repetitions,
            max_concurrency: 5,
            planned_runs: 6,
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    runner
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn items_follow_the_pinned_version_in_the_datasets_order() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    let dataset = dataset(&db, &scope).await;
    let first = examples(&db, &scope, dataset, 3).await;
    // Version 2 adds examples a version-1 experiment never runs.
    examples(&db, &scope, dataset, 2).await;
    let runner = create(&db, &scope, dataset, 1, 2, None).await;
    assert_eq!(runner.state, RunnerState::Running);
    assert_eq!(runner.target.kind(), "chat_completion");
    assert_eq!(runner.evaluators[0].revision, 3);
    assert!(runner.cursor.is_none() && !runner.exhausted);
    let runners = db.meta.experiment_runners();
    assert_eq!(
        runners
            .count_examples(&scope, dataset, 1, None)
            .await
            .unwrap(),
        3
    );
    assert_eq!(
        runners
            .count_examples(&scope, dataset, 2, Some(&["odd".to_owned()]))
            .await
            .unwrap(),
        2
    );

    let mut tx = db.meta.pool().begin().await.unwrap();
    let locked = ExperimentRunners::lock_with(&mut tx, &scope, runner.project_id)
        .await
        .unwrap()
        .unwrap();
    let (items, exhausted) = ExperimentRunners::next_items_with(&mut tx, &locked, 3)
        .await
        .unwrap();
    assert!(!exhausted);
    // Newest first: the last example written comes first, with its
    // repetitions together.
    let newest = first[2];
    assert_eq!(
        items
            .iter()
            .map(|i| (i.example_id, i.repetition))
            .collect::<Vec<_>>(),
        [(newest, 1), (newest, 2), (first[1], 1)]
    );
    ExperimentRunners::advance_with(&mut tx, &scope, runner.project_id, items.last(), false)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let mut tx = db.meta.pool().begin().await.unwrap();
    let locked = ExperimentRunners::lock_with(&mut tx, &scope, runner.project_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(locked.cursor.unwrap().repetition, 1);
    let (items, exhausted) = ExperimentRunners::next_items_with(&mut tx, &locked, 10)
        .await
        .unwrap();
    assert!(exhausted);
    assert_eq!(
        items
            .iter()
            .map(|i| (i.example_id, i.repetition))
            .collect::<Vec<_>>(),
        [(first[1], 2), (first[0], 1), (first[0], 2)]
    );
    ExperimentRunners::advance_with(&mut tx, &scope, runner.project_id, items.last(), true)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let stored = runners
        .get(&scope, runner.project_id)
        .await
        .unwrap()
        .unwrap();
    assert!(stored.exhausted);
    let mut tx = db.meta.pool().begin().await.unwrap();
    let (none, exhausted) = ExperimentRunners::next_items_with(&mut tx, &stored, 10)
        .await
        .unwrap();
    assert!(none.is_empty() && exhausted);
    tx.rollback().await.unwrap();

    // Splits select examples in any of them.
    let even = create(&db, &scope, dataset, 2, 1, Some(vec!["even".to_owned()])).await;
    let mut tx = db.meta.pool().begin().await.unwrap();
    let (items, exhausted) = ExperimentRunners::next_items_with(&mut tx, &even, 10)
        .await
        .unwrap();
    assert!(exhausted);
    assert_eq!(items.len(), 3);
    tx.rollback().await.unwrap();
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn states_the_walk_and_the_lock() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    let dataset = dataset(&db, &scope).await;
    examples(&db, &scope, dataset, 2).await;
    let a = create(&db, &scope, dataset, 1, 1, None).await;
    let b = create(&db, &scope, dataset, 1, 1, None).await;
    let runners = db.meta.experiment_runners();
    let due = runners.due(10).await.unwrap();
    assert_eq!(due.len(), 2);
    assert!(due.iter().all(|d| !d.project_deleted));

    // A held lock: try_lock skips, lock waits (not exercised).
    let mut holder = db.meta.pool().begin().await.unwrap();
    assert!(
        ExperimentRunners::lock_with(&mut holder, &scope, a.project_id)
            .await
            .unwrap()
            .is_some()
    );
    let mut other = db.meta.pool().begin().await.unwrap();
    assert!(
        ExperimentRunners::try_lock_with(&mut other, &scope, a.project_id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        ExperimentRunners::try_lock_with(&mut other, &scope, b.project_id)
            .await
            .unwrap()
            .is_some()
    );
    other.rollback().await.unwrap();
    // The refill's time moves the experiment to the back of the walk.
    ExperimentRunners::advance_with(&mut holder, &scope, a.project_id, None, false)
        .await
        .unwrap();
    ExperimentRunners::set_state_with(&mut holder, &scope, a.project_id, RunnerState::Finished)
        .await
        .unwrap();
    holder.commit().await.unwrap();
    let due = runners.due(10).await.unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].project_id, b.project_id);
    let finished = runners.get(&scope, a.project_id).await.unwrap().unwrap();
    assert_eq!(finished.state, RunnerState::Finished);
    assert!(finished.finished_at.is_some());

    let mut tx = db.meta.pool().begin().await.unwrap();
    let at = ExperimentRunners::request_retry_with(&mut tx, &scope, a.project_id)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let retried = runners.get(&scope, a.project_id).await.unwrap().unwrap();
    assert_eq!(retried.state, RunnerState::Running);
    assert_eq!(retried.retry_requested_at, Some(at));
    assert!(retried.finished_at.is_none());

    // A transaction that started earlier but obtains the runner lock later
    // must not move the retry cutoff backwards and discard a newer request.
    let mut older = db.meta.pool().begin().await.unwrap();
    let mut newer = db.meta.pool().begin().await.unwrap();
    let newer_cutoff = ExperimentRunners::request_retry_with(&mut newer, &scope, a.project_id)
        .await
        .unwrap();
    newer.commit().await.unwrap();
    let later_cutoff = ExperimentRunners::request_retry_with(&mut older, &scope, a.project_id)
        .await
        .unwrap();
    assert!(later_cutoff >= newer_cutoff);
    older.commit().await.unwrap();

    // Deletion cancels the runner before acknowledging, without a tick.
    assert!(
        db.meta
            .projects()
            .delete(&scope, b.project_id)
            .await
            .unwrap()
    );
    let due = runners.due(10).await.unwrap();
    assert!(due.iter().all(|d| d.project_id != b.project_id));
    assert_eq!(
        runners
            .get(&scope, b.project_id)
            .await
            .unwrap()
            .unwrap()
            .state,
        RunnerState::Cancelled
    );

    // Other workspaces see nothing of it.
    let other_scope = db.scope().await;
    assert!(
        runners
            .get(&other_scope, a.project_id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        runners
            .get_many(&other_scope, &[a.project_id, b.project_id])
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        runners
            .get_many(&scope, &[a.project_id, ProjectId::new_v7()])
            .await
            .unwrap()
            .len(),
        1
    );
    let mut tx = db.meta.pool().begin().await.unwrap();
    assert!(
        ExperimentRunners::lock_with(&mut tx, &other_scope, a.project_id)
            .await
            .unwrap()
            .is_none()
    );
    tx.rollback().await.unwrap();
    // Enumeration also checks the tenant at the data source, even if an
    // internal caller passes a runner with mismatched workspace fields.
    let mut mismatched = a.clone();
    mismatched.workspace_id = other_scope.workspace_id();
    let mut tx = db.meta.pool().begin().await.unwrap();
    let (items, exhausted) = ExperimentRunners::next_items_with(&mut tx, &mismatched, 10)
        .await
        .unwrap();
    assert!(items.is_empty() && exhausted);
    tx.rollback().await.unwrap();
    assert_eq!(
        runners
            .count_examples(&other_scope, dataset, 1, None)
            .await
            .unwrap(),
        0
    );
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn single_item_windows_and_rolled_back_refills_do_not_skip_repetitions() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    let dataset = dataset(&db, &scope).await;
    let ids = examples(&db, &scope, dataset, 2).await;
    let runner = create(&db, &scope, dataset, 1, 3, None).await;
    let mut observed = Vec::new();
    for position in 0..7 {
        let mut tx = db.meta.pool().begin().await.unwrap();
        let current = ExperimentRunners::lock_with(&mut tx, &scope, runner.project_id)
            .await
            .unwrap()
            .unwrap();
        let (items, exhausted) = ExperimentRunners::next_items_with(&mut tx, &current, 1)
            .await
            .unwrap();
        if position == 6 {
            assert!(items.is_empty() && exhausted);
        } else {
            assert_eq!(items.len(), 1);
            observed.push((items[0].example_id, items[0].repetition));
        }
        ExperimentRunners::advance_with(
            &mut tx,
            &scope,
            runner.project_id,
            items.last(),
            exhausted,
        )
        .await
        .unwrap();
        // A failed enqueue must roll back the cursor as well. Repeat the
        // read after rollback and verify that exactly the same item returns.
        tx.rollback().await.unwrap();
        let mut tx = db.meta.pool().begin().await.unwrap();
        let current = ExperimentRunners::lock_with(&mut tx, &scope, runner.project_id)
            .await
            .unwrap()
            .unwrap();
        let repeated = ExperimentRunners::next_items_with(&mut tx, &current, 1)
            .await
            .unwrap();
        assert_eq!(repeated, (items.clone(), exhausted));
        ExperimentRunners::advance_with(
            &mut tx,
            &scope,
            runner.project_id,
            items.last(),
            exhausted,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }
    assert_eq!(
        observed,
        [
            (ids[1], 1),
            (ids[1], 2),
            (ids[1], 3),
            (ids[0], 1),
            (ids[0], 2),
            (ids[0], 3)
        ]
    );
    // Even an internal caller asking for an excessive page cannot make a
    // refill allocate more than the largest supported concurrency window.
    examples(&db, &scope, dataset, 40).await;
    let mut larger = runner.clone();
    larger.dataset_version = 2;
    let mut tx = db.meta.pool().begin().await.unwrap();
    let (items, exhausted) = ExperimentRunners::next_items_with(&mut tx, &larger, u32::MAX)
        .await
        .unwrap();
    assert_eq!(items.len(), 100);
    assert!(!exhausted);
    tx.rollback().await.unwrap();
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn running_runner_credentials_are_fenced_and_terminal_history_releases_them() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    let dataset = dataset(&db, &scope).await;
    examples(&db, &scope, dataset, 1).await;
    let runner = create(&db, &scope, dataset, 1, 1, None).await;
    let credential = runner.target.llm().unwrap().0;
    let error = db
        .meta
        .provider_credentials()
        .delete(&scope, credential)
        .await
        .unwrap_err();
    assert!(error.violates("runner_credential_in_use"));
    assert!(matches!(error, orrery_meta::MetaError::Conflict { .. }));

    // A terminal transition releases the reference in the same transaction.
    let mut tx = db.meta.pool().begin().await.unwrap();
    ExperimentRunners::set_state_with(&mut tx, &scope, runner.project_id, RunnerState::Finished)
        .await
        .unwrap();
    let meta = db.meta.clone();
    let delete_scope = scope;
    let mut deletion = tokio::spawn(async move {
        meta.provider_credentials()
            .delete(&delete_scope, credential)
            .await
    });
    let before_commit =
        tokio::time::timeout(std::time::Duration::from_millis(100), &mut deletion).await;
    if let Ok(result) = &before_commit {
        assert!(matches!(
            result,
            Ok(Err(orrery_meta::MetaError::Conflict { .. }))
        ));
    }
    tx.commit().await.unwrap();
    if before_commit.is_err() {
        assert!(deletion.await.unwrap().unwrap());
    } else {
        assert!(
            db.meta
                .provider_credentials()
                .delete(&scope, credential)
                .await
                .unwrap()
        );
    }
    assert!(
        db.meta
            .experiment_runners()
            .get(&scope, runner.project_id)
            .await
            .unwrap()
            .is_some()
    );
    let mut tx = db.meta.pool().begin().await.unwrap();
    assert!(matches!(
        ExperimentRunners::request_retry_with(&mut tx, &scope, runner.project_id).await,
        Err(orrery_meta::MetaError::MissingReference { .. })
    ));
    tx.rollback().await.unwrap();
    db.drop().await;
}
