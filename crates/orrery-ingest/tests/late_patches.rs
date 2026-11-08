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
use std::time::Duration;

use orrery_blob::{ArchiveConfig, ArchiveWriter};
use orrery_core::ids::{ProjectId, RunId, WorkspaceScope};
use orrery_core::query::{RunQuery, TimeRange};
use orrery_core::run::RunStatus;
use orrery_core::time::Timestamp;
use orrery_ingest::testing::dotted_order;
use orrery_ingest::{Ingest, IngestConfig, IngestError, IngestStores, ReplayReport};
use orrery_storage::Storage as _;
use orrery_storage::testing::TestClickHouse;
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

/// A batch of `body` into the workspace of `scope`.
async fn send_in(h: &Harness, scope: WorkspaceScope, body: Value) {
    let body = serde_json::to_vec(&body).unwrap();
    let mut info = h.info("/langsmith/runs/batch", Some("application/json"), None);
    info.scope = scope;
    h.ingest.batch(info, chunked(&body)).await.unwrap();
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
    listed_in(&h.ch, h, project).await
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

/// A process archiving as node `node`: within a receive hour, replay reads
/// the nodes in name order, whatever the receive times were.
fn on_node(h: &Harness, node: &str) -> Ingest {
    let archive = ArchiveWriter::start(
        h.blob.clone(),
        ArchiveConfig {
            node: node.to_owned(),
            flush_interval: Duration::from_millis(20),
            ..ArchiveConfig::default()
        },
    );
    Ingest::start(
        IngestStores {
            storage: Arc::new(h.ch.storage.clone()),
            meta: h.pg.meta.clone(),
            blob: h.blob.clone(),
            archive: Arc::new(archive),
        },
        IngestConfig::default(),
    )
}

/// The archive of `h` replayed into a fresh trace store, without a failure.
async fn replayed(h: &Harness) -> (TestClickHouse, ReplayReport) {
    let (fresh, report) = replayed_with_failures(h).await;
    assert!(report.failed.is_empty(), "{report:?}");
    (fresh, report)
}

/// The archive of `h` replayed into a fresh trace store.
async fn replayed_with_failures(h: &Harness) -> (TestClickHouse, ReplayReport) {
    let fresh = TestClickHouse::create().await;
    let replay = Ingest::start(
        IngestStores {
            storage: Arc::new(fresh.storage.clone()),
            meta: h.pg.meta.clone(),
            blob: h.blob.clone(),
            archive: Arc::clone(&h.archive),
        },
        IngestConfig::default(),
    );
    let report = replay
        .replay_workspace(h.scope.workspace_id(), orrery_ingest::ReplayMode::InPlace)
        .await
        .unwrap();
    replay.shutdown().await;
    (fresh, report)
}

/// The runs `store` lists in `project`.
async fn listed_in(store: &TestClickHouse, h: &Harness, project: ProjectId) -> Vec<RunId> {
    let range = TimeRange {
        from: now_minus(3_600),
        to: Timestamp::now().saturating_add_micros(60_000_000),
    };
    let query = RunQuery::new(vec![project], range);
    let page = store.storage.query_runs(&h.scope, &query).await.unwrap();
    page.items.iter().map(|run| run.id).collect()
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

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_named_patch_replayed_before_its_refused_create_never_reaches_the_live_project() {
    let h = Harness::new().await;
    let (run, start) = (RunId::new_v7(), now_minus(5));
    let creating = on_node(&h, "zzz-create");
    send(&creating, &h, vec![post(run, start, "reborn")], vec![]).await;
    let tombstone = h.project("reborn").await.unwrap();
    assert!(
        h.pg.meta
            .projects()
            .delete(&h.scope, tombstone)
            .await
            .unwrap()
    );
    creating.forget_project(&h.scope, tombstone);

    // The name lives again, and the old run's patch comes through a process
    // whose segments replay first.
    let patching = on_node(&h, "aaa-patch");
    let (new, new_start) = (RunId::new_v7(), Timestamp::now());
    send(&patching, &h, vec![post(new, new_start, "reborn")], vec![]).await;
    let reborn = h.project("reborn").await.unwrap();
    send(&patching, &h, vec![], vec![patch(run, start, "reborn")]).await;
    assert_eq!(h.run(run).await.unwrap().summary.project_id, tombstone);
    creating.shutdown().await;
    patching.shutdown().await;

    let (fresh, report) = replayed(&h).await;
    let stored = fresh.storage.get_run(&h.scope, run, None).await.unwrap();
    assert_eq!(stored, None, "{report:?}");
    assert_eq!(listed_in(&fresh, &h, reborn).await, [new]);
    assert_eq!(report.skipped.get("project deleted since"), Some(&1));
    fresh.drop().await;
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_named_patch_replayed_before_a_live_create_lands_where_it_landed() {
    let h = Harness::new().await;
    let (run, start) = (RunId::new_v7(), now_minus(5));
    let (other, other_start) = (RunId::new_v7(), now_minus(4));
    let creating = on_node(&h, "zzz-create");
    let (here, there) = ("here", "there");
    send(
        &creating,
        &h,
        vec![post(run, start, here), post(other, other_start, here)],
        vec![],
    )
    .await;
    let patching = on_node(&h, "aaa-patch");
    send(
        &patching,
        &h,
        vec![],
        vec![patch(run, start, here), patch(other, other_start, there)],
    )
    .await;
    creating.shutdown().await;
    patching.shutdown().await;

    let (fresh, report) = replayed(&h).await;
    assert!(report.skipped.is_empty(), "{report:?}");
    let (here, there) = (
        h.project(here).await.unwrap(),
        h.project(there).await.unwrap(),
    );
    let stored = fresh.storage.get_run(&h.scope, run, None).await.unwrap();
    assert_eq!(stored, h.run(run).await);
    assert_eq!(stored.unwrap().summary.status, RunStatus::Success);
    // The producer's error is kept: the fragment in the project it named.
    for project in [here, there] {
        let mut replayed = listed_in(&fresh, &h, project).await;
        let mut original = listed(&h, project).await;
        replayed.sort_unstable();
        original.sort_unstable();
        assert_eq!(replayed, original);
    }
    assert_eq!(listed(&h, there).await, [other]);
    fresh.drop().await;
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_patch_without_project_replayed_before_its_refused_create_never_reaches_default() {
    let h = Harness::new().await;
    let (run, start) = (RunId::new_v7(), now_minus(5));
    let creating = on_node(&h, "zzz-create");
    send(&creating, &h, vec![post(run, start, "gone")], vec![]).await;
    let tombstone = h.project("gone").await.unwrap();
    assert!(
        h.pg.meta
            .projects()
            .delete(&h.scope, tombstone)
            .await
            .unwrap()
    );
    creating.forget_project(&h.scope, tombstone);

    let patching = on_node(&h, "aaa-patch");
    let mut unnamed = patch(run, start, "gone");
    unnamed.as_object_mut().unwrap().remove("session_name");
    send(&patching, &h, vec![], vec![unnamed]).await;
    let default = h.project("default").await.unwrap();
    assert_eq!(h.run(run).await.unwrap().summary.project_id, tombstone);
    creating.shutdown().await;
    patching.shutdown().await;

    let (fresh, report) = replayed(&h).await;
    let stored = fresh.storage.get_run(&h.scope, run, None).await.unwrap();
    assert_eq!(stored, None, "{report:?}");
    assert_eq!(listed_in(&fresh, &h, default).await, []);
    assert_eq!(report.skipped.get("project deleted since"), Some(&1));
    fresh.drop().await;
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_patch_with_another_start_is_not_the_run_in_the_tombstone() {
    let h = Harness::new().await;
    let (run, start) = (RunId::new_v7(), now_minus(5));
    send(&h.ingest, &h, vec![post(run, start, "twin")], vec![]).await;
    let tombstone = delete(&h, "twin").await;

    // The same run id with another identity is a producer error: the gate
    // keeps only the run that lies in the tombstone, so the name resolves as
    // usual and the event forms a separate row there.
    send(
        &h.ingest,
        &h,
        vec![],
        vec![patch(run, now_minus(6), "twin")],
    )
    .await;
    let live = h.project("twin").await.expect("the name resolves as usual");
    assert_ne!(live, tombstone);
    assert_eq!(listed(&h, live).await, [run]);
    assert_eq!(listed(&h, tombstone).await, [run]);
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_tombstone_of_another_name_keeps_no_patch() {
    let h = Harness::new().await;
    let (run, start) = (RunId::new_v7(), now_minus(5));
    send(&h.ingest, &h, vec![post(run, start, "first")], vec![]).await;
    let tombstone = delete(&h, "first").await;
    let (other, other_start) = (RunId::new_v7(), Timestamp::now());
    send(
        &h.ingest,
        &h,
        vec![post(other, other_start, "second")],
        vec![],
    )
    .await;
    let second = delete(&h, "second").await;

    // "second" lost a project after the run started, so the gate reads the
    // run: it lies in a tombstone, but not in one of that name.
    send(&h.ingest, &h, vec![], vec![patch(run, start, "second")]).await;
    let live = h.project("second").await.expect("the name resolves");
    assert_ne!(live, second);
    assert_eq!(listed(&h, live).await, [run]);
    assert_eq!(listed(&h, tombstone).await, [run]);
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_deletion_forgets_that_its_project_was_no_tombstone() {
    let h = Harness::new().await;
    let (first, first_start) = (RunId::new_v7(), now_minus(5));
    send(
        &h.ingest,
        &h,
        vec![post(first, first_start, "flip")],
        vec![],
    )
    .await;
    delete(&h, "flip").await;

    // A run started before that deletion, created in the name's next project:
    // the gate reads it, and caches that this project is no tombstone.
    let (run, start) = (RunId::new_v7(), now_minus(30));
    send(&h.ingest, &h, vec![post(run, start, "flip")], vec![]).await;
    let second = h.project("flip").await.unwrap();
    let mut progress = patch(run, start, "flip");
    progress.as_object_mut().unwrap().remove("end_time");
    send(&h.ingest, &h, vec![], vec![progress]).await;
    assert_eq!(h.run(run).await.unwrap().summary.project_id, second);

    // It becomes one, and the cached answer must not split the run.
    let deleted = delete(&h, "flip").await;
    assert_eq!(deleted, second);
    send(&h.ingest, &h, vec![], vec![patch(run, start, "flip")]).await;
    assert_eq!(h.project("flip").await, None, "a project was created");
    let stored = h.run(run).await.unwrap();
    assert_eq!(stored.summary.project_id, second);
    assert_eq!(stored.summary.status, RunStatus::Success);
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_deletion_moves_no_patch_of_another_workspace() {
    let h = Harness::new().await;
    let tenant = h.pg.meta.ensure_local_tenant().await.unwrap();
    let workspaces = h.pg.meta.workspaces();
    let theirs = workspaces.create(tenant.organization.id, "theirs").await;
    #[allow(clippy::disallowed_methods)]
    let theirs = theirs.unwrap().scope();

    let (mine, start) = (RunId::new_v7(), now_minus(5));
    let (other, other_start) = (RunId::new_v7(), now_minus(5));
    send(&h.ingest, &h, vec![post(mine, start, "shared")], vec![]).await;
    send_in(
        &h,
        theirs,
        json!({"post": [post(other, other_start, "shared")]}),
    )
    .await;
    let projects = h.pg.meta.projects();
    let live = projects.get_by_name(&theirs, "shared").await.unwrap();
    let live = live.unwrap().id;
    let tombstone = delete(&h, "shared").await;

    // Their patch names the name that lost a project only here.
    send_in(
        &h,
        theirs,
        json!({"patch": [patch(other, other_start, "shared")]}),
    )
    .await;
    let stored = h.ch.storage.get_run(&theirs, other, None).await.unwrap();
    let stored = stored.unwrap();
    assert_eq!(stored.summary.project_id, live);
    assert_eq!(stored.summary.status, RunStatus::Success);

    // A run id of this workspace means nothing there: no tombstone keeps it.
    send_in(&h, theirs, json!({"patch": [patch(mine, start, "shared")]})).await;
    let stored = h.ch.storage.get_run(&theirs, mine, None).await.unwrap();
    assert_eq!(stored.unwrap().summary.project_id, live);
    let stored = h.run(mine).await.unwrap();
    assert_eq!(stored.summary.project_id, tombstone);
    assert_eq!(stored.summary.status, RunStatus::Pending);
    assert_eq!(h.project("shared").await, None);
    h.drop().await;
}

/// A strict expected failure: this test states a known gap and fails when it
/// is closed, which is the moment to make it assert the run's end instead.
/// An update without `dotted_order` has no identity of its own, so it cannot
/// wait for a create that replays after it, and only the archive keeps it.
#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn known_gap_a_patch_without_dotted_order_replayed_before_its_create_is_lost() {
    let h = Harness::new().await;
    let (run, start) = (RunId::new_v7(), now_minus(5));
    let creating = on_node(&h, "zzz-create");
    send(&creating, &h, vec![post(run, start, "kept")], vec![]).await;
    let patching = on_node(&h, "aaa-patch");
    let path = format!("/langsmith/runs/{run}");
    let body = json!({"end_time": Timestamp::now().to_rfc3339(), "outputs": {"answer": 42}});
    patching
        .update_run(
            h.info(&path, Some("application/json"), None),
            run,
            chunked(&serde_json::to_vec(&body).unwrap()),
        )
        .await
        .unwrap();
    assert_eq!(h.run(run).await.unwrap().summary.status, RunStatus::Success);
    creating.shutdown().await;
    patching.shutdown().await;

    let (fresh, report) = replayed_with_failures(&h).await;
    let stored = fresh.storage.get_run(&h.scope, run, None).await.unwrap();
    assert_eq!(stored.unwrap().summary.status, RunStatus::Pending);
    assert_eq!(report.failed.values().sum::<usize>(), 1, "{report:?}");
    fresh.drop().await;
    h.drop().await;
}
