//! Real Postgres reservation, rubric and queue membership invariants.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::too_many_lines
)]
mod common;
use common::TestDb;
use orrery_core::{
    feedback_config::FeedbackConfig,
    ids::{AnnotationQueueId, ProjectId, RunId, TraceId, WorkspaceScope},
    time::Timestamp,
};
use orrery_meta::{
    AnnotationQueues, ItemFilter, ItemTarget, NewProject, QueueFilter, QueueSettings, RubricItem,
};
use serde_json::json;

fn settings(name: &str) -> QueueSettings {
    QueueSettings {
        name: name.to_owned(),
        description: None,
        rubric_instructions: Some("Review carefully".to_owned()),
        rubric_items: vec![RubricItem {
            feedback_key: "quality".to_owned(),
            is_required: true,
            ..RubricItem::default()
        }],
        default_dataset_id: None,
        reservation_seconds: 900,
    }
}
async fn setup(db: &TestDb, scope: &WorkspaceScope, name: &str) -> (AnnotationQueueId, ProjectId) {
    db.meta
        .feedback_configs()
        .put(
            scope,
            "quality",
            &FeedbackConfig::from_json(&json!({"type":"continuous","min":0,"max":1})).unwrap(),
            false,
        )
        .await
        .unwrap();
    let project = db
        .meta
        .projects()
        .create(
            scope,
            NewProject {
                name: format!("project-{name}"),
                ..NewProject::default()
            },
        )
        .await
        .unwrap();
    let id = AnnotationQueueId::new_v7();
    db.meta
        .annotation_queues()
        .create(scope, id, &settings(name))
        .await
        .unwrap();
    (id, project.id)
}
fn target(project: ProjectId) -> ItemTarget {
    ItemTarget {
        target_kind: "run".to_owned(),
        project_id: project,
        run_id: Some(RunId::new_v7()),
        trace_id: Some(TraceId::new_v7()),
        run_start_time: Some(Timestamp::now()),
        thread_id: None,
    }
}
async fn reserve(
    db: &TestDb,
    scope: &WorkspaceScope,
    id: AnnotationQueueId,
    reviewer: &str,
) -> Option<orrery_meta::AnnotationItem> {
    let mut tx = db.pool().begin().await.unwrap();
    assert!(
        AnnotationQueues::lock_with(&mut tx, scope, id)
            .await
            .unwrap()
    );
    let item = AnnotationQueues::next_with(&mut tx, scope, id, reviewer, 900)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    item
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn queues_keep_rubrics_scoped_and_membership_idempotent() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    let other = db.scope().await;
    let (id, project) = setup(&db, &scope, "one").await;
    let queue = db
        .meta
        .annotation_queues()
        .get(&scope, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(queue.settings, settings("one"));
    assert!(
        db.meta
            .annotation_queues()
            .get(&other, id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        !db.meta
            .annotation_queues()
            .delete(&other, id)
            .await
            .unwrap()
    );
    let mut tx = db.pool().begin().await.unwrap();
    assert!(
        !AnnotationQueues::lock_with(&mut tx, &other, id)
            .await
            .unwrap()
    );
    tx.rollback().await.unwrap();
    let targets = vec![target(project), target(project)];
    let mut tx = db.pool().begin().await.unwrap();
    assert!(
        AnnotationQueues::lock_with(&mut tx, &scope, id)
            .await
            .unwrap()
    );
    let first = AnnotationQueues::add_with(&mut tx, &scope, id, &targets)
        .await
        .unwrap();
    let repeated = AnnotationQueues::add_with(&mut tx, &scope, id, &targets)
        .await
        .unwrap();
    assert_eq!(first, repeated);
    tx.commit().await.unwrap();
    assert!(
        db.meta
            .feedback_configs()
            .delete(&scope, "quality")
            .await
            .unwrap_err()
            .violates(orrery_meta::FEEDBACK_CONFIG_IN_USE_CONSTRAINT)
    );
    let page = db
        .meta
        .annotation_queues()
        .items(
            &scope,
            id,
            &ItemFilter {
                limit: 1,
                ..ItemFilter::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(page.items[0].id, first[0].id);
    let rest = db
        .meta
        .annotation_queues()
        .items(
            &scope,
            id,
            &ItemFilter {
                limit: 1,
                cursor: page.next_cursor,
                ..ItemFilter::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(rest.items[0].id, first[1].id);
    assert!(rest.next_cursor.is_none());
    let mut tx = db.pool().begin().await.unwrap();
    assert!(
        AnnotationQueues::lock_with(&mut tx, &scope, id)
            .await
            .unwrap()
    );
    let mut changed = settings("updated");
    changed.rubric_items.clear();
    AnnotationQueues::replace_with(&mut tx, &scope, id, &changed)
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(
        db.meta
            .annotation_queues()
            .get(&scope, id)
            .await
            .unwrap()
            .unwrap()
            .settings
            .name,
        "one"
    );
    assert!(
        db.meta
            .annotation_queues()
            .delete(&scope, id)
            .await
            .unwrap()
    );
    assert!(
        db.meta
            .annotation_queues()
            .items(
                &scope,
                id,
                &ItemFilter {
                    limit: 100,
                    ..ItemFilter::default()
                }
            )
            .await
            .unwrap()
            .items
            .is_empty()
    );
    assert!(
        db.meta
            .feedback_configs()
            .delete(&scope, "quality")
            .await
            .unwrap()
    );
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn reservations_are_unique_across_connections_and_repeat_requests() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    let (id, project) = setup(&db, &scope, "reservations").await;
    let mut tx = db.pool().begin().await.unwrap();
    AnnotationQueues::lock_with(&mut tx, &scope, id)
        .await
        .unwrap();
    AnnotationQueues::add_with(
        &mut tx,
        &scope,
        id,
        &(0..12).map(|_| target(project)).collect::<Vec<_>>(),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..8 {
        let meta = db.meta.clone();
        tasks.spawn(async move {
            let mut tx = meta.pool().begin().await.unwrap();
            assert!(
                AnnotationQueues::lock_with(&mut tx, &scope, id)
                    .await
                    .unwrap()
            );
            let item = AnnotationQueues::next_with(&mut tx, &scope, id, "same-reviewer", 900)
                .await
                .unwrap()
                .unwrap();
            tx.commit().await.unwrap();
            item.id
        });
    }
    let mut same = std::collections::HashSet::new();
    while let Some(result) = tasks.join_next().await {
        same.insert(result.unwrap());
    }
    assert_eq!(same.len(), 1);
    let held = *same.iter().next().unwrap();
    for i in 0..8 {
        let meta = db.meta.clone();
        tasks.spawn(async move {
            let mut tx = meta.pool().begin().await.unwrap();
            AnnotationQueues::lock_with(&mut tx, &scope, id)
                .await
                .unwrap();
            let item =
                AnnotationQueues::next_with(&mut tx, &scope, id, &format!("reviewer-{i}"), 900)
                    .await
                    .unwrap()
                    .unwrap();
            tx.commit().await.unwrap();
            item.id
        });
    }
    let mut different = std::collections::HashSet::new();
    while let Some(result) = tasks.join_next().await {
        assert!(different.insert(result.unwrap()));
    }
    assert!(!different.contains(&held));
    let queue = db
        .meta
        .annotation_queues()
        .get(&scope, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(queue.item_counts.pending, 12);
    assert_eq!(queue.item_counts.reserved, 9);
    let mut tx = db.pool().begin().await.unwrap();
    AnnotationQueues::lock_with(&mut tx, &scope, id)
        .await
        .unwrap();
    assert!(
        !AnnotationQueues::can_review_with(&mut tx, &scope, id, held, "stranger")
            .await
            .unwrap()
    );
    assert!(
        AnnotationQueues::can_review_with(&mut tx, &scope, id, held, "same-reviewer")
            .await
            .unwrap()
    );
    sqlx::query("UPDATE annotation_queue_items SET reserved_until=clock_timestamp()-interval '1 second' WHERE id=$1").bind(held.as_uuid()).execute(&mut *tx).await.unwrap();
    assert!(
        AnnotationQueues::can_review_with(&mut tx, &scope, id, held, "stranger")
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
    assert_eq!(reserve(&db, &scope, id, "stranger").await.unwrap().id, held);
    let mut tx = db.pool().begin().await.unwrap();
    AnnotationQueues::lock_with(&mut tx, &scope, id)
        .await
        .unwrap();
    AnnotationQueues::item_with(&mut tx, &scope, id, held)
        .await
        .unwrap()
        .unwrap();
    let done = AnnotationQueues::reviewed_with(&mut tx, &scope, id, held, "stranger", "completed")
        .await
        .unwrap();
    assert!(done.reserved_until.is_none());
    assert_eq!(done.reviewed_by.as_deref(), Some("stranger"));
    tx.commit().await.unwrap();
    assert_ne!(reserve(&db, &scope, id, "stranger").await.unwrap().id, held);
    let page = db
        .meta
        .annotation_queues()
        .items(
            &scope,
            id,
            &ItemFilter {
                sdk_status: Some("completed".to_owned()),
                limit: 100,
                ..ItemFilter::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].id, held);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn lists_filter_and_remove_a_single_item_when_ids_overlap() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    let (queue, project) = setup(&db, &scope, "literal%_").await;
    let (second, _) = setup(&db, &scope, "second").await;
    let listed = db
        .meta
        .annotation_queues()
        .list(
            &scope,
            &QueueFilter {
                limit: 100,
                name_contains: Some("%_".to_owned()),
                ..QueueFilter::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(listed.items.len(), 1);
    assert_eq!(listed.items[0].id, queue);
    let first = db
        .meta
        .annotation_queues()
        .list(
            &scope,
            &QueueFilter {
                limit: 1,
                ..QueueFilter::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(first.items[0].id, second);
    let next = db
        .meta
        .annotation_queues()
        .list(
            &scope,
            &QueueFilter {
                limit: 1,
                cursor: first.next_cursor,
                ..QueueFilter::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(next.items[0].id, queue);
    let mut tx = db.pool().begin().await.unwrap();
    AnnotationQueues::lock_with(&mut tx, &scope, queue)
        .await
        .unwrap();
    let original = AnnotationQueues::add_with(&mut tx, &scope, queue, &[target(project)])
        .await
        .unwrap()
        .remove(0);
    let mut collision = target(project);
    collision.run_id = Some(RunId::from_uuid(original.id.as_uuid()));
    let new = AnnotationQueues::add_with(&mut tx, &scope, queue, &[collision])
        .await
        .unwrap()
        .remove(0);
    assert!(
        AnnotationQueues::remove_with(&mut tx, &scope, queue, original.id.as_uuid(), true)
            .await
            .unwrap()
    );
    assert!(
        AnnotationQueues::item_with(&mut tx, &scope, queue, new.id)
            .await
            .unwrap()
            .is_some()
    );
    tx.commit().await.unwrap();
    db.drop().await;
}
