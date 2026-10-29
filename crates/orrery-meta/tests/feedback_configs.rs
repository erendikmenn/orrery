//! Feedback configs against a real Postgres (`docs/contracts/data-model.md`
//! sections 10 and 12).

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

mod common;

use common::TestDb;
use orrery_core::feedback_config::{FeedbackConfig, FeedbackKind};
use orrery_meta::{
    FEEDBACK_CONFIG_IN_USE_CONSTRAINT, FeedbackConfigFilter, MAX_FEEDBACK_CONFIGS_PAGE, MetaError,
};
use serde_json::json;

fn config(value: &serde_json::Value) -> FeedbackConfig {
    FeedbackConfig::from_json(value).unwrap()
}

fn all() -> FeedbackConfigFilter<'static> {
    FeedbackConfigFilter {
        limit: MAX_FEEDBACK_CONFIGS_PAGE,
        ..FeedbackConfigFilter::default()
    }
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn configs_are_put_listed_and_deleted_per_workspace() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    let other = db.scope().await;
    let configs = db.meta.feedback_configs();

    let pass_fail = config(&json!({"type": "categorical", "categories": [
        {"value": 1, "label": "Pass"}, {"value": 0, "label": "Fail"}]}));
    let stored = configs
        .put(&scope, "correctness", &pass_fail, false)
        .await
        .unwrap();
    assert_eq!(stored.feedback_key, "correctness");
    assert_eq!(stored.config, pass_fail);
    assert!(!stored.is_lower_score_better);
    assert_eq!(stored.created_at, stored.modified_at);

    // Putting again replaces the config and keeps the creation time.
    let scale = config(&json!({"type": "continuous", "min": 0, "max": 10}));
    let replaced = configs
        .put(&scope, "correctness", &scale, true)
        .await
        .unwrap();
    assert_eq!(replaced.config.kind, FeedbackKind::Continuous);
    assert!(replaced.is_lower_score_better);
    assert_eq!(replaced.created_at, stored.created_at);
    assert!(replaced.modified_at >= stored.modified_at);

    let notes = config(&json!({"type": "freeform"}));
    configs.put(&scope, "Notes", &notes, false).await.unwrap();
    configs
        .put(&other, "elsewhere", &notes, false)
        .await
        .unwrap();

    let listed = configs.list(&scope, &all()).await.unwrap();
    let keys: Vec<&str> = listed.iter().map(|c| c.feedback_key.as_str()).collect();
    assert_eq!(keys, ["Notes", "correctness"]);
    let wanted = ["correctness".to_owned(), "missing".to_owned()];
    let by_key = configs
        .list(
            &scope,
            &FeedbackConfigFilter {
                keys: &wanted,
                ..all()
            },
        )
        .await
        .unwrap();
    assert_eq!(by_key.len(), 1);
    let containing = configs
        .list(
            &scope,
            &FeedbackConfigFilter {
                key_contains: Some("NOT"),
                ..all()
            },
        )
        .await
        .unwrap();
    assert_eq!(containing[0].feedback_key, "Notes");
    // LIKE wildcards in the text are literal.
    let wildcard = configs
        .list(
            &scope,
            &FeedbackConfigFilter {
                key_contains: Some("%"),
                ..all()
            },
        )
        .await
        .unwrap();
    assert!(wildcard.is_empty());
    let page = configs
        .list(
            &scope,
            &FeedbackConfigFilter {
                limit: 1,
                offset: 1,
                ..all()
            },
        )
        .await
        .unwrap();
    assert_eq!(page[0].feedback_key, "correctness");
    assert_eq!(
        configs
            .get_many(&scope, &["Notes".to_owned(), "elsewhere".to_owned()])
            .await
            .unwrap()
            .len(),
        1,
        "another workspace's config is not visible"
    );

    assert!(configs.delete(&scope, "Notes").await.unwrap());
    assert!(!configs.delete(&scope, "Notes").await.unwrap());
    assert!(!configs.delete(&scope, "elsewhere").await.unwrap());
    assert_eq!(configs.list(&other, &all()).await.unwrap().len(), 1);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn the_first_config_of_a_key_wins() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    let configs = db.meta.feedback_configs();
    let first = config(&json!({"type": "continuous", "min": 0, "max": 1}));
    let second = config(&json!({"type": "freeform"}));
    let stored = configs.ensure(&scope, "q", &first).await.unwrap();
    assert_eq!(stored.config, first);
    let again = configs.ensure(&scope, "q", &second).await.unwrap();
    assert_eq!(again.config, first, "an existing config is kept");
    assert_eq!(again.created_at, stored.created_at);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_config_in_a_rubric_cannot_be_deleted() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    let configs = db.meta.feedback_configs();
    configs
        .put(&scope, "q", &config(&json!({"type": "freeform"})), false)
        .await
        .unwrap();
    let queue: uuid::Uuid = sqlx::query_scalar(
        "INSERT INTO annotation_queues (workspace_id, name) VALUES ($1, 'review') RETURNING id",
    )
    .bind(scope.workspace_id().as_uuid())
    .fetch_one(db.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO annotation_queue_rubric_items (queue_id, workspace_id, feedback_key) \
         VALUES ($1, $2, 'q')",
    )
    .bind(queue)
    .bind(scope.workspace_id().as_uuid())
    .execute(db.pool())
    .await
    .unwrap();
    let err = configs.delete(&scope, "q").await.unwrap_err();
    assert!(matches!(err, MetaError::Conflict { .. }), "{err}");
    assert!(err.violates(FEEDBACK_CONFIG_IN_USE_CONSTRAINT), "{err}");
    assert_eq!(configs.list(&scope, &all()).await.unwrap().len(), 1);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn sdk_creates_and_partial_updates_are_atomic() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    let other = db.scope().await;
    let first = config(&json!({"type":"continuous","min":0,"max":1}));
    let different = config(&json!({"type":"freeform"}));
    let mut tasks = tokio::task::JoinSet::new();
    for choice in [first.clone(), different.clone()] {
        let meta = db.meta.clone();
        tasks.spawn(async move {
            meta.feedback_configs()
                .create_if_same(&scope, "race", &choice, Some(true))
                .await
                .unwrap()
        });
    }
    let mut winners = 0;
    while let Some(result) = tasks.join_next().await {
        winners += usize::from(result.unwrap().is_some());
    }
    assert_eq!(winners, 1);
    let current = db
        .meta
        .feedback_configs()
        .get_many(&scope, &["race".to_owned()])
        .await
        .unwrap()
        .remove(0);
    let repeated = db
        .meta
        .feedback_configs()
        .create_if_same(&scope, "race", &current.config, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(current, repeated);
    let changed = db
        .meta
        .feedback_configs()
        .patch(&scope, "race", None, Some(false))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(changed.config, current.config);
    assert!(!changed.is_lower_score_better);
    let changed = db
        .meta
        .feedback_configs()
        .patch(&scope, "race", Some(&different), None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(changed.config, different);
    assert!(!changed.is_lower_score_better);
    assert!(
        db.meta
            .feedback_configs()
            .patch(&other, "race", Some(&first), Some(true))
            .await
            .unwrap()
            .is_none()
    );
    db.drop().await;
}
