//! Repeated CLI workspace selectors must schedule one ordered replay, so
//! physical event counts remain equal to the archive (ADR 0042).
#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use clap::Parser as _;
use futures_util::stream;
use orrery_blob::{ArchiveConfig, ArchiveWriter, BlobStore};
use orrery_core::ids::{RunId, WorkspaceScope};
use orrery_core::time::Timestamp;
use orrery_ingest::{Ingest, IngestConfig, IngestStores, RequestInfo};
use orrery_meta::testing::TestDatabase;
use orrery_server::Cli;
use orrery_server::replay::{ReplayOptions, replay};
use orrery_storage::Storage as _;
use orrery_storage::testing::TestClickHouse;
use serde_json::json;
use url::Url;

struct Source {
    ch: TestClickHouse,
    pg: TestDatabase,
    _dir: tempfile::TempDir,
    scope: WorkspaceScope,
    id: RunId,
    blob_url: Url,
}

async fn source() -> Source {
    let ch = TestClickHouse::create().await;
    let pg = TestDatabase::create().await;
    let tenant = pg.meta.ensure_local_tenant().await.unwrap();
    #[allow(clippy::disallowed_methods)]
    let scope = tenant.workspace.scope();
    let dir = tempfile::tempdir().unwrap();
    let blob_url = Url::from_directory_path(dir.path()).unwrap();
    let blob = BlobStore::open(&blob_url).await.unwrap();
    let archive = Arc::new(ArchiveWriter::start(blob.clone(), ArchiveConfig::default()));
    let ingest = Ingest::start(
        IngestStores {
            storage: Arc::new(ch.storage.clone()),
            meta: pg.meta.clone(),
            blob,
            archive: Arc::clone(&archive),
        },
        IngestConfig::default(),
    );
    let id = RunId::new_v7();
    let body = json!({"id": id, "start_time": Timestamp::now(), "name": "once",
                      "run_type": "chain", "session_name": "selector-replay"});
    ingest
        .create_run(
            RequestInfo {
                scope,
                job_trace: None,
                path: "/langsmith/runs",
                content_type: Some("application/json"),
                content_encoding: None,
                content_length: None,
            },
            stream::iter([Ok::<_, std::io::Error>(Bytes::from(body.to_string()))]),
        )
        .await
        .unwrap();
    ingest.shutdown().await;
    archive.shutdown().await;

    Source {
        ch,
        pg,
        _dir: dir,
        scope,
        id,
        blob_url,
    }
}

async fn wait_for_project_lookup(pg: &TestDatabase) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() \
                 AND wait_event_type = 'Lock' AND wait_event = 'relation'",
            )
            .fetch_one(pg.meta.pool())
            .await
            .unwrap();
            if waiting > 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn repeated_workspace_selectors_replay_each_archive_once() {
    let Source {
        ch,
        pg,
        _dir,
        scope,
        id,
        blob_url,
    } = source().await;
    let target = TestClickHouse::create().await;
    let mut config = Cli::try_parse_from(["orrery"])
        .unwrap()
        .settings
        .resolve()
        .unwrap();
    config.clickhouse = orrery_storage::testing::config(&target.name);
    config.clickhouse.writer.flush_interval = Duration::from_millis(500);
    config.postgres = pg.config.clone();
    config.blob_url = blob_url;
    let options = ReplayOptions {
        workspaces: vec![scope.workspace_id(); 8],
        parallel: 8,
        ..ReplayOptions::default()
    };
    // Every competing replay passes its empty-target/create check before
    // resolving the archived project. Hold that resolution at the real DB.
    let mut held = pg.meta.pool().begin().await.unwrap();
    sqlx::query("LOCK TABLE projects IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *held)
        .await
        .unwrap();
    let task = tokio::spawn(async move { replay(&config, &options).await });
    wait_for_project_lookup(&pg).await;
    // Give already-dispatched selectors time to reach the same DB barrier.
    // The fixed dispatcher has one waiter; the old dispatcher has eight.
    tokio::time::sleep(Duration::from_millis(100)).await;
    held.rollback().await.unwrap();
    let report = task.await.unwrap().unwrap();
    let rows: Vec<serde_json::Value> = target
        .run_event_rows()
        .await
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        rows.len(),
        1,
        "one physical event per archived create: {report}"
    );
    let run = target
        .storage
        .get_run(&scope, id, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(run.summary.event_count, 1);
    assert_eq!(report["workspaces"].as_object().unwrap().len(), 1);
    assert_eq!(
        report["workspaces"][scope.workspace_id().to_string()]["records"],
        1
    );
    assert_eq!(
        report["workspaces"][scope.workspace_id().to_string()]["written"],
        1
    );
    target.drop().await;
    ch.drop().await;
    pg.drop().await;
}
