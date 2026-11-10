//! Exact attachment, archive and orphan boundaries using a real filesystem.
use bytes::Bytes;
use futures_util::TryStreamExt as _;
use orrery_blob::archive::{
    ArchiveConfig, ArchiveEnvelope, ArchiveProtocol, ArchiveRecord, ArchiveWriter,
};
use orrery_blob::orphans::OrphanKind;
use orrery_blob::{BlobStore, collect};
use orrery_core::ids::{
    EventId, ProjectId, RequestId, RunId, TraceId, WorkspaceId, WorkspaceScope,
};
use orrery_core::run::RunIdentity;
use orrery_core::time::Timestamp;
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use url::Url;

fn envelope(workspace: WorkspaceId) -> ArchiveEnvelope {
    ArchiveEnvelope {
        request_id: RequestId::new_v7(),
        received_at: Timestamp::from_micros(1_800_000_000_000_000),
        workspace_id: workspace,
        protocol: ArchiveProtocol::LangsmithRun,
        path: String::new(),
        content_type: None,
        content_encoding: None,
        project_hint: None,
        seq_base: 1,
        seq_count: 1,
        mapping_rules: 1,
        rejected_feedback: vec![],
        feedback_materialized: false,
        redacted_keys: Vec::new(),
        scrubbed_ops: Vec::new(),
        scrubbed: false,
    }
}

#[tokio::test]
#[allow(clippy::disallowed_methods)] // Synthetic test workspace, with no HTTP authentication.
async fn lim020_attachment_upload_boundary_roundtrips_without_extra_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let store = BlobStore::open(&Url::from_directory_path(dir.path()).unwrap())
        .await
        .unwrap();
    let workspace = WorkspaceId::new_v7();
    let scope = WorkspaceScope::new(workspace);
    let identity = RunIdentity {
        workspace_id: workspace,
        project_id: ProjectId::new_v7(),
        trace_id: TraceId::new_v7(),
        run_id: RunId::new_v7(),
        start_time: Timestamp::now(),
    };
    for bytes in [8 * 1024 * 1024, 8 * 1024 * 1024 + 1] {
        let mut writer = store
            .run_attachment_writer(&identity, EventId::new_v7(), 0, u64::MAX)
            .unwrap();
        writer.write(Bytes::from(vec![7; bytes])).await.unwrap();
        let attachment = writer
            .finish("limit", "application/octet-stream")
            .await
            .unwrap();
        let actual = collect(
            store
                .open_attachment(&scope, &attachment.blob_key)
                .await
                .unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(actual.len(), bytes);
        assert!(actual.iter().all(|byte| *byte == 7));
        assert_eq!(attachment.size_bytes, bytes as u64);
    }
}

#[tokio::test]
async fn lim024_archive_envelope_exact_limit_and_one_byte_over_are_atomic() {
    let dir = tempfile::tempdir().unwrap();
    let store = BlobStore::open(&Url::from_directory_path(dir.path()).unwrap())
        .await
        .unwrap();
    let workspace = WorkspaceId::new_v7();
    let writer = ArchiveWriter::start(store.clone(), ArchiveConfig::default());
    let mut at = envelope(workspace);
    let overhead = at.to_json().unwrap().len();
    at.path = "a".repeat(65_536 - overhead);
    assert_eq!(at.to_json().unwrap().len(), 65_536);
    let record = ArchiveRecord {
        envelope: at.clone(),
        body: Bytes::from_static(b"{}"),
    };
    let stored = writer.append(record.clone()).await.unwrap();
    assert_eq!(
        store
            .read_archive_segment(&stored.segment_key)
            .await
            .unwrap(),
        vec![record]
    );
    let before = store.list_archive_segments(workspace).await.unwrap();
    at.path.push('a');
    assert!(
        writer
            .append(ArchiveRecord {
                envelope: at,
                body: Bytes::new()
            })
            .await
            .is_err()
    );
    assert_eq!(
        before,
        store.list_archive_segments(workspace).await.unwrap()
    );
    writer.shutdown().await;
}

#[tokio::test]
async fn lim024_archive_record_group_at_default_and_lowered_capacity() {
    for maximum in [10_000, 16] {
        let dir = tempfile::tempdir().unwrap();
        let store = BlobStore::open(&Url::from_directory_path(dir.path()).unwrap())
            .await
            .unwrap();
        let workspace = WorkspaceId::new_v7();
        let writer = Arc::new(ArchiveWriter::start(
            store.clone(),
            ArchiveConfig {
                max_group_records: maximum,
                flush_interval: Duration::from_secs(60),
                ..ArchiveConfig::default()
            },
        ));
        let mut pending = Vec::new();
        for _ in 0..=maximum {
            let writer = Arc::clone(&writer);
            let record = ArchiveRecord {
                envelope: envelope(workspace),
                body: Bytes::from_static(b"x"),
            };
            pending.push(tokio::spawn(
                async move { writer.append(record).await.unwrap() },
            ));
        }
        // The default-sized group must flush by count, not by the 60-second timer.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            if pending.iter().filter(|handle| handle.is_finished()).count() >= maximum {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "count boundary did not flush"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        writer.shutdown().await;
        for task in pending {
            task.await.unwrap();
        }
        let mut sizes = Vec::new();
        for segment in store.list_archive_segments(workspace).await.unwrap() {
            sizes.push(store.read_archive_segment(&segment).await.unwrap().len());
        }
        sizes.sort_unstable();
        assert_eq!(sizes, vec![1, maximum]);
    }
}

#[tokio::test]
async fn lim050_orphan_cutoff_is_strict_and_listing_has_no_side_effect() {
    let dir = tempfile::tempdir().unwrap();
    let store = BlobStore::open(&Url::from_directory_path(dir.path()).unwrap())
        .await
        .unwrap();
    let workspace = WorkspaceId::new_v7();
    let now_seconds = 1_800_000_000_u64;
    let cutoff =
        Timestamp::from_micros(i64::try_from((now_seconds - 24 * 3_600) * 1_000_000).unwrap());
    let mut expected = Vec::new();
    let mut all = Vec::new();
    for age in [23 * 3_600, 24 * 3_600, 24 * 3_600 + 1] {
        let key = format!(
            "attachments/{workspace}/2026/10/29/{}/{}/0",
            RunId::new_v7(),
            EventId::new_v7()
        );
        let path = dir.path().join(&key);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"fixture").unwrap();
        std::fs::File::open(&path)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(now_seconds - age))
            .unwrap();
        if age > 24 * 3_600 {
            expected.push(key.clone());
        }
        all.push(path);
    }
    let actual: Vec<String> = store
        .stale_blobs(OrphanKind::RunAttachment, cutoff)
        .try_collect()
        .await
        .unwrap();
    assert_eq!(actual, expected);
    assert!(
        all.iter()
            .all(|path| std::fs::read(path).unwrap() == b"fixture")
    );
    for key in actual {
        store.delete_orphan(&key).await.unwrap();
    }
    assert!(all[0].exists());
    assert!(all[1].exists());
    assert!(!all[2].exists());
}

#[tokio::test]
async fn lim024_archive_group_bytes_and_timer_default_and_lowered() {
    for maximum in [8 << 20, 64 << 10] {
        for delta in [-1_i64, 0, 1] {
            let dir = tempfile::tempdir().unwrap();
            let store = BlobStore::open(&Url::from_directory_path(dir.path()).unwrap())
                .await
                .unwrap();
            let writer = Arc::new(ArchiveWriter::start(
                store.clone(),
                ArchiveConfig {
                    max_group_bytes: maximum,
                    flush_interval: Duration::from_secs(60),
                    ..ArchiveConfig::default()
                },
            ));
            let envelope = envelope(WorkspaceId::new_v7());
            // Group accounting includes the envelope and 64 bytes of record bookkeeping.
            let payload = usize::try_from(
                i64::try_from(maximum - envelope.to_json().unwrap().len() - 64).unwrap() + delta,
            )
            .unwrap();
            let record = ArchiveRecord {
                envelope,
                body: Bytes::from(vec![b'a'; payload]),
            };
            let pending = tokio::spawn({
                let writer = Arc::clone(&writer);
                let record = record.clone();
                async move { writer.append(record).await.unwrap() }
            });
            if delta < 0 {
                tokio::time::sleep(Duration::from_millis(100)).await;
                assert!(!pending.is_finished());
                writer.shutdown().await;
            }
            let stored = tokio::time::timeout(Duration::from_secs(5), pending)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                store
                    .read_archive_segment(&stored.segment_key)
                    .await
                    .unwrap(),
                vec![record]
            );
            writer.shutdown().await;
        }
    }
    for interval in [Duration::from_millis(250), Duration::from_millis(20)] {
        let dir = tempfile::tempdir().unwrap();
        let store = BlobStore::open(&Url::from_directory_path(dir.path()).unwrap())
            .await
            .unwrap();
        let writer = ArchiveWriter::start(
            store.clone(),
            ArchiveConfig {
                flush_interval: interval,
                ..ArchiveConfig::default()
            },
        );
        let record = ArchiveRecord {
            envelope: envelope(WorkspaceId::new_v7()),
            body: Bytes::from_static(b"{}"),
        };
        let started = std::time::Instant::now();
        let stored = writer.append(record.clone()).await.unwrap();
        assert!(started.elapsed() >= interval);
        assert!(started.elapsed() < interval + Duration::from_secs(2));
        assert_eq!(
            store
                .read_archive_segment(&stored.segment_key)
                .await
                .unwrap(),
            vec![record]
        );
        writer.shutdown().await;
    }
}

mod attachment_concurrency {
    use async_trait::async_trait;
    use bytes::Bytes;
    use futures_util::stream::BoxStream;
    use object_store::{
        CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore,
        PutMultipartOptions, PutOptions, PutPayload, PutResult, Result, UploadPart, path::Path,
    };
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use tokio::sync::Semaphore;

    #[derive(Debug)]
    struct Counters {
        started: AtomicUsize,
        active: AtomicUsize,
        maximum: AtomicUsize,
        gate: Semaphore,
    }
    #[derive(Debug)]
    struct Gated {
        inner: Arc<dyn ObjectStore>,
        counts: Arc<Counters>,
    }
    impl std::fmt::Display for Gated {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("gated real filesystem")
        }
    }
    #[derive(Debug)]
    struct Upload {
        inner: Box<dyn MultipartUpload>,
        counts: Arc<Counters>,
    }
    #[async_trait]
    impl MultipartUpload for Upload {
        #[allow(clippy::expect_used)] // Test-owned gate is never closed.
        fn put_part(&mut self, data: PutPayload) -> UploadPart {
            assert_eq!(data.content_length(), 8 * 1024 * 1024);
            let pending = self.inner.put_part(data);
            let counts = Arc::clone(&self.counts);
            Box::pin(async move {
                counts.started.fetch_add(1, Ordering::SeqCst);
                let active = counts.active.fetch_add(1, Ordering::SeqCst) + 1;
                counts.maximum.fetch_max(active, Ordering::SeqCst);
                counts
                    .gate
                    .acquire()
                    .await
                    .expect("test gate remains open")
                    .forget();
                let result = pending.await;
                counts.active.fetch_sub(1, Ordering::SeqCst);
                result
            })
        }
        async fn complete(&mut self) -> Result<PutResult> {
            self.inner.complete().await
        }
        async fn abort(&mut self) -> Result<()> {
            self.inner.abort().await
        }
    }
    #[async_trait]
    impl ObjectStore for Gated {
        async fn put_opts(
            &self,
            path: &Path,
            data: PutPayload,
            opts: PutOptions,
        ) -> Result<PutResult> {
            self.inner.put_opts(path, data, opts).await
        }
        async fn put_multipart_opts(
            &self,
            path: &Path,
            opts: PutMultipartOptions,
        ) -> Result<Box<dyn MultipartUpload>> {
            Ok(Box::new(Upload {
                inner: self.inner.put_multipart_opts(path, opts).await?,
                counts: Arc::clone(&self.counts),
            }))
        }
        async fn get_opts(&self, path: &Path, opts: GetOptions) -> Result<GetResult> {
            self.inner.get_opts(path, opts).await
        }
        fn delete_stream(
            &self,
            paths: BoxStream<'static, Result<Path>>,
        ) -> BoxStream<'static, Result<Path>> {
            self.inner.delete_stream(paths)
        }
        fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, Result<ObjectMeta>> {
            self.inner.list(prefix)
        }
        async fn list_with_delimiter(&self, prefix: Option<&Path>) -> Result<ListResult> {
            self.inner.list_with_delimiter(prefix).await
        }
        async fn copy_opts(&self, from: &Path, to: &Path, opts: CopyOptions) -> Result<()> {
            self.inner.copy_opts(from, to, opts).await
        }
    }

    #[tokio::test]
    async fn lim020_four_parts_in_flight_and_fifth_waits_without_a_partial_object() {
        use orrery_blob::{BlobError, BlobStore, collect};
        use orrery_core::ids::{DatasetId, ExampleId, WorkspaceId, WorkspaceScope};
        use std::time::{Duration, Instant};
        let dir = tempfile::tempdir().unwrap();
        let counts = Arc::new(Counters {
            started: AtomicUsize::new(0),
            active: AtomicUsize::new(0),
            maximum: AtomicUsize::new(0),
            gate: Semaphore::new(0),
        });
        let store = BlobStore::from_object_store(
            Arc::new(Gated {
                inner: Arc::new(
                    object_store::local::LocalFileSystem::new_with_prefix(dir.path()).unwrap(),
                ),
                counts: Arc::clone(&counts),
            }),
            "gated local filesystem",
        );
        #[allow(clippy::disallowed_methods)]
        let scope = WorkspaceScope::new(WorkspaceId::new_v7());
        let mut writer = store
            .example_attachment_writer(
                &scope,
                DatasetId::new_v7(),
                ExampleId::new_v7(),
                uuid::Uuid::now_v7(),
                0,
                u64::MAX,
            )
            .unwrap();
        let key = writer.key().to_owned();
        let pending = tokio::spawn(async move {
            for _ in 0..6 {
                writer
                    .write(Bytes::from(vec![7; 8 * 1024 * 1024]))
                    .await
                    .unwrap();
            }
            writer
                .finish("parts", "application/octet-stream")
                .await
                .unwrap()
        });
        let end = Instant::now() + Duration::from_secs(5);
        while counts.started.load(Ordering::SeqCst) < 4 {
            assert!(Instant::now() < end);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(counts.started.load(Ordering::SeqCst), 4);
        assert!(!pending.is_finished());
        assert!(matches!(
            store.open_attachment(&scope, &key).await,
            Err(BlobError::NotFound)
        ));
        counts.gate.add_permits(1);
        while counts.started.load(Ordering::SeqCst) < 5 {
            assert!(Instant::now() < end);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(counts.active.load(Ordering::SeqCst), 4);
        counts.gate.add_permits(6);
        let attachment = pending.await.unwrap();
        assert_eq!(counts.maximum.load(Ordering::SeqCst), 4);
        assert_eq!(counts.started.load(Ordering::SeqCst), 6);
        assert_eq!(counts.active.load(Ordering::SeqCst), 0);
        let actual = collect(store.open_attachment(&scope, &key).await.unwrap())
            .await
            .unwrap();
        assert_eq!(actual.len(), 6 * 8 * 1024 * 1024);
        assert!(actual.iter().all(|byte| *byte == 7));
        assert_eq!(attachment.blake3, blake3::hash(&actual).to_hex().as_str());
    }
}
