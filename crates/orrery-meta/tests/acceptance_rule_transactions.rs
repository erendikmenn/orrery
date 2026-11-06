//! Rule cursor progress is committed atomically and cannot survive a rollback.
#![allow(clippy::unwrap_used, clippy::too_many_lines)]

mod common;

use common::TestDb;
use orrery_core::ids::RunId;
use orrery_core::rule::{RuleCursor, RuleTarget};
use orrery_core::time::Timestamp;
use orrery_meta::{EvaluatorRules, EvaluatorWrite, NewProject, RuleWrite, ScanPass};
use serde_json::json;

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_rolled_back_cursor_progress_cannot_skip_online_or_backfill_rows() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    let evaluator = db
        .meta
        .evaluators()
        .create(
            &scope,
            &EvaluatorWrite {
                name: "transaction-check".to_owned(),
                description: None,
                config: serde_json::from_value(json!({"kind":"code", "config": {
                    "source": "def evaluate(run, example):\n    return {'key': 'ok', 'score': 1}\n"
                }}))
                .unwrap(),
                provider_credential_id: None,
                feedback_keys: vec!["ok".to_owned()],
            },
        )
        .await
        .unwrap();
    let project = db
        .meta
        .projects()
        .create(&scope, NewProject::named("source"))
        .await
        .unwrap();
    let rules = db.meta.evaluator_rules();
    let rule = rules
        .create(
            &scope,
            &RuleWrite {
                name: "cursor".to_owned(),
                evaluator_id: evaluator.id,
                enabled: true,
                target: RuleTarget::Project(project.id),
                filter: None,
                sampling_rate: 1.0,
                grace_seconds: 10,
            },
        )
        .await
        .unwrap();
    let next = RuleCursor {
        received_at: rule.fresh.received_at.saturating_add_micros(1),
        last: Some((Timestamp::now(), RunId::new_v7())),
    };
    for pass in [ScanPass::Fresh, ScanPass::Settle] {
        let original = rules.get(&scope, rule.id).await.unwrap().unwrap();
        let from = match pass {
            ScanPass::Fresh => original.fresh,
            ScanPass::Settle => original.settle,
        };
        let mut tx = db.pool().begin().await.unwrap();
        assert!(
            EvaluatorRules::advance_with(&mut tx, rule.id, pass, from, next, 5, 2)
                .await
                .unwrap()
        );
        tx.rollback().await.unwrap();
        let unchanged = rules.get(&scope, rule.id).await.unwrap().unwrap();
        assert_eq!(unchanged.fresh, original.fresh);
        assert_eq!(unchanged.settle, original.settle);
        assert_eq!(unchanged.runs_scanned, original.runs_scanned);
        assert_eq!(unchanged.jobs_enqueued, original.jobs_enqueued);
        let mut tx = db.pool().begin().await.unwrap();
        assert!(
            EvaluatorRules::advance_with(&mut tx, rule.id, pass, from, next, 5, 2)
                .await
                .unwrap()
        );
        tx.commit().await.unwrap();
        let committed = rules.get(&scope, rule.id).await.unwrap().unwrap();
        assert_eq!(committed.runs_scanned, original.runs_scanned + 5);
        assert_eq!(committed.jobs_enqueued, original.jobs_enqueued + 2);
        assert_eq!(
            match pass {
                ScanPass::Fresh => committed.fresh,
                ScanPass::Settle => committed.settle,
            },
            next
        );
    }
    let now = Timestamp::now();
    let started = rules
        .start_backfill(&scope, rule.id, now.saturating_add_micros(-1_000_000), now)
        .await
        .unwrap()
        .unwrap()
        .backfill
        .unwrap();
    let mut tx = db.pool().begin().await.unwrap();
    assert!(
        EvaluatorRules::advance_backfill_with(
            &mut tx,
            rule.id,
            started.started_at,
            (None, None),
            (Some(project.id), Some("page-two")),
            false,
            200,
            10
        )
        .await
        .unwrap()
    );
    tx.rollback().await.unwrap();
    assert_eq!(
        rules.get(&scope, rule.id).await.unwrap().unwrap().backfill,
        Some(started.clone())
    );
    let mut tx = db.pool().begin().await.unwrap();
    assert!(
        EvaluatorRules::advance_backfill_with(
            &mut tx,
            rule.id,
            started.started_at,
            (None, None),
            (Some(project.id), Some("page-two")),
            false,
            200,
            10
        )
        .await
        .unwrap()
    );
    tx.commit().await.unwrap();
    let committed = rules
        .get(&scope, rule.id)
        .await
        .unwrap()
        .unwrap()
        .backfill
        .unwrap();
    assert_eq!(committed.runs_scanned, 200);
    assert_eq!(committed.jobs_enqueued, 10);
    assert_eq!(committed.project_id, Some(project.id));
    assert_eq!(committed.cursor.as_deref(), Some("page-two"));
    db.drop().await;
}
