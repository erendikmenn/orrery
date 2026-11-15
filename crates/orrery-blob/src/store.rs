//! The blob store handle.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures_util::StreamExt as _;
use futures_util::stream::BoxStream;
use object_store::aws::AmazonS3Builder;
use object_store::local::LocalFileSystem;
use object_store::memory::InMemory;
use object_store::path::Path;
use object_store::prefix::PrefixStore;
use object_store::{BackoffConfig, ObjectStore, ObjectStoreExt as _, PutPayload, RetryConfig};
use url::Url;

use orrery_core::metrics::metrics;

use crate::error::BlobError;
use crate::http::HyperConnector;

/// The key of the object that readiness checks read (and write when it is
/// missing).
const PROBE_KEY: &str = "health/probe";
/// What the roles that acknowledge writes overwrite to check that they may
/// write (K2).
const WRITE_PROBE_KEY: &str = "health/write-probe";

/// Retries of one S3 request: transient failures (connection errors,
/// throttling, 5xx) are retried with exponential backoff for at most this
/// long, so an acknowledgement that waits on the blob store stays bounded.
fn s3_retry() -> RetryConfig {
    RetryConfig {
        backoff: BackoffConfig {
            init_backoff: Duration::from_millis(50),
            max_backoff: Duration::from_secs(2),
            base: 2.0,
        },
        max_retries: 5,
        retry_timeout: Duration::from_secs(30),
    }
}

/// A blob store: payloads over the offload threshold, attachments and the
/// raw event archive, under one root (`docs/architecture.md` section 6.5).
///
/// `object_store` provides the backends (the local filesystem, S3 and any
/// S3-compatible service, memory for tests); this handle adds orrery's key
/// layout, offload format, archive and URL signing on top. Cheap to clone.
#[derive(Clone)]
pub struct BlobStore {
    store: Arc<dyn ObjectStore>,
    location: String,
}

impl std::fmt::Debug for BlobStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BlobStore")
            .field("location", &self.location)
            .finish_non_exhaustive()
    }
}

impl BlobStore {
    /// Opens the store at `url`:
    ///
    /// - `file:///path`: a directory, created if missing. Every write is
    ///   flushed to disk (file and directory `fsync`) before it returns, so
    ///   whatever orrery acknowledged survives a crash or power loss.
    /// - `s3://bucket[/prefix]`: an S3 bucket, or a bucket of an
    ///   S3-compatible service. Region, endpoint and credentials come from
    ///   the standard `AWS_*` environment variables (`AWS_REGION`,
    ///   `AWS_ENDPOINT_URL`, `AWS_ALLOW_HTTP`, static keys, web identity,
    ///   ECS and instance credentials).
    pub async fn open(url: &Url) -> Result<Self, BlobError> {
        match url.scheme() {
            "file" => {
                let path = url
                    .to_file_path()
                    .map_err(|()| BlobError::InvalidUrl("not a local file path"))?;
                tokio::fs::create_dir_all(&path)
                    .await
                    .map_err(|err| BlobError::Unavailable {
                        summary: "cannot create the blob directory",
                        diagnostic: err.to_string(),
                    })?;
                let local = LocalFileSystem::new_with_prefix(&path)
                    .map_err(|err| BlobError::store("cannot open the blob directory", err))?
                    .with_fsync(true);
                Ok(Self::new(Arc::new(local), url.as_str()))
            }
            "s3" => {
                let bucket = url
                    .host_str()
                    .filter(|bucket| !bucket.is_empty())
                    .ok_or(BlobError::InvalidUrl("an s3:// URL needs a bucket"))?;
                let s3 = AmazonS3Builder::from_env()
                    .with_bucket_name(bucket)
                    .with_http_connector(HyperConnector)
                    .with_retry(s3_retry())
                    .build()
                    .map_err(|err| BlobError::store("cannot configure S3", err))?;
                let prefix = url.path().trim_matches('/');
                let store: Arc<dyn ObjectStore> = if prefix.is_empty() {
                    Arc::new(s3)
                } else {
                    let prefix = Path::parse(prefix)
                        .map_err(|_| BlobError::InvalidUrl("invalid S3 key prefix"))?;
                    Arc::new(PrefixStore::new(s3, prefix))
                };
                Ok(Self::new(store, url.as_str()))
            }
            _ => Err(BlobError::InvalidUrl("expected file:// or s3://")),
        }
    }

    /// A store in memory, for tests.
    pub fn in_memory() -> Self {
        Self::new(Arc::new(InMemory::new()), "memory://")
    }

    /// A store over any `object_store` backend.
    pub fn from_object_store(store: Arc<dyn ObjectStore>, location: impl Into<String>) -> Self {
        Self::new(store, location)
    }

    fn new(store: Arc<dyn ObjectStore>, location: impl Into<String>) -> Self {
        Self {
            store,
            location: location.into(),
        }
    }

    /// Where the store is (its URL), for logs.
    pub fn location(&self) -> &str {
        &self.location
    }

    /// Checks that the store answers: reads the probe object, writing it
    /// first if it is missing (so the first check also proves that orrery
    /// may write).
    pub async fn check(&self) -> Result<(), BlobError> {
        let probe = Path::from(PROBE_KEY);
        match self.store.head(&probe).await {
            Ok(_) => Ok(()),
            Err(object_store::Error::NotFound { .. }) => self
                .put(PROBE_KEY, Bytes::from_static(b"orrery"))
                .await
                .map_err(|err| match err {
                    BlobError::NotFound => BlobError::Unavailable {
                        summary: "check",
                        diagnostic: "probe write failed".to_owned(),
                    },
                    err => err,
                }),
            Err(err) => Err(BlobError::store("check", err)),
        }
    }

    /// Checks that orrery may write to the store: overwrites the write
    /// probe object with a few bytes. `/readyz` of the roles that
    /// acknowledge writes calls it, at most every few seconds (K2).
    pub async fn probe_write(&self) -> Result<(), BlobError> {
        self.put(WRITE_PROBE_KEY, Bytes::from_static(b"orrery"))
            .await
            .map_err(|err| match err {
                BlobError::NotFound => BlobError::Unavailable {
                    summary: "probe_write",
                    diagnostic: "probe write failed".to_owned(),
                },
                err => err,
            })
    }

    /// Writes `bytes` at `key`, replacing what is there. Durable when it
    /// returns.
    pub(crate) async fn put(&self, key: &str, bytes: Bytes) -> Result<(), BlobError> {
        observed("put", async {
            self.store
                .put(&path(key)?, PutPayload::from_bytes(bytes))
                .await
                .map_err(|err| BlobError::store("put", err))?;
            Ok(())
        })
        .await
    }

    /// Deletes a blob of the workspace of `scope`; a missing blob is fine.
    pub async fn delete_owned(
        &self,
        scope: &orrery_core::ids::WorkspaceScope,
        key: &str,
    ) -> Result<(), BlobError> {
        if crate::keys::workspace_of(key) != Some(scope.workspace_id()) {
            return Err(BlobError::ForeignKey);
        }
        match self.delete(key).await {
            Err(BlobError::NotFound) | Ok(()) => Ok(()),
            Err(err) => Err(err),
        }
    }

    /// Reads the blob at `key`, refusing one larger than `limit` bytes
    /// before reading it.
    pub(crate) async fn get(&self, key: &str, limit: u64) -> Result<Bytes, BlobError> {
        observed("get", async {
            let result = self
                .store
                .get(&path(key)?)
                .await
                .map_err(|err| BlobError::store("get", err))?;
            if result.meta.size > limit {
                return Err(BlobError::TooLarge { limit });
            }
            result
                .bytes()
                .await
                .map_err(|err| BlobError::store("get", err))
        })
        .await
    }

    /// Deletes the blob at `key`.
    pub(crate) async fn delete(&self, key: &str) -> Result<(), BlobError> {
        observed("delete", async {
            self.store
                .delete(&path(key)?)
                .await
                .map_err(|err| BlobError::store("delete", err))
        })
        .await
    }

    /// Copies the blob at `from` to `to` inside the store, replacing what
    /// is there.
    pub(crate) async fn copy(&self, from: &str, to: &str) -> Result<(), BlobError> {
        observed("copy", async {
            self.store
                .copy(&path(from)?, &path(to)?)
                .await
                .map_err(|err| BlobError::store("copy", err))
        })
        .await
    }

    /// Streams the blob at `key`: its size and its bytes.
    pub(crate) async fn get_stream(
        &self,
        key: &str,
    ) -> Result<(u64, BoxStream<'static, Result<Bytes, BlobError>>), BlobError> {
        let result = observed("get_stream", async {
            self.store
                .get(&path(key)?)
                .await
                .map_err(|err| BlobError::store("get", err))
        })
        .await?;
        let size = result.meta.size;
        let stream = result
            .into_stream()
            .map(|chunk| chunk.map_err(|err| BlobError::store("get", err)))
            .boxed();
        Ok((size, stream))
    }

    /// The `object_store` backend.
    pub(crate) fn backend(&self) -> &Arc<dyn ObjectStore> {
        &self.store
    }
}

/// Runs one blob store operation, counting it by outcome and timing it
/// (`orrery_blob_operations_total`, `orrery_blob_operation_duration_seconds`).
pub(crate) async fn observed<T>(
    operation: &'static str,
    run: impl std::future::Future<Output = Result<T, BlobError>>,
) -> Result<T, BlobError> {
    let started = std::time::Instant::now();
    let result = run.await;
    let outcome = match &result {
        Ok(_) => "ok",
        Err(err) => err.kind(),
    };
    metrics().blob_operation(operation, outcome, started.elapsed());
    result
}

/// A key as an `object_store` path. orrery's keys are already
/// `/`-separated relative paths without empty, `.` or `..` segments.
pub(crate) fn path(key: &str) -> Result<Path, BlobError> {
    Path::parse(key).map_err(|_| BlobError::ForeignKey)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn the_write_probe_fails_on_a_root_that_takes_no_write() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("blobs");
        let store = BlobStore::open(&Url::from_directory_path(&root).unwrap())
            .await
            .unwrap();
        store.check().await.unwrap();
        store.probe_write().await.unwrap();
        assert!(root.join(WRITE_PROBE_KEY).is_file());
        let read_only = std::fs::Permissions::from_mode(0o555);
        std::fs::set_permissions(root.join("health"), read_only.clone()).unwrap();
        std::fs::set_permissions(&root, read_only).unwrap();
        let refused = store.probe_write().await;
        // Reads still pass: only the probe write tells.
        store.check().await.unwrap();
        let writable = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(&root, writable.clone()).unwrap();
        std::fs::set_permissions(root.join("health"), writable).unwrap();
        assert!(
            matches!(refused, Err(BlobError::Unavailable { .. })),
            "{refused:?}"
        );
        store.probe_write().await.unwrap();
    }

    #[tokio::test]
    async fn local_stores_are_created_and_checked() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("nested/blobs");
        let url = Url::from_directory_path(&root).unwrap();
        let store = BlobStore::open(&url).await.unwrap();
        assert_eq!(store.location(), url.as_str());
        store.check().await.unwrap();
        assert!(root.join(PROBE_KEY).is_file());
        // Again, now that the probe exists.
        store.check().await.unwrap();

        store
            .put("payloads/x/y", Bytes::from_static(b"hello"))
            .await
            .unwrap();
        assert_eq!(store.get("payloads/x/y", 5).await.unwrap(), "hello");
        assert!(matches!(
            store.get("payloads/x/y", 4).await,
            Err(BlobError::TooLarge { limit: 4 })
        ));
        assert!(matches!(
            store.get("payloads/x/missing", 10).await,
            Err(BlobError::NotFound)
        ));
        let (size, stream) = store.get_stream("payloads/x/y").await.unwrap();
        assert_eq!(size, 5);
        let chunks: Vec<_> = stream.collect().await;
        assert_eq!(chunks.len(), 1);
        assert!(matches!(
            store.put("a/../b", Bytes::new()).await,
            Err(BlobError::ForeignKey)
        ));
        assert!(format!("{store:?}").contains("blobs"));
    }

    #[tokio::test]
    async fn only_file_and_s3_urls_open() {
        for url in ["ftp://host/x", "http://host/x"] {
            let err = BlobStore::open(&Url::parse(url).unwrap())
                .await
                .unwrap_err();
            assert!(matches!(err, BlobError::InvalidUrl(_)), "{url}: {err}");
        }
    }

    #[tokio::test]
    async fn s3_urls_configure_a_bucket_and_prefix_without_connecting() {
        // Building the client does not touch the network.
        let store = BlobStore::open(&Url::parse("s3://bucket/some/prefix/").unwrap())
            .await
            .unwrap();
        assert_eq!(store.location(), "s3://bucket/some/prefix/");
        let store = BlobStore::open(&Url::parse("s3://bucket").unwrap())
            .await
            .unwrap();
        assert_eq!(store.location(), "s3://bucket");
    }

    #[tokio::test]
    async fn memory_stores_work_for_tests() {
        let store = BlobStore::in_memory();
        store.check().await.unwrap();
        store.put("k", Bytes::from_static(b"v")).await.unwrap();
        assert_eq!(store.get("k", 1).await.unwrap(), "v");
    }
}
