//! Late patches of a deleted project's runs (data model 12.1 row 4,
//! `docs/contracts/langsmith-compat.md` section 4.7) against real ClickHouse
//! and Postgres: a run's first event fixes its project across a deletion.

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]
// Each test is one scenario from request to stored state.
#![allow(clippy::too_many_lines)]

mod common;

use std::sync::Arc;

use orrery_core::ids::{ProjectId, RunId};
use orrery_core::query::{RunQuery, TimeRange};
use orrery_core::run::RunStatus;
use orrery_core::time::Timestamp;
use orrery_ingest::testing::dotted_order;
use orrery_ingest::{Ingest, IngestConfig, IngestError, IngestStores};
use orrery_storage::Storage as _;
use serde_json::{Value, json};

use crate::common::{Harness, chunked};

fn now_minus(seconds: i64) -> Timestamp {
    Timestamp::now().saturating_add_micros(-seconds * 1_000_000)
}

/// What the SDK's `create_run` sends for `id`, started at `start`.
fn post(id: RunId, start: Timestamp, project: &str) -> Value {
    json!({
        "id": id.to_string(), "trace_id": id.to_string(), "name": "late",
        "run_type": "chain", "start_time": start.to_rfc3339(),
        "dotted_order": dotted_order(None, start, id), "session_name": project,
    })
}

/// What `RunTree.patch` sends: the run's identity and its project by name.
fn patch(id: RunId, start: Timestamp, project: &str) -> Value {
    json!({
        "id": id.to_string(), "trace_id": id.to_string(),
        "dotted_order": dotted_order(None, start, id), "session_name": project,
        "end_time": Timestamp::now().to_rfc3339(), "outputs": {"answer": 42},
    })
}

async fn send(ingest: &Ingest, h: &Harness, posts: Vec<Value>, patches: Vec<Value>) {
    let body = serde_json::to_vec(&json!({"post": posts, "patch": patches})).unwrap();
    ingest
        .batch(
            h.info("/langsmith/runs/batch", Some("application/json"), None),
            chunked(&body),
        )
        .await
        .unwrap();
}

async fn delete(h: &Harness, name: &str) -> ProjectId {
    let id = h.project(name).await.unwrap();
    let projects = h.pg.meta.projects();
    assert!(projects.delete(&h.scope, id).await.unwrap());
    h.ingest.forget_project(&h.scope, id);
    id
}

/// The runs a project query shows in `project`.
async fn listed(h: &Harness, project: ProjectId) -> Vec<RunId> {
    let range = TimeRange {
        from: now_minus(3_600),
        to: Timestamp::now().saturating_add_micros(60_000_000),
    };
    let query = RunQuery::new(vec![project], range);
    let page = h.ch.storage.query_runs(&h.scope, &query).await.unwrap();
    page.items.iter().map(|run| run.id).collect()
}

/// A second process over the same stores: it knows no run's identity, so its
/// patches read them from the trace store.
fn other_process(h: &Harness) -> Ingest {
    Ingest::start(
        IngestStores {
            storage: Arc::new(h.ch.storage.clone()),
            meta: h.pg.meta.clone(),
            blob: h.blob.clone(),
            archive: Arc::clone(&h.archive),
        },
        IngestConfig::default(),
    )
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_late_patch_by_name_completes_its_run_and_creates_no_project() {
    let h = Harness::new().await;
    let (run, start) = (RunId::new_v7(), now_minus(5));
    send(&h.ingest, &h, vec![post(run, start, "gone")], vec![]).await;
    let tombstone = delete(&h, "gone").await;

    send(&h.ingest, &h, vec![], vec![patch(run, start, "gone")]).await;
    assert_eq!(h.project("gone").await, None, "a project was created");
    let stored = h.run(run).await.unwrap();
    assert_eq!(stored.summary.project_id, tombstone);
    assert_eq!(stored.summary.status, RunStatus::Success);
    assert!(stored.outputs.is_some());
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_late_patch_splits_no_row_when_the_name_lives_again() {
    let h = Harness::new().await;
    let (old, start) = (RunId::new_v7(), now_minus(5));
    send(&h.ingest, &h, vec![post(old, start, "reborn")], vec![]).await;
    let tombstone = delete(&h, "reborn").await;

    // Live traffic recreates the name at once.
    let (new, new_start) = (RunId::new_v7(), Timestamp::now());
    send(&h.ingest, &h, vec![post(new, new_start, "reborn")], vec![]).await;
    let reborn = h.project("reborn").await.unwrap();
    assert_ne!(reborn, tombstone);

    send(&h.ingest, &h, vec![], vec![patch(old, start, "reborn")]).await;
    let stored = h.run(old).await.unwrap();
    assert_eq!(stored.summary.project_id, tombstone);
    assert_eq!(stored.summary.status, RunStatus::Success);
    assert_eq!(
        listed(&h, reborn).await,
        [new],
        "a fragment in the live project"
    );
    assert_eq!(listed(&h, tombstone).await, [old]);

    // A run of the new project is untouched by the rule.
    send(&h.ingest, &h, vec![], vec![patch(new, new_start, "reborn")]).await;
    let stored = h.run(new).await.unwrap();
    assert_eq!(stored.summary.project_id, reborn);
    assert_eq!(stored.summary.status, RunStatus::Success);
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_late_patch_finds_its_identity_in_the_trace_store() {
    let h = Harness::new().await;
    let (run, start) = (RunId::new_v7(), now_minus(5));
    send(&h.ingest, &h, vec![post(run, start, "stored")], vec![]).await;
    let tombstone = delete(&h, "stored").await;

    let other = other_process(&h);
    send(&other, &h, vec![], vec![patch(run, start, "stored")]).await;
    other.shutdown().await;
    assert_eq!(h.project("stored").await, None);
    let stored = h.run(run).await.unwrap();
    assert_eq!(stored.summary.project_id, tombstone);
    assert_eq!(stored.summary.status, RunStatus::Success);
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_patch_without_dotted_order_follows_the_same_rule() {
    let h = Harness::new().await;
    let (run, start) = (RunId::new_v7(), now_minus(5));
    send(&h.ingest, &h, vec![post(run, start, "single")], vec![]).await;
    let tombstone = delete(&h, "single").await;

    let path = format!("/langsmith/runs/{run}");
    let body = json!({"session_name": "single", "end_time": Timestamp::now().to_rfc3339(),
                      "outputs": {"answer": 42}});
    h.ingest
        .update_run(
            h.info(&path, Some("application/json"), None),
            run,
            chunked(&serde_json::to_vec(&body).unwrap()),
        )
        .await
        .unwrap();
    assert_eq!(h.project("single").await, None);
    let stored = h.run(run).await.unwrap();
    assert_eq!(stored.summary.project_id, tombstone);
    assert_eq!(stored.summary.status, RunStatus::Success);
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_patch_without_project_stays_on_the_tombstone_and_naming_its_id_is_refused() {
    let h = Harness::new().await;
    let (run, start) = (RunId::new_v7(), now_minus(5));
    let (other, other_start) = (RunId::new_v7(), now_minus(4));
    send(
        &h.ingest,
        &h,
        vec![post(run, start, "ids"), post(other, other_start, "ids")],
        vec![],
    )
    .await;
    let tombstone = delete(&h, "ids").await;

    let mut unnamed = patch(run, start, "ids");
    unnamed.as_object_mut().unwrap().remove("session_name");
    send(&h.ingest, &h, vec![], vec![unnamed]).await;
    assert_eq!(h.run(run).await.unwrap().summary.project_id, tombstone);
    assert_eq!(h.run(run).await.unwrap().summary.status, RunStatus::Success);

    // Naming the deleted id is the producer's error: the rejection policy
    // refuses it, and the run stays open under the tombstone.
    let path = format!("/langsmith/runs/{other}");
    let body = json!({"session_id": tombstone.to_string(),
                      "end_time": Timestamp::now().to_rfc3339()});
    let refused = h
        .ingest
        .update_run(
            h.info(&path, Some("application/json"), None),
            other,
            chunked(&serde_json::to_vec(&body).unwrap()),
        )
        .await
        .unwrap_err();
    assert!(matches!(refused, IngestError::UnknownProject), "{refused}");
    let stored = h.run(other).await.unwrap();
    assert_eq!(stored.summary.project_id, tombstone);
    assert_eq!(stored.summary.status, RunStatus::Pending);
    assert_eq!(h.project("ids").await, None);
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn the_name_resolves_as_usual_for_every_run_outside_its_tombstones() {
    let h = Harness::new().await;
    let (before, before_start) = (RunId::new_v7(), now_minus(5));
    send(
        &h.ingest,
        &h,
        vec![post(before, before_start, "usual")],
        vec![],
    )
    .await;
    delete(&h, "usual").await;

    // A run of another project: naming "usual" is a producer error, which
    // forms a separate row in the name's project as before.
    let (elsewhere, elsewhere_start) = (RunId::new_v7(), now_minus(10));
    send(
        &h.ingest,
        &h,
        vec![post(elsewhere, elsewhere_start, "elsewhere")],
        vec![],
    )
    .await;
    send(
        &h.ingest,
        &h,
        vec![],
        vec![patch(elsewhere, elsewhere_start, "usual")],
    )
    .await;
    let usual = h.project("usual").await.unwrap();
    assert_eq!(listed(&h, usual).await, [elsewhere]);

    // A run nothing stored: the name resolves too, older than the deletion
    // or not.
    delete(&h, "usual").await;
    let (unknown, unknown_start) = (RunId::new_v7(), now_minus(20));
    send(
        &h.ingest,
        &h,
        vec![],
        vec![patch(unknown, unknown_start, "usual")],
    )
    .await;
    let usual = h.project("usual").await.unwrap();
    assert_eq!(listed(&h, usual).await, [unknown]);
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_notified_process_sees_a_name_it_knew_without_a_project_lose_another() {
    let h = Harness::new().await;
    let (first, first_start) = (RunId::new_v7(), now_minus(5));
    send(
        &h.ingest,
        &h,
        vec![post(first, first_start, "again")],
        vec![],
    )
    .await;
    delete(&h, "again").await;

    // The other process caches the name as it is now: no live project.
    let other = other_process(&h);
    send(&other, &h, vec![], vec![patch(first, first_start, "again")]).await;
    assert_eq!(h.project("again").await, None);

    // The name then gets a project that is deleted again, younger than the
    // deletion that process knows of. Its notification reaches that process.
    let (second, second_start) = (RunId::new_v7(), Timestamp::now());
    send(
        &h.ingest,
        &h,
        vec![post(second, second_start, "again")],
        vec![],
    )
    .await;
    let tombstone = delete(&h, "again").await;
    other.forget_project(&h.scope, tombstone);

    send(
        &other,
        &h,
        vec![],
        vec![patch(second, second_start, "again")],
    )
    .await;
    other.shutdown().await;
    assert_eq!(h.project("again").await, None, "a project was created");
    let stored = h.run(second).await.unwrap();
    assert_eq!(stored.summary.project_id, tombstone);
    assert_eq!(stored.summary.status, RunStatus::Success);
    h.drop().await;
}
