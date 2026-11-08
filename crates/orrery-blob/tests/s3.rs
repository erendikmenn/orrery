//! The blob store against an S3-compatible server: offloaded payloads,
//! attachments (and their server-side copies to examples), archive
//! segments.
//!
//! `ORRERY_TEST_S3_URL` names a bucket (`s3://bucket`) of a server
//! configured through the standard variables (`AWS_ENDPOINT_URL`,
//! `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, `AWS_REGION`,
//! `AWS_ALLOW_HTTP`); every run writes under a fresh prefix.
//! `scripts/test-integration.sh` (`just test-integration`, CI) starts the
//! `SeaweedFS` of `deploy/docker-compose.yml` and sets them. Without them the
//! test fails, saying so: a test that cannot run must not pass.

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

use std::sync::Arc;

use bytes::Bytes;
use orrery_blob::archive::{ArchiveConfig, ArchiveEnvelope, ArchiveProtocol, ArchiveRecord};
use orrery_blob::{ArchiveWriter, BlobError, BlobStore, ExampleAttachmentTarget, collect};
use orrery_core::ids::{
    DatasetId, EventId, ExampleId, ProjectId, RequestId, RunId, TraceId, WorkspaceId,
    WorkspaceScope,
};
use orrery_core::run::{PayloadField, RunIdentity};
use orrery_core::time::Timestamp;
use url::Url;

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
#[allow(clippy::too_many_lines)]
async fn s3_stores_payloads_attachments_and_archive_segments() {
    let Ok(bucket) = std::env::var("ORRERY_TEST_S3_URL") else {
        panic!(
            "ORRERY_TEST_S3_URL is not set, so the S3 test cannot run: run the \
             integration tests with `just test-integration` (scripts/test-integration.sh), \
             which starts the S3-compatible store and sets it and the AWS_* variables"
        );
    };
    let url = Url::parse(&format!(
        "{}/orrery-it-{}",
        bucket.trim_end_matches('/'),
        uuid::Uuid::new_v4().simple()
    ))
    .unwrap();
    let store = BlobStore::open(&url).await.unwrap();
    store.check().await.unwrap();
    store.check().await.unwrap();

    let workspace = WorkspaceId::new_v7();
    let scope = WorkspaceScope::new(workspace);
    let identity = RunIdentity {
        workspace_id: workspace,
        project_id: ProjectId::new_v7(),
        trace_id: TraceId::new_v7(),
        run_id: RunId::new_v7(),
        start_time: Timestamp::now(),
    };

    // An offloaded payload.
    let text = format!("{{\"t\":\"{}\"}}", "x".repeat(200_000));
    let payload = store
        .store_run_payload(
            &identity,
            EventId::new_v7(),
            PayloadField::Inputs,
            text.clone(),
        )
        .await
        .unwrap();
    let pointer = payload.pointer.unwrap();
    assert_eq!(store.fetch_payload(&scope, &pointer).await.unwrap(), text);

    // A small attachment (one PUT) and a large one (a multipart upload).
    for size in [10_usize, 20 * 1024 * 1024] {
        let mut writer = store
            .run_attachment_writer(&identity, EventId::new_v7(), 0, u64::MAX)
            .unwrap();
        let chunk = Bytes::from(vec![7_u8; 1024 * 1024]);
        let mut left = size;
        while left > 0 {
            let n = left.min(chunk.len());
            writer.write(chunk.slice(..n)).await.unwrap();
            left -= n;
        }
        let attachment = writer
            .finish("a", "application/octet-stream")
            .await
            .unwrap();
        let bytes = collect(
            store
                .open_attachment(&scope, &attachment.blob_key)
                .await
                .unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(bytes.len(), size);
        assert_eq!(blake3::hash(&bytes).to_hex().as_str(), attachment.blake3);

        // Copied to an example server side, then deleted.
        let target = ExampleAttachmentTarget {
            dataset_id: DatasetId::new_v7(),
            example_id: ExampleId::new_v7(),
            upload: uuid::Uuid::now_v7(),
            part_index: 0,
        };
        let copy = store
            .copy_to_example_attachment(&scope, &attachment, target)
            .await
            .unwrap();
        let copied = collect(store.open_attachment(&scope, &copy.blob_key).await.unwrap())
            .await
            .unwrap();
        assert_eq!(blake3::hash(&copied).to_hex().as_str(), attachment.blake3);
        store
            .delete_example_blobs(&scope, std::slice::from_ref(&copy.blob_key))
            .await
            .unwrap();
        assert!(matches!(
            store.open_attachment(&scope, &copy.blob_key).await,
            Err(BlobError::NotFound)
        ));
    }

    // Archive segments.
    let writer = Arc::new(ArchiveWriter::start(
        store.clone(),
        ArchiveConfig::default(),
    ));
    let record = ArchiveRecord {
        envelope: ArchiveEnvelope {
            request_id: RequestId::new_v7(),
            received_at: Timestamp::now(),
            workspace_id: workspace,
            protocol: ArchiveProtocol::OtlpHttpProtobuf,
            path: "/v1/traces".to_owned(),
            content_type: Some("application/x-protobuf".to_owned()),
            content_encoding: Some("gzip".to_owned()),
            project_hint: None,
            seq_base: 1,
            seq_count: 3,
            mapping_rules: 1,
            rejected_feedback: Vec::new(),
            feedback_materialized: false,
            redacted_keys: Vec::new(),
            scrubbed_ops: Vec::new(),
            scrubbed: false,
        },
        body: Bytes::from_static(b"\x0a\x00"),
    };
    let archived = writer.append(record.clone()).await.unwrap();
    writer.shutdown().await;
    let segments = store.list_archive_segments(workspace).await.unwrap();
    assert_eq!(segments, [archived.segment_key.to_string()]);
    assert_eq!(
        store.read_archive_segment(&segments[0]).await.unwrap(),
        [record]
    );
}
