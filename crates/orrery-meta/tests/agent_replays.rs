//! Edited steps that an agent is run again from, against a real Postgres
//! (ADR 0045, `docs/contracts/data-model.md` section 12).

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

mod common;

use common::TestDb;
use orrery_core::ids::{AgentReplayId, ProjectId, RunId, TraceId};
use orrery_meta::{EditedField, NewAgentReplay};
use serde_json::{Map, Value};

fn object(text: &str) -> Map<String, Value> {
    match orrery_core::json::parse(text).unwrap() {
        Value::Object(map) => map,
        other => panic!("{other}"),
    }
}

fn edit(trace_id: TraceId, project_id: ProjectId, text: &str) -> NewAgentReplay {
    NewAgentReplay {
        trace_id,
        run_id: RunId::new_v7(),
        edited: EditedField::Outputs,
        edit: object(text),
        project_id,
    }
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn replays_are_kept_as_sent_and_paged_per_trace_and_workspace() {
    let db = TestDb::new().await;
    let (scope, other) = (db.scope().await, db.scope().await);
    let replays = db.meta.agent_replays();
    let project = db
        .meta
        .projects()
        .get_or_create(&scope, "app replays")
        .await
        .unwrap();
    let trace = TraceId::new_v7();

    // Numbers no float holds and text `jsonb` refuses.
    let sent =
        r#"{"deep":[1e400],"id":123456789012345678901234567890,"nul":"a\u0000b","price":1.10}"#;
    let first = replays
        .create(&scope, edit(trace, project.id, sent))
        .await
        .unwrap();
    assert_eq!(
        first.project,
        Some((project.id, "app replays".to_owned())),
        "the create answers with the project"
    );
    let (stored, kept) = replays.get(&scope, first.id).await.unwrap().unwrap();
    assert_eq!(stored, first);
    assert_eq!(Value::Object(kept).to_string(), sent);

    let second = replays
        .create(&scope, edit(trace, project.id, "{}"))
        .await
        .unwrap();
    replays
        .create(&scope, edit(TraceId::new_v7(), project.id, "{}"))
        .await
        .unwrap();
    let page = replays.list(&scope, trace, 1, None).await.unwrap();
    assert_eq!(page.items, std::slice::from_ref(&second), "newest first");
    let page = replays
        .list(&scope, trace, 1, page.next_cursor.as_deref())
        .await
        .unwrap();
    assert_eq!(page.items, std::slice::from_ref(&first));
    assert_eq!(page.next_cursor, None);

    // Another workspace neither sees nor removes them.
    assert!(replays.get(&other, first.id).await.unwrap().is_none());
    assert!(!replays.delete(&other, first.id).await.unwrap());
    assert_eq!(replays.delete_of_traces(&other, &[trace]).await.unwrap(), 0);
    let foreign = replays.list(&other, trace, 50, None).await.unwrap();
    assert!(foreign.items.is_empty());

    // A renamed project keeps its replays; a deleted one is named no more.
    let renamed = orrery_meta::ProjectUpdate {
        name: Some("renamed".to_owned()),
        ..orrery_meta::ProjectUpdate::default()
    };
    db.meta
        .projects()
        .update(&scope, project.id, renamed)
        .await
        .unwrap();
    let (stored, _) = replays.get(&scope, first.id).await.unwrap().unwrap();
    assert_eq!(stored.project, Some((project.id, "renamed".to_owned())));
    db.meta.projects().delete(&scope, project.id).await.unwrap();
    let (stored, _) = replays.get(&scope, first.id).await.unwrap().unwrap();
    assert_eq!(stored.project, None);

    assert!(replays.delete(&scope, first.id).await.unwrap());
    assert!(!replays.delete(&scope, first.id).await.unwrap());
    let unknown = AgentReplayId::new_v7();
    assert!(replays.get(&scope, unknown).await.unwrap().is_none());
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn replays_go_with_their_traces_and_with_their_workspace() {
    let db = TestDb::new().await;
    let (scope, other) = (db.scope().await, db.scope().await);
    let replays = db.meta.agent_replays();
    let (doomed, kept) = (TraceId::new_v7(), TraceId::new_v7());
    let mut ids = Vec::new();
    for scope in [&scope, &other] {
        let project = db
            .meta
            .projects()
            .get_or_create(scope, "app replays")
            .await
            .unwrap();
        for trace in [doomed, doomed, kept] {
            let replay = edit(trace, project.id, r#"{"a":1}"#);
            ids.push(replays.create(scope, replay).await.unwrap().id);
        }
    }

    assert_eq!(
        replays.delete_of_traces(&scope, &[doomed]).await.unwrap(),
        2
    );
    assert!(replays.get(&scope, ids[0]).await.unwrap().is_none());
    assert!(replays.get(&scope, ids[2]).await.unwrap().is_some());
    assert!(
        replays.get(&other, ids[3]).await.unwrap().is_some(),
        "the same trace id in another workspace is another trace"
    );

    assert!(
        db.meta
            .workspaces()
            .erase(other.workspace_id())
            .await
            .unwrap()
    );
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM agent_replays")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(left, 1, "erasing a workspace leaves none of its edits");
    db.drop().await;
}
