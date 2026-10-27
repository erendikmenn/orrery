//! The harness of the ingest integration tests: ingest over a fresh
//! ClickHouse database, a fresh Postgres database with the local tenant,
//! and a blob store in a temporary directory.

#![allow(dead_code)]

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures_util::stream;
use orrery_blob::{ArchiveConfig, ArchiveWriter, BlobStore};
use orrery_core::ids::{ProjectId, RunId, WorkspaceScope};
use orrery_core::run::RunDetail;
use orrery_ingest::{IngestConfig, IngestStores, LangSmithIngest, RequestInfo};
use orrery_meta::testing::TestDatabase;
use orrery_storage::Storage as _;
use orrery_storage::testing::TestClickHouse;
use url::Url;

pub struct Harness {
    pub ch: TestClickHouse,
    pub pg: TestDatabase,
    pub blob: BlobStore,
    pub archive: Arc<ArchiveWriter>,
    pub ingest: LangSmithIngest,
    pub scope: WorkspaceScope,
    _dir: tempfile::TempDir,
}

impl Harness {
    pub async fn new() -> Self {
        Self::with_config(IngestConfig::default()).await
    }

    pub async fn with_config(config: IngestConfig) -> Self {
        let ch = TestClickHouse::create().await;
        let pg = TestDatabase::create().await;
        let tenant = pg.meta.ensure_local_tenant().await.unwrap();
        #[allow(clippy::disallowed_methods)]
        let scope = tenant.workspace.scope();
        let dir = tempfile::tempdir().unwrap();
        let blob = BlobStore::open(&Url::from_directory_path(dir.path()).unwrap())
            .await
            .unwrap();
        let archive = Arc::new(ArchiveWriter::start(
            blob.clone(),
            ArchiveConfig {
                flush_interval: Duration::from_millis(20),
                ..ArchiveConfig::default()
            },
        ));
        let ingest = LangSmithIngest::start(
            IngestStores {
                storage: Arc::new(ch.storage.clone()),
                meta: pg.meta.clone(),
                blob: blob.clone(),
                archive: Arc::clone(&archive),
            },
            IngestConfig {
                deferred_interval: Duration::from_millis(50),
                ..config
            },
        );
        Self {
            ch,
            pg,
            blob,
            archive,
            ingest,
            scope,
            _dir: dir,
        }
    }

    pub fn info<'a>(
        &self,
        path: &'a str,
        content_type: Option<&'a str>,
        content_encoding: Option<&'a str>,
    ) -> RequestInfo<'a> {
        RequestInfo {
            scope: self.scope,
            path,
            content_type,
            content_encoding,
            content_length: None,
        }
    }

    pub async fn run(&self, run_id: RunId) -> Option<RunDetail> {
        self.ch
            .storage
            .get_run(&self.scope, run_id, None)
            .await
            .unwrap()
    }

    pub async fn project(&self, name: &str) -> Option<ProjectId> {
        self.pg
            .meta
            .projects()
            .get_by_name(&self.scope, name)
            .await
            .unwrap()
            .map(|p| p.id)
    }

    pub async fn drop(self) {
        self.ingest.shutdown().await;
        self.archive.shutdown().await;
        self.ch.drop().await;
        self.pg.drop().await;
    }
}

/// A body as a stream of small chunks, like a chunked upload.
pub fn chunked(
    body: &[u8],
) -> impl futures_util::Stream<Item = Result<Bytes, std::io::Error>> + Unpin + use<> {
    let chunks: Vec<Result<Bytes, std::io::Error>> = body
        .chunks(16 * 1024)
        .map(|chunk| Ok(Bytes::copy_from_slice(chunk)))
        .collect();
    stream::iter(chunks)
}

/// The JSON value of a stored inline payload.
pub fn json(text: &str) -> serde_json::Value {
    serde_json::from_str(text).unwrap()
}
