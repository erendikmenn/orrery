//! The offline archive scrub (`docs/contracts/data-model.md` section 4.4,
//! ADR 0034) against real ClickHouse and Postgres and a blob store: a
//! redacted value leaves the archive after its delay, a tombstoned trace's
//! spans leave it whatever their age, a wholly covered record is removed,
//! and an in-place replay of a scrubbed record writes the same rows.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::too_many_lines
)]

use std::sync::Arc;
use std::time::Duration;

use futures_util::stream;
use orrery_blob::{
    ArchiveConfig, ArchiveRecord, ArchiveWriter, BlobStore, Tombstone, TombstoneKind,
};
use orrery_core::ids::{RunId, TraceId, WorkspaceScope};
use orrery_core::time::Timestamp;
use orrery_ingest::body::BodyLimits;
use orrery_ingest::otlp::OtlpFormat;
use orrery_ingest::testing::otlp::{
    attributes, encode, request, run_id, span, span_id, trace, trace_id,
};
use orrery_ingest::{
    Ingest, IngestConfig, IngestStores, OtlpRequest, OtlpTransport, ReplayMode, RequestInfo,
};
use orrery_meta::testing::TestDatabase;
use orrery_server::scrub::scrub_archive;
use orrery_storage::Storage as _;
use orrery_storage::testing::TestClickHouse;
use serde_json::{Value, json};
use url::Url;

const CANARY: &str = "canary.person@example.invalid";
const DAY_MICROS: i64 = 86_400_000_000;

struct Stack {
    ch: TestClickHouse,
    pg: TestDatabase,
    dir: tempfile::TempDir,
    blob: BlobStore,
    archive: Arc<ArchiveWriter>,
    ingest: Ingest,
    scope: WorkspaceScope,
}

async fn stack() -> Stack {
    let ch = TestClickHouse::create().await;
    let pg = TestDatabase::create().await;
    let tenant = pg.meta.ensure_local_tenant().await.unwrap();
    #[allow(clippy::disallowed_methods)]
    let scope = tenant.workspace.scope();
    let dir = tempfile::tempdir().unwrap();
    let blob = BlobStore::open(&Url::from_directory_path(dir.path()).unwrap())
        .await
        .unwrap();
    let archive = Arc::new(ArchiveWriter::start(blob.clone(), ArchiveConfig::default()));
    let ingest = Ingest::start(
        IngestStores {
            storage: Arc::new(ch.storage.clone()),
            meta: pg.meta.clone(),
            blob: blob.clone(),
            archive: Arc::clone(&archive),
        },
        IngestConfig::default(),
    );
    Stack {
        ch,
        pg,
        dir,
        blob,
        archive,
        ingest,
        scope,
    }
}

impl Stack {
    async fn send(&self, spans: Vec<orrery_ingest::otlp::proto::Span>) {
        let body = encode(&request(
            attributes(&[("user.email", json!(CANARY))]),
            spans,
        ));
        self.ingest
            .otlp(
                OtlpRequest {
                    info: RequestInfo {
                        scope: self.scope,
                        job_trace: None,
                        path: "/v1/traces",
                        content_type: Some(OtlpFormat::Protobuf.content_type()),
                        content_encoding: None,
                        content_length: None,
                    },
                    transport: OtlpTransport::Http(OtlpFormat::Protobuf),
                    project: None,
                },
                stream::iter(vec![Ok::<_, std::io::Error>(bytes::Bytes::from(body))]),
            )
            .await
            .unwrap();
    }

    /// Moves every archived record to `days` ago (their `received_at` and
    /// segment key), as if it were that old.
    async fn age_archive(&self, days: i64) -> Vec<String> {
        let at = Timestamp::now().saturating_add_micros(-days * DAY_MICROS);
        let mut keys = Vec::new();
        for key in self
            .blob
            .list_archive_segments(self.scope.workspace_id())
            .await
            .unwrap()
        {
            let mut records = self.blob.read_archive_segment(&key).await.unwrap();
            for record in &mut records {
                record.envelope.received_at = at;
            }
            let moved = orrery_blob::keys::archive_segment_key(
                self.scope.workspace_id(),
                at,
                "scrub-test",
                uuid::Uuid::now_v7(),
            );
            self.blob
                .replace_archive_segment(&moved, &records)
                .await
                .unwrap();
            self.blob.replace_archive_segment(&key, &[]).await.unwrap();
            keys.push(moved);
        }
        keys
    }

    async fn records(&self) -> Vec<ArchiveRecord> {
        let mut records = Vec::new();
        for key in self
            .blob
            .list_archive_segments(self.scope.workspace_id())
            .await
            .unwrap()
        {
            records.extend(self.blob.read_archive_segment(&key).await.unwrap());
        }
        records
    }

    async fn attributes_of(&self, run: RunId) -> Value {
        let detail = self
            .ch
            .storage
            .get_run(&self.scope, run, None)
            .await
            .unwrap()
            .unwrap();
        serde_json::from_str(detail.attributes.as_deref().unwrap()).unwrap()
    }

    async fn drop(self) {
        self.ingest.shutdown().await;
        self.archive.shutdown().await;
        let _ = self.dir;
        self.ch.drop().await;
        self.pg.drop().await;
    }
}

fn in_bytes(body: &[u8], needle: &str) -> bool {
    body.windows(needle.len()).any(|w| w == needle.as_bytes())
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn the_scrub_removes_a_redacted_value_after_its_delay_only() {
    let s = stack().await;
    let (t, id) = (trace_id(), span_id());
    let at = Timestamp::now().saturating_add_micros(-1_000_000);
    s.send(vec![span(
        t,
        id,
        None,
        "x",
        at,
        Some(at),
        attributes(&[("user.email", json!(CANARY)), ("n", json!(1.5))]),
    )])
    .await;
    let run = run_id(t, id);
    let before = s.attributes_of(run).await;
    assert!(in_bytes(&s.records().await[0].body, CANARY));

    // Inside the delay nothing changes.
    let report = scrub_archive(
        &s.pg.meta,
        &s.blob,
        Duration::from_secs(7 * 86400),
        BodyLimits::default(),
    )
    .await
    .unwrap();
    assert_eq!(report.rewritten, 0, "{report:?}");
    assert!(in_bytes(&s.records().await[0].body, CANARY));

    // Past it, the value is gone from the archive and the key stays listed.
    s.age_archive(10).await;
    let report = scrub_archive(
        &s.pg.meta,
        &s.blob,
        Duration::from_secs(7 * 86400),
        BodyLimits::default(),
    )
    .await
    .unwrap();
    assert_eq!((report.rewritten, report.failed), (1, 0), "{report:?}");
    let records = s.records().await;
    assert_eq!(records.len(), 1);
    assert!(records[0].envelope.scrubbed);
    assert_eq!(records[0].envelope.content_encoding, None);
    assert!(!in_bytes(&records[0].body, CANARY));
    assert!(in_bytes(&records[0].body, "user.email"));

    // An in-place replay of the scrubbed record writes the same row.
    s.ingest
        .replay_workspace(s.scope.workspace_id(), ReplayMode::InPlace)
        .await
        .unwrap();
    assert_eq!(s.attributes_of(run).await, before);

    // A second pass finds nothing left to do.
    let again = scrub_archive(
        &s.pg.meta,
        &s.blob,
        Duration::from_secs(86400),
        BodyLimits::default(),
    )
    .await
    .unwrap();
    assert_eq!(again.rewritten, 0, "{again:?}");
    s.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_tombstone_rewrite_inside_the_delay_still_scrubs_the_key_later() {
    let s = stack().await;
    let at = Timestamp::now().saturating_add_micros(-1_000_000);
    let (doomed, kept, kept_span) = (trace_id(), trace_id(), span_id());
    // A request mixing a deleted trace and a kept one, as an exporter sends
    // them: the email is on every span.
    s.send(vec![
        span(
            doomed,
            span_id(),
            None,
            "doomed",
            at,
            Some(at),
            attributes(&[]),
        ),
        span(kept, kept_span, None, "kept", at, Some(at), attributes(&[])),
    ])
    .await;
    s.archive.shutdown().await;
    let hour = s.records().await[0].envelope.received_at.as_micros() / 3_600_000_000;
    s.blob
        .put_tombstone(
            s.scope.workspace_id(),
            &Tombstone {
                kind: TombstoneKind::Traces,
                project_id: None,
                trace_ids: vec![TraceId::from_bytes(doomed)],
                run_ids: Vec::new(),
                feedback_ids: Vec::new(),
                deleted_at: Timestamp::now(),
                hours: vec![hour],
                created_before: None,
            },
        )
        .await
        .unwrap();
    let delay = Duration::from_secs(7 * 86400);
    scrub_archive(&s.pg.meta, &s.blob, delay, BodyLimits::default())
        .await
        .unwrap();
    let records = s.records().await;
    assert_eq!(records[0].envelope.scrubbed_ops, vec![0]);
    assert!(!records[0].envelope.scrubbed, "the keys are still to do");
    assert!(
        in_bytes(&records[0].body, CANARY),
        "the email is not due yet"
    );

    s.age_archive(10).await;
    let report = scrub_archive(&s.pg.meta, &s.blob, delay, BodyLimits::default())
        .await
        .unwrap();
    assert_eq!((report.rewritten, report.failed), (1, 0), "{report:?}");
    let records = s.records().await;
    assert!(records[0].envelope.scrubbed);
    assert!(!in_bytes(&records[0].body, CANARY));
    let _ = run_id(kept, kept_span);
    s.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn the_scrub_decodes_records_within_the_configured_limits() {
    let s = stack().await;
    let at = Timestamp::now().saturating_add_micros(-1_000_000);
    s.send(vec![span(
        trace_id(),
        span_id(),
        None,
        "x",
        at,
        Some(at),
        attributes(&[("user.email", json!(CANARY))]),
    )])
    .await;
    s.archive.shutdown().await;
    s.age_archive(10).await;
    let delay = Duration::from_secs(7 * 86400);
    let tight = BodyLimits {
        max_body_bytes: 8,
        max_decoded_bytes: 8,
        ..BodyLimits::default()
    };
    let report = scrub_archive(&s.pg.meta, &s.blob, delay, tight)
        .await
        .unwrap();
    assert_eq!((report.rewritten, report.failed), (0, 1), "{report:?}");
    assert!(in_bytes(&s.records().await[0].body, CANARY));
    // The hour stays due; under the real limits the same record goes.
    let report = scrub_archive(&s.pg.meta, &s.blob, delay, BodyLimits::default())
        .await
        .unwrap();
    assert_eq!((report.rewritten, report.failed), (1, 0), "{report:?}");
    s.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn only_one_scrub_pass_runs_at_a_time() {
    let s = stack().await;
    let at = Timestamp::now().saturating_add_micros(-1_000_000);
    s.send(vec![span(
        trace_id(),
        span_id(),
        None,
        "x",
        at,
        Some(at),
        attributes(&[("user.email", json!(CANARY))]),
    )])
    .await;
    s.archive.shutdown().await;
    s.age_archive(10).await;
    let delay = Duration::from_secs(7 * 86400);

    // Another process holds the pass: this one does nothing.
    let held =
        orrery_meta::LeaderLock::try_acquire(s.pg.meta.pool(), orrery_meta::ARCHIVE_SCRUB_LOCK)
            .await
            .unwrap()
            .expect("the lock is free");
    let report = scrub_archive(&s.pg.meta, &s.blob, delay, BodyLimits::default())
        .await
        .unwrap();
    assert_eq!(report, orrery_server::scrub::ScrubReport::default());
    assert!(in_bytes(&s.records().await[0].body, CANARY));

    held.release().await;
    let report = scrub_archive(&s.pg.meta, &s.blob, delay, BodyLimits::default())
        .await
        .unwrap();
    assert_eq!(report.rewritten, 1, "{report:?}");
    s.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_bad_segment_is_retried_and_stops_no_other_workspace() {
    let s = stack().await;
    let at = Timestamp::now().saturating_add_micros(-1_000_000);
    s.send(vec![span(
        trace_id(),
        span_id(),
        None,
        "x",
        at,
        Some(at),
        attributes(&[("user.email", json!(CANARY))]),
    )])
    .await;
    s.archive.shutdown().await;
    s.age_archive(10).await;
    let records = s.records().await;
    let aged_at = records[0].envelope.received_at;

    // A second workspace holding the same record; the corrupt segment goes
    // to whichever of the two the pass lists first, so a pass that stopped
    // there would skip the other.
    let org = s.pg.meta.organizations().create("o2").await.unwrap();
    let other = s.pg.meta.workspaces().create(org.id, "w2").await.unwrap();
    let mine = s.scope.workspace_id();
    #[allow(clippy::disallowed_methods)]
    let other_scope = other.scope();
    let theirs = other_scope.workspace_id();
    let mut copied = records.clone();
    for record in &mut copied {
        record.envelope.workspace_id = theirs;
    }
    let copy_key =
        orrery_blob::keys::archive_segment_key(theirs, aged_at, "scrub-test", uuid::Uuid::now_v7());
    s.blob
        .replace_archive_segment(&copy_key, &copied)
        .await
        .unwrap();
    let first = mine.min(theirs);
    let corrupt_key =
        orrery_blob::keys::archive_segment_key(first, aged_at, "scrub-test", uuid::Uuid::now_v7());
    let corrupt_path = s.dir.path().join(&corrupt_key);
    std::fs::create_dir_all(corrupt_path.parent().unwrap()).unwrap();
    std::fs::write(&corrupt_path, b"not a zstd stream").unwrap();

    let delay = Duration::from_secs(7 * 86400);
    let report = scrub_archive(&s.pg.meta, &s.blob, delay, BodyLimits::default())
        .await
        .unwrap();
    assert_eq!(report.failed, 1, "{report:?}");
    assert_eq!(report.workspaces_failed, 0, "{report:?}");
    let second = mine.max(theirs);
    let second_segments = s.blob.list_archive_segments(second).await.unwrap();
    for key in &second_segments {
        for record in s.blob.read_archive_segment(key).await.unwrap() {
            assert!(
                !in_bytes(&record.body, CANARY),
                "the other workspace was skipped"
            );
        }
    }
    let retries = |pool: sqlx::PgPool, ws: orrery_core::ids::WorkspaceId| async move {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM archive_scrub_retries WHERE workspace_id = $1",
        )
        .bind(ws.as_uuid())
        .fetch_one(&pool)
        .await
        .unwrap()
    };
    assert_eq!(retries(s.pg.meta.pool().clone(), first).await, 1);

    // Repaired, the next pass visits the hour again, finishes it and
    // forgets it, even though the cursor passed it.
    let mut back = copied[..1].to_vec();
    back[0].envelope.workspace_id = first;
    s.blob
        .replace_archive_segment(&corrupt_key, &back)
        .await
        .unwrap();
    let again = scrub_archive(&s.pg.meta, &s.blob, delay, BodyLimits::default())
        .await
        .unwrap();
    assert_eq!(again.failed, 0, "{again:?}");
    let body = s.blob.read_archive_segment(&corrupt_key).await.unwrap();
    assert!(
        !in_bytes(&body[0].body, CANARY),
        "the retried hour was scrubbed"
    );
    assert_eq!(retries(s.pg.meta.pool().clone(), first).await, 0);
    s.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn multipart_feedback_of_a_tombstoned_run_is_scrubbed_and_replays() {
    let s = stack().await;
    let (doomed, kept) = (RunId::new_v7(), RunId::new_v7());
    let form = orrery_ingest::testing::Multipart::new();
    let content_type = form.content_type();
    let body = form
        .json(
            &format!("feedback.{}", orrery_core::ids::FeedbackId::new_v7()),
            &json!({"run_id": doomed.to_string(), "key": "k", "comment": CANARY}),
        )
        .json(
            &format!("feedback.{}", orrery_core::ids::FeedbackId::new_v7()),
            &json!({"run_id": kept.to_string(), "key": "k", "comment": "kept-note"}),
        )
        .finish();
    s.ingest
        .multipart(
            RequestInfo {
                scope: s.scope,
                job_trace: None,
                path: "/langsmith/runs/multipart",
                content_type: Some(&content_type),
                content_encoding: None,
                content_length: None,
            },
            stream::iter(vec![Ok::<_, std::io::Error>(bytes::Bytes::from(body))]),
        )
        .await
        .unwrap();
    s.archive.shutdown().await;
    let hour = s.records().await[0].envelope.received_at.as_micros() / 3_600_000_000;
    s.blob
        .put_tombstone(
            s.scope.workspace_id(),
            &Tombstone {
                kind: TombstoneKind::Traces,
                project_id: None,
                trace_ids: vec![TraceId::from_uuid(doomed.as_uuid())],
                run_ids: vec![doomed],
                feedback_ids: Vec::new(),
                deleted_at: Timestamp::now(),
                hours: vec![hour],
                created_before: None,
            },
        )
        .await
        .unwrap();
    let report = scrub_archive(
        &s.pg.meta,
        &s.blob,
        Duration::from_secs(7 * 86400),
        BodyLimits::default(),
    )
    .await
    .unwrap();
    assert_eq!(report.failed, 0, "{report:?}");
    // The raw multipart lost the comment, and each companion row of the
    // doomed run left.
    for record in s.records().await {
        assert!(
            !in_bytes(&record.body, CANARY),
            "{:?}",
            record.envelope.protocol
        );
    }
    // A replay of the rewritten body still parses: a stub, not an emptied
    // part, keeps its seq block.
    let replayed = s
        .ingest
        .replay_workspace(s.scope.workspace_id(), ReplayMode::InPlace)
        .await
        .unwrap();
    assert_eq!(replayed.failed.len(), 0, "{replayed:?}");
    s.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn tombstoned_spans_leave_the_archive_and_covered_records_go() {
    let s = stack().await;
    // Inside the delay on purpose: a tombstone does not wait for it.
    let at = Timestamp::now().saturating_add_micros(-1_000_000);
    let (doomed, kept) = (trace_id(), trace_id());
    let (doomed_span, kept_span) = (span_id(), span_id());
    s.send(vec![
        span(
            doomed,
            doomed_span,
            None,
            "doomed",
            at,
            Some(at),
            attributes(&[("secret", json!("bye"))]),
        ),
        span(
            kept,
            kept_span,
            None,
            "kept",
            at,
            Some(at),
            attributes(&[("n", json!(1))]),
        ),
    ])
    .await;
    // A record wholly of the doomed trace.
    let other_span = span_id();
    s.send(vec![span(
        doomed,
        other_span,
        None,
        "doomed2",
        at,
        Some(at),
        attributes(&[]),
    )])
    .await;

    s.archive.shutdown().await;
    let hour = s.records().await[0].envelope.received_at.as_micros() / 3_600_000_000;
    s.blob
        .put_tombstone(
            s.scope.workspace_id(),
            &Tombstone {
                kind: TombstoneKind::Traces,
                project_id: None,
                trace_ids: vec![TraceId::from_bytes(doomed)],
                run_ids: Vec::new(),
                feedback_ids: Vec::new(),
                deleted_at: Timestamp::now(),
                hours: vec![hour],
                created_before: None,
            },
        )
        .await
        .unwrap();

    let report = scrub_archive(
        &s.pg.meta,
        &s.blob,
        Duration::from_secs(7 * 86400),
        BodyLimits::default(),
    )
    .await
    .unwrap();
    assert_eq!((report.rewritten, report.removed), (1, 1), "{report:?}");
    let records = s.records().await;
    assert_eq!(records.len(), 1, "the wholly covered record is gone");
    let record = &records[0];
    assert_eq!(record.envelope.scrubbed_ops, vec![0]);
    assert!(!in_bytes(&record.body, "bye"));
    assert!(in_bytes(&record.body, "kept"));

    // A replay skips the removed position and keeps the other span.
    let fresh = TestClickHouse::create().await;
    let replay = Ingest::start(
        IngestStores {
            storage: Arc::new(fresh.storage.clone()),
            meta: s.pg.meta.clone(),
            blob: s.blob.clone(),
            archive: Arc::clone(&s.archive),
        },
        IngestConfig::default(),
    );
    replay
        .replay_workspace(s.scope.workspace_id(), ReplayMode::Fresh)
        .await
        .unwrap();
    assert!(
        fresh
            .storage
            .get_run(&s.scope, run_id(doomed, doomed_span), None)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        fresh
            .storage
            .get_run(&s.scope, run_id(kept, kept_span), None)
            .await
            .unwrap()
            .is_some()
    );
    // The pass marked the tombstone done: a second pass does nothing.
    let again = scrub_archive(
        &s.pg.meta,
        &s.blob,
        Duration::from_secs(7 * 86400),
        BodyLimits::default(),
    )
    .await
    .unwrap();
    assert_eq!((again.rewritten, again.removed), (0, 0), "{again:?}");
    let _ = trace(doomed);
    replay.shutdown().await;
    fresh.drop().await;
    s.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn langsmith_records_lose_their_tombstoned_operations_and_keep_positions() {
    let s = stack().await;
    let at = Timestamp::now().saturating_add_micros(-1_000_000);
    let (doomed, kept) = (RunId::new_v7(), RunId::new_v7());
    let post = |id: RunId, name: &str| {
        json!({
            "id": id.to_string(), "trace_id": id.to_string(), "name": name, "run_type": "chain",
            "start_time": at.to_rfc3339(),
            "dotted_order": orrery_ingest::testing::dotted_order(None, at, id),
            "inputs": {"secret": name}, "session_name": "app",
        })
    };
    let body =
        serde_json::to_vec(&json!({"post": [post(doomed, "bye"), post(kept, "stays")]})).unwrap();
    s.ingest
        .batch(
            RequestInfo {
                scope: s.scope,
                job_trace: None,
                path: "/langsmith/runs/batch",
                content_type: Some("application/json"),
                content_encoding: None,
                content_length: None,
            },
            stream::iter(vec![Ok::<_, std::io::Error>(bytes::Bytes::from(body))]),
        )
        .await
        .unwrap();
    s.archive.shutdown().await;
    let hour = s.records().await[0].envelope.received_at.as_micros() / 3_600_000_000;
    s.blob
        .put_tombstone(
            s.scope.workspace_id(),
            &Tombstone {
                kind: TombstoneKind::Traces,
                project_id: None,
                trace_ids: vec![TraceId::from_uuid(doomed.as_uuid())],
                run_ids: Vec::new(),
                feedback_ids: Vec::new(),
                deleted_at: Timestamp::now(),
                hours: vec![hour],
                created_before: None,
            },
        )
        .await
        .unwrap();
    let report = scrub_archive(
        &s.pg.meta,
        &s.blob,
        Duration::from_secs(7 * 86400),
        BodyLimits::default(),
    )
    .await
    .unwrap();
    assert_eq!((report.rewritten, report.failed), (1, 0), "{report:?}");
    let records = s.records().await;
    assert_eq!(records[0].envelope.scrubbed_ops, vec![0]);
    assert!(!in_bytes(&records[0].body, "bye"));
    assert!(in_bytes(&records[0].body, "stays"));

    let fresh = TestClickHouse::create().await;
    let replay = Ingest::start(
        IngestStores {
            storage: Arc::new(fresh.storage.clone()),
            meta: s.pg.meta.clone(),
            blob: s.blob.clone(),
            archive: Arc::clone(&s.archive),
        },
        IngestConfig::default(),
    );
    replay
        .replay_workspace(s.scope.workspace_id(), ReplayMode::Fresh)
        .await
        .unwrap();
    assert!(
        fresh
            .storage
            .get_run(&s.scope, doomed, None)
            .await
            .unwrap()
            .is_none()
    );
    let stored = fresh
        .storage
        .get_run(&s.scope, kept, None)
        .await
        .unwrap()
        .expect("the other operation of the batch replays");
    assert_eq!(stored.summary.name.as_deref(), Some("stays"));
    replay.shutdown().await;
    fresh.drop().await;
    s.drop().await;
}
