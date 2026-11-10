//! Restore drills for deletions (ADR 0034, BHV-0126, BHV-0313), against
//! real ClickHouse and Postgres and a blob store: a tombstoned trace, a
//! shred and an erasure are re-applied when a restore brings their data
//! back, without touching anything created later.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::too_many_lines
)]

use std::sync::Arc;
use std::time::Duration;

use orrery_blob::{BlobStore, ErasureMarker, Tombstone, TombstoneKind};
use orrery_core::ids::{EventId, ProjectId, RequestId, RunId, TraceId, WorkspaceScope};
use orrery_core::run::{EventKind, EventSource, RunEvent, RunFields, RunIdentity};
use orrery_core::time::Timestamp;
use orrery_meta::testing::TestDatabase;
use orrery_server::reconcile::{ReconcileReport, reconcile};
use orrery_storage::Storage;
use orrery_storage::testing::TestClickHouse;
use tempfile::TempDir;
use url::Url;

async fn blob_store(dir: &TempDir) -> BlobStore {
    BlobStore::open(&Url::from_directory_path(dir.path()).unwrap())
        .await
        .unwrap()
}

fn event(scope: &WorkspaceScope, project: ProjectId, run: RunId) -> RunEvent {
    let now = Timestamp::now();
    let request = RequestId::new_v7();
    RunEvent {
        identity: RunIdentity {
            workspace_id: scope.workspace_id(),
            project_id: project,
            trace_id: TraceId::from_uuid(run.as_uuid()),
            run_id: run,
            start_time: now,
        },
        event_id: EventId::derive(request, 0),
        seq: 1,
        kind: EventKind::Start,
        event_time: now,
        received_at: now,
        source: EventSource::Langsmith,
        request_id: request,
        fields: RunFields::default(),
    }
}

/// A workspace key row, as an old backup would hold it.
async fn store_key(
    db: &TestDatabase,
    scope: &WorkspaceScope,
    created_at: &str,
    master: &str,
    retired: bool,
) {
    sqlx::query(
        "INSERT INTO workspace_keys \
             (workspace_id, master_key_id, wrapped_key, nonce, created_at, retired_at) \
         VALUES ($1, $2, decode(repeat('00', 48), 'hex'), decode(repeat('00', 12), 'hex'), \
                 $3::timestamptz, CASE WHEN $4 THEN now() ELSE NULL END)",
    )
    .bind(scope.workspace_id().as_uuid())
    .bind(master)
    .bind(created_at)
    .bind(retired)
    .execute(db.meta.pool())
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_restore_gets_its_deletions_applied_again() {
    let ch = TestClickHouse::create().await;
    let db = TestDatabase::create().await;
    let dir = tempfile::tempdir().unwrap();
    let blob = blob_store(&dir).await;
    let tenant = db.meta.ensure_local_tenant().await.unwrap();
    #[allow(clippy::disallowed_methods)]
    let scope = tenant.workspace.scope();
    let project = db
        .meta
        .projects()
        .create(&scope, orrery_meta::NewProject::named("app"))
        .await
        .unwrap()
        .id;
    let storage: Arc<dyn Storage> = Arc::new(ch.storage.clone());

    // The state a restore brings back: a run of a deleted trace (the fence
    // row lost with Postgres), and a shredded key that is intact again.
    let run = RunId::new_v7();
    ch.storage
        .write(orrery_storage::WriteBatch::of_events(
            scope,
            vec![event(&scope, project, run)],
        ))
        .await
        .unwrap();
    let trace = TraceId::from_uuid(run.as_uuid());
    let before = Timestamp::now();
    store_key(&db, &scope, "2026-01-01T00:00:00Z", "m1", true).await;
    blob.put_tombstone(
        scope.workspace_id(),
        &Tombstone {
            kind: TombstoneKind::Traces,
            project_id: Some(project),
            trace_ids: vec![trace],
            run_ids: Vec::new(),
            feedback_ids: Vec::new(),
            deleted_at: Timestamp::now(),
            hours: Vec::new(),
            created_before: None,
        },
    )
    .await
    .unwrap();
    blob.put_tombstone(
        scope.workspace_id(),
        &Tombstone {
            kind: TombstoneKind::Shred,
            project_id: None,
            trace_ids: Vec::new(),
            run_ids: Vec::new(),
            feedback_ids: Vec::new(),
            deleted_at: Timestamp::now(),
            hours: Vec::new(),
            created_before: Some(before.saturating_add_micros(1_000_000)),
        },
    )
    .await
    .unwrap();
    // A key created after the shred stays.
    store_key(&db, &scope, "2036-01-01T00:00:00Z", "m1", false).await;

    let report = reconcile(&db.meta, &storage, &blob).await.unwrap();
    assert_eq!(report.traces_fenced, 1, "{report:?}");
    assert_eq!(report.deletions_scheduled, 1, "{report:?}");
    assert_eq!(report.keys_shredded, 1, "{report:?}");
    assert!(
        db.meta
            .trace_deletions()
            .is_fenced(&scope, trace)
            .await
            .unwrap()
    );
    let masters: Vec<(String,)> = sqlx::query_as(
        "SELECT master_key_id FROM workspace_keys WHERE workspace_id = $1 ORDER BY created_at",
    )
    .bind(scope.workspace_id().as_uuid())
    .fetch_all(db.meta.pool())
    .await
    .unwrap();
    assert_eq!(masters[0].0, "shredded");
    assert_eq!(masters[1].0, "m1", "a later key is left alone");

    // Run twice: nothing to repeat, and nothing is scheduled again once
    // the rows are gone.
    storage
        .delete_traces(&scope, &[trace], &[run])
        .await
        .unwrap();
    let again = reconcile(&db.meta, &storage, &blob).await.unwrap();
    assert_eq!(again.deletions_scheduled, 0, "{again:?}");
    assert_eq!(again.traces_fenced, 0, "{again:?}");

    // An erasure interrupted (or a restore): the workspace is erased from
    // its marker.
    blob.put_erasure_marker(&ErasureMarker {
        workspace_id: scope.workspace_id(),
        erased_at: Timestamp::now(),
    })
    .await
    .unwrap();
    let erased = reconcile(&db.meta, &storage, &blob).await.unwrap();
    assert_eq!(erased.erasures, 1, "{erased:?}");
    assert!(
        db.meta
            .workspaces()
            .find(scope.workspace_id())
            .await
            .unwrap()
            .is_none()
    );
    db.drop().await;
    ch.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_tombstone_over_the_read_cap_is_reconciled() {
    let ch = TestClickHouse::create().await;
    let db = TestDatabase::create().await;
    let dir = tempfile::tempdir().unwrap();
    let blob = blob_store(&dir).await;
    let tenant = db.meta.ensure_local_tenant().await.unwrap();
    #[allow(clippy::disallowed_methods)]
    let scope = tenant.workspace.scope();
    let storage: Arc<dyn Storage> = Arc::new(ch.storage.clone());
    let trace_ids: Vec<TraceId> = (0..1_100).map(|_| TraceId::new_v7()).collect();
    let tombstoned_runs = vec![RunId::new_v7(), RunId::new_v7()];
    blob.put_tombstone(
        scope.workspace_id(),
        &Tombstone {
            kind: TombstoneKind::Traces,
            project_id: None,
            trace_ids: trace_ids.clone(),
            run_ids: tombstoned_runs.clone(),
            feedback_ids: Vec::new(),
            deleted_at: Timestamp::now(),
            hours: Vec::new(),
            created_before: None,
        },
    )
    .await
    .unwrap();
    let report = reconcile(&db.meta, &storage, &blob).await.unwrap();
    assert_eq!(report.traces_fenced, 1_100, "{report:?}");
    // A list too long for one read must not be a workspace failure.
    assert_eq!(report.failures, 0, "{report:?}");
    assert!(
        db.meta
            .trace_deletions()
            .is_fenced(&scope, trace_ids[1_099])
            .await
            .unwrap()
    );
    let run_fence = db
        .meta
        .trace_deletions()
        .fenced_runs_among(&scope, &tombstoned_runs)
        .await
        .unwrap();
    assert_eq!(
        run_fence.len(),
        tombstoned_runs.len(),
        "the run fence comes back too"
    );
    db.drop().await;
    ch.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_restored_store_is_cleaned_after_the_workspace_row_is_gone() {
    let ch = TestClickHouse::create().await;
    let db = TestDatabase::create().await;
    let dir = tempfile::tempdir().unwrap();
    let blob = blob_store(&dir).await;
    let tenant = db.meta.ensure_local_tenant().await.unwrap();
    #[allow(clippy::disallowed_methods)]
    let scope = tenant.workspace.scope();
    let workspace = scope.workspace_id();
    let storage: Arc<dyn Storage> = Arc::new(ch.storage.clone());
    orrery_server::erase::erase_workspace(&db.meta, &storage, &blob, workspace, Duration::ZERO)
        .await
        .unwrap();
    // Nothing to do: the marker's workspace is gone and left nothing.
    let nothing = reconcile(&db.meta, &storage, &blob).await.unwrap();
    assert_eq!(nothing, ReconcileReport::default());

    // A restored ClickHouse and blob store, or a writer in flight.
    let run = RunId::new_v7();
    storage
        .write(orrery_storage::WriteBatch::of_events(
            scope,
            vec![event(&scope, ProjectId::new_v7(), run)],
        ))
        .await
        .unwrap();
    let leftover = dir.path().join(format!("payloads/{workspace}/left"));
    std::fs::create_dir_all(leftover.parent().unwrap()).unwrap();
    std::fs::write(&leftover, b"late").unwrap();

    let report = reconcile(&db.meta, &storage, &blob).await.unwrap();
    assert_eq!(report.erasures, 1, "{report:?}");
    assert!(storage.get_run(&scope, run, None).await.unwrap().is_none());
    assert!(!leftover.exists());
    let again = reconcile(&db.meta, &storage, &blob).await.unwrap();
    assert_eq!(again, ReconcileReport::default());
    db.drop().await;
    ch.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn one_bad_tombstone_workspace_does_not_stop_the_others() {
    let ch = TestClickHouse::create().await;
    let db = TestDatabase::create().await;
    let dir = tempfile::tempdir().unwrap();
    let blob = blob_store(&dir).await;
    let tenant = db.meta.ensure_local_tenant().await.unwrap();
    let org = db.meta.organizations().create("second").await.unwrap();
    let other = db.meta.workspaces().create(org.id, "w2").await.unwrap();
    #[allow(clippy::disallowed_methods)]
    let scopes = [tenant.workspace.scope(), other.scope()];
    let storage: Arc<dyn Storage> = Arc::new(ch.storage.clone());
    let bad = *scopes
        .iter()
        .min_by_key(|scope| scope.workspace_id())
        .unwrap();
    let good = *scopes
        .iter()
        .max_by_key(|scope| scope.workspace_id())
        .unwrap();
    // The workspace the pass lists first holds an unreadable tombstone.
    let path = dir.path().join(format!(
        "tombstones/v1/{}/traces-bad.json",
        bad.workspace_id()
    ));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"not json").unwrap();
    let trace = TraceId::new_v7();
    blob.put_tombstone(
        good.workspace_id(),
        &Tombstone {
            kind: TombstoneKind::Traces,
            project_id: None,
            trace_ids: vec![trace],
            run_ids: Vec::new(),
            feedback_ids: Vec::new(),
            deleted_at: Timestamp::now(),
            hours: Vec::new(),
            created_before: None,
        },
    )
    .await
    .unwrap();
    let report = reconcile(&db.meta, &storage, &blob).await.unwrap();
    assert_eq!(report.failures, 1, "{report:?}");
    assert_eq!(report.traces_fenced, 1, "{report:?}");
    assert!(
        db.meta
            .trace_deletions()
            .is_fenced(&good, trace)
            .await
            .unwrap()
    );
    db.drop().await;
    ch.drop().await;
}
