//! Workspace erasure against real ClickHouse and Postgres and a blob store
//! (ADR 0034): every row and blob goes, a marker stays, and every Postgres
//! table with a `workspace_id` cascades from the workspace.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

use std::sync::Arc;
use std::time::Duration;

use orrery_blob::BlobStore;
use orrery_core::ids::{EventId, ProjectId, RequestId, RunId, TraceId, WorkspaceScope};
use orrery_core::job::JobKind;
use orrery_core::run::{EventKind, EventSource, RunEvent, RunFields, RunIdentity};
use orrery_core::time::Timestamp;
use orrery_meta::testing::TestDatabase;
use orrery_queue::{Holder, JobQueue, LeaseRequest, NewJob, QueueConfig};
use orrery_server::erase::erase_workspace;
use orrery_storage::Storage;
use orrery_storage::testing::TestClickHouse;
use tempfile::TempDir;
use url::Url;

async fn blob_store(dir: &TempDir) -> BlobStore {
    BlobStore::open(&Url::from_directory_path(dir.path()).unwrap())
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn every_workspace_table_cascades_from_the_workspace() {
    let db = TestDatabase::create().await;
    // A table is erased with its workspace when a chain of ON DELETE CASCADE
    // foreign keys leads to `workspaces`; every table naming a workspace_id
    // must be reachable that way.
    let tables: Vec<(String,)> = sqlx::query_as(
        "SELECT DISTINCT c.table_name::text FROM information_schema.columns c \
         JOIN information_schema.tables t USING (table_schema, table_name) \
         WHERE c.table_schema = 'public' AND c.column_name = 'workspace_id' \
           AND t.table_type = 'BASE TABLE'",
    )
    .fetch_all(db.meta.pool())
    .await
    .unwrap();
    let edges: Vec<(String, String)> = sqlx::query_as(
        "SELECT rel.relname::text, ref.relname::text FROM pg_constraint con \
         JOIN pg_class rel ON rel.oid = con.conrelid \
         JOIN pg_class ref ON ref.oid = con.confrelid \
         WHERE con.contype = 'f' AND con.confdeltype = 'c'",
    )
    .fetch_all(db.meta.pool())
    .await
    .unwrap();
    let mut erased: std::collections::BTreeSet<String> = ["workspaces".to_owned()].into();
    loop {
        let before = erased.len();
        for (child, parent) in &edges {
            if erased.contains(parent) {
                erased.insert(child.clone());
            }
        }
        if erased.len() == before {
            break;
        }
    }
    let survivors: Vec<&str> = tables
        .iter()
        .map(|(t,)| t.as_str())
        .filter(|t| !erased.contains(*t))
        .collect();
    assert_eq!(survivors, Vec::<&str>::new());
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn erasing_a_workspace_removes_its_rows_and_blobs_and_leaves_a_marker() {
    let ch = TestClickHouse::create().await;
    let db = TestDatabase::create().await;
    let tenant = db.meta.ensure_local_tenant().await.unwrap();
    #[allow(clippy::disallowed_methods)]
    let scope: WorkspaceScope = tenant.workspace.scope();
    let workspace = tenant.workspace.id;
    let dir = tempfile::tempdir().unwrap();
    let blob = blob_store(&dir).await;

    // A row in the trace store, a blob under every prefix.
    let run = RunId::new_v7();
    let now = Timestamp::now();
    let request = RequestId::new_v7();
    let event = RunEvent {
        identity: RunIdentity {
            workspace_id: workspace,
            project_id: ProjectId::new_v7(),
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
    };
    ch.storage
        .write(orrery_storage::WriteBatch::of_events(scope, vec![event]))
        .await
        .unwrap();
    assert!(
        ch.storage
            .get_run(&scope, run, None)
            .await
            .unwrap()
            .is_some()
    );
    for key in [
        format!("archive/v1/{workspace}/2026/01/01/00/n-a.seg.zst"),
        format!("tombstones/v1/{workspace}/traces-1.json"),
        format!("payloads/{workspace}/x"),
        format!("attachments/{workspace}/y"),
        format!("examples/{workspace}/z"),
        format!("replays/11111111-1111-1111-1111-111111111111/payloads/{workspace}/p"),
    ] {
        let path = dir.path().join(&key);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"data").unwrap();
    }

    let storage: Arc<dyn Storage> = Arc::new(ch.storage.clone());
    let removed = erase_workspace(&db.meta, &storage, &blob, workspace, Duration::ZERO)
        .await
        .unwrap();
    assert_eq!(removed, 6);
    assert!(
        ch.storage
            .get_run(&scope, run, None)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        db.meta
            .workspaces()
            .find(workspace)
            .await
            .unwrap()
            .is_none()
    );

    let markers = blob.list_erasure_markers().await.unwrap();
    assert_eq!(markers.len(), 1);
    assert_eq!(markers[0].workspace_id, workspace);

    // Erasing again (a crash, a restore) is safe.
    let removed = erase_workspace(&db.meta, &storage, &blob, workspace, Duration::ZERO)
        .await
        .unwrap();
    assert_eq!(removed, 0);
    db.drop().await;
    ch.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_leased_job_key_stops_working_when_the_settle_starts() {
    let ch = TestClickHouse::create().await;
    let db = TestDatabase::create().await;
    let tenant = db.meta.ensure_local_tenant().await.unwrap();
    #[allow(clippy::disallowed_methods)]
    let scope: WorkspaceScope = tenant.workspace.scope();
    let workspace = tenant.workspace.id;
    let dir = tempfile::tempdir().unwrap();
    let blob = blob_store(&dir).await;
    let queue = JobQueue::new(db.meta.pool().clone(), QueueConfig::default());
    let kind = JobKind::new("evaluate_run").unwrap();
    queue
        .enqueue(&scope, &[NewJob::new(kind.clone(), "erase:job")])
        .await
        .unwrap();
    let lease = LeaseRequest {
        holder: Holder::new("token", "worker").unwrap(),
        kinds: vec![kind],
        max_jobs: 1,
        lease_for: Duration::from_secs(600),
        wait: Duration::ZERO,
    };
    let job = queue.lease(&lease).await.unwrap().remove(0);
    assert!(
        queue
            .job_access(&job.key, Some("token"))
            .await
            .unwrap()
            .is_some(),
        "the key works before the erasure"
    );

    let storage: Arc<dyn Storage> = Arc::new(ch.storage.clone());
    let erasing = {
        let (meta, storage, blob) = (db.meta.clone(), storage.clone(), blob.clone());
        tokio::spawn(async move {
            erase_workspace(&meta, &storage, &blob, workspace, Duration::from_secs(2)).await
        })
    };
    // Inside the settle, before anything is removed: the marker is written
    // only after the leases ended.
    while blob.list_erasure_markers().await.unwrap().is_empty() {
        tokio::task::yield_now().await;
    }
    assert!(
        queue
            .job_access(&job.key, Some("token"))
            .await
            .unwrap()
            .is_none(),
        "the lease ended before the settle"
    );
    erasing.await.unwrap().unwrap();
    db.drop().await;
    ch.drop().await;
}
