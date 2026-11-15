//! O2: replay preserves evidence while physical row diagnostics may grow.
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::too_many_lines)]
mod common;
use bytes::Bytes;
use common::{Harness, chunked};
use orrery_blob::{ArchiveEnvelope, ArchiveProtocol, ArchiveRecord};
use orrery_core::{
    ids::{RequestId, RunId},
    query::{RunQuery, TimeRange},
    time::Timestamp,
};
use orrery_ingest::{Ingest, IngestConfig, IngestStores, OtlpRequest, OtlpTransport, Replayed};
use orrery_ingest::{
    otlp::OtlpFormat,
    testing::{dotted_order, otlp},
};
use orrery_storage::{Storage as _, testing::TestClickHouse};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn repeated_update_and_otlp_replay_changes_only_physical_counts_on_both_views() {
    let h = Harness::new().await;
    let start = Timestamp::now().saturating_add_micros(-10_000_000);
    let id = RunId::new_v7();
    h.ingest.create_run(h.info("/langsmith/runs",Some("application/json"),None),chunked(&serde_json::to_vec(&json!({"id":id,"start_time":start,"name":"before","run_type":"chain","session_name":"replay"})).unwrap())).await.unwrap();
    h.ingest
        .update_run(
            h.info(
                &format!("/langsmith/runs/{id}"),
                Some("application/json"),
                None,
            ),
            id,
            chunked(
                &serde_json::to_vec(&json!({"name":"winner","outputs":{"answer":42}})).unwrap(),
            ),
        )
        .await
        .unwrap();
    let sid = otlp::span_id();
    let tid = otlp::trace_id();
    let otlp_id = otlp::run_id(tid, sid);
    let req = otlp::request(
        vec![],
        vec![otlp::span(
            tid,
            sid,
            None,
            "otlp",
            start,
            None,
            otlp::attributes(&[
                ("input.value", json!("{\"n\":1E003}")),
                ("input.mime_type", json!("application/json")),
            ]),
        )],
    );
    h.ingest
        .otlp(
            OtlpRequest {
                info: h.info("/v1/traces", Some("application/x-protobuf"), None),
                transport: OtlpTransport::Http(OtlpFormat::Protobuf),
                project: Some(b"replay"),
            },
            chunked(&otlp::encode(&req)),
        )
        .await
        .unwrap();
    let mut records = Vec::new();
    for segment in h
        .blob
        .list_archive_segments(h.scope.workspace_id())
        .await
        .unwrap()
    {
        records.extend(h.blob.read_archive_segment(&segment).await.unwrap());
    }
    assert_eq!(records.len(), 3);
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
    for record in &records {
        assert_eq!(
            replay.replay_record(record.clone()).await.unwrap(),
            Replayed::Written
        );
    }
    let ids = [id, otlp_id];
    let mut original = Vec::new();
    for id in ids {
        let before = h.run(id).await.unwrap();
        assert_eq!(
            fresh
                .storage
                .get_run(&h.scope, id, None)
                .await
                .unwrap()
                .unwrap(),
            before
        );
        original.push(before);
    }
    let query = RunQuery::new(
        vec![h.project("replay").await.unwrap()],
        TimeRange {
            from: start.saturating_add_micros(-1),
            to: start.saturating_add_micros(1),
        },
    );
    let original_page = h.ch.storage.query_runs(&h.scope, &query).await.unwrap();
    assert_eq!(original_page.items.len(), 2);
    for multiplicity in 1..=2 {
        for record in &records {
            if record.envelope.protocol == ArchiveProtocol::LangsmithRun {
                continue;
            }
            assert_eq!(
                replay.replay_record(record.clone()).await.unwrap(),
                Replayed::Written
            );
            assert_eq!(
                h.ingest.replay_record(record.clone()).await.unwrap(),
                Replayed::Written
            );
        }
        for storage in [&fresh.storage, &h.ch.storage] {
            for before in &original {
                let mut after = storage
                    .get_run(&h.scope, before.summary.id, None)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    after.summary.event_count,
                    before.summary.event_count + multiplicity
                );
                after.summary.event_count = before.summary.event_count;
                assert_eq!(
                    &after, before,
                    "all customer fields and event/receive extrema remain identical"
                );
            }
            let mut page = storage.query_runs(&h.scope, &query).await.unwrap();
            for (after, before) in page.items.iter_mut().zip(&original_page.items) {
                assert_eq!(after.event_count, before.event_count + multiplicity);
                after.event_count = before.event_count;
                assert_eq!(after, before);
            }
        }
    }
    replay.shutdown().await;
    fresh.drop().await;
    h.drop().await;
}

/// A LangSmith batch received at `received_at`, in the archive of `h`.
async fn archived(h: &Harness, received_at: Timestamp, seq: u64, batch: &serde_json::Value) {
    let record = ArchiveRecord {
        envelope: ArchiveEnvelope {
            request_id: RequestId::new_v7(),
            received_at,
            workspace_id: h.scope.workspace_id(),
            protocol: ArchiveProtocol::LangsmithBatch,
            path: "/langsmith/runs/batch".to_owned(),
            content_type: Some("application/json".to_owned()),
            content_encoding: None,
            project_hint: None,
            seq_base: seq,
            seq_count: 1,
            mapping_rules: 4,
            rejected_feedback: Vec::new(),
            feedback_materialized: false,
            redacted_keys: Vec::new(),
            scrubbed_ops: Vec::new(),
            scrubbed: false,
        },
        body: Bytes::from(serde_json::to_vec(batch).unwrap()),
    };
    h.archive.append_urgent(record).await.unwrap();
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn replayed_deferrals_follow_receive_time_not_the_wall_clock() {
    let h = Harness::new().await;
    let projects = h.pg.meta.projects();
    let ordered = projects
        .create(&h.scope, orrery_meta::NewProject::named("ordered"))
        .await
        .unwrap()
        .id;
    // Received long before any deferral window of this replay's wall clock.
    let received = Timestamp::now().saturating_add_micros(-7_200_000_000);
    let start = received.saturating_add_micros(-1_000_000);
    let (early, orphan) = (RunId::new_v7(), RunId::new_v7());
    let patch = |run: RunId| {
        json!({"patch": [{"id": run, "trace_id": run,
            "dotted_order": dotted_order(None, start, run),
            "end_time": received, "outputs": {"answer": 42}}]})
    };
    archived(&h, received, 1, &patch(early)).await;
    let post = json!({"post": [{"id": early, "trace_id": early, "name": "late",
        "run_type": "chain", "start_time": start, "session_name": "ordered",
        "dotted_order": dotted_order(None, start, early)}]});
    archived(&h, received.saturating_add_micros(1_000_000), 2, &post).await;
    archived(
        &h,
        received.saturating_add_micros(2_000_000),
        3,
        &patch(orphan),
    )
    .await;

    let fresh = TestClickHouse::create().await;
    let replay = Ingest::start(
        IngestStores {
            storage: Arc::new(fresh.storage.clone()),
            meta: h.pg.meta.clone(),
            blob: h.blob.clone(),
            archive: Arc::clone(&h.archive),
        },
        IngestConfig {
            // A live queue would expire these at once.
            deferred_interval: Duration::from_millis(1),
            ..IngestConfig::default()
        },
    );
    let report = replay
        .replay_workspace(h.scope.workspace_id(), orrery_ingest::ReplayMode::InPlace)
        .await
        .unwrap();
    replay.shutdown().await;
    assert!(report.failed.is_empty(), "{report:?}");
    assert_eq!(report.written, 3, "{report:?}");
    let run = fresh.storage.get_run(&h.scope, early, None).await.unwrap();
    let run = run.unwrap();
    assert_eq!(run.summary.project_id, ordered);
    assert!(run.outputs.is_some());
    let default = h.project("default").await.unwrap();
    let run = fresh.storage.get_run(&h.scope, orphan, None).await.unwrap();
    assert_eq!(run.unwrap().summary.project_id, default);
    fresh.drop().await;
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn deferred_replay_uses_the_pending_matching_start_identity() {
    let h = Harness::new().await;
    let project =
        h.pg.meta
            .projects()
            .get_or_create(&h.scope, "placed")
            .await
            .unwrap()
            .id;
    let default =
        h.pg.meta
            .projects()
            .get_or_create(&h.scope, "default")
            .await
            .unwrap()
            .id;
    assert_ne!(project, default);
    let hour = 3_600_000_000;
    let received = Timestamp::from_micros(
        Timestamp::now().as_micros().div_euclid(hour) * hour - 2 * hour + 100_000_000,
    );
    let start_a = received.saturating_add_micros(-10_000_000);
    let start_b = start_a.saturating_add_micros(1_000_000);
    let run = RunId::new_v7();
    let patch = |named: bool| {
        let mut entry = json!({"id": run, "trace_id": run,
            "dotted_order": dotted_order(None, start_a, run),
            "end_time": received, "outputs": {"deferred": !named}});
        if named {
            entry["session_id"] = json!(project);
        }
        json!({"patch": [entry]})
    };
    // All three records share one receive hour, so the first waits until
    // the later-hour record. A and B have distinct physical aggregate keys.
    archived(&h, received, 1, &patch(false)).await;
    archived(
        &h,
        received.saturating_add_micros(1_000_000),
        2,
        &json!({"post": [{"id": run, "trace_id": run, "name": "create-B",
            "run_type": "chain", "start_time": start_b, "session_id": project,
            "dotted_order": dotted_order(None, start_b, run)}]}),
    )
    .await;
    archived(
        &h,
        received.saturating_add_micros(2_000_000),
        3,
        &patch(true),
    )
    .await;
    let later = received.saturating_add_micros(2 * hour);
    archived(
        &h,
        later,
        4,
        &json!({"post": [{"id": RunId::new_v7(),
        "name": "later-hour", "run_type": "chain", "start_time": later,
        "session_id": project}]}),
    )
    .await;
    let target = TestClickHouse::create().await;
    let replay = Ingest::start(
        IngestStores {
            storage: Arc::new(target.storage.clone()),
            meta: h.pg.meta.clone(),
            blob: h.blob.clone(),
            archive: Arc::clone(&h.archive),
        },
        IngestConfig::default(),
    );
    let report = replay
        .replay_workspace_into(
            h.scope.workspace_id(),
            orrery_ingest::ReplayMode::Fresh,
            true,
        )
        .await
        .unwrap();
    replay.shutdown().await;
    assert!(report.failed.is_empty(), "{report:?}");
    assert!(report.skipped.is_empty(), "{report:?}");
    assert_eq!(report.records, 4);
    assert_eq!(report.written, 4);
    let rows: Vec<serde_json::Value> = target
        .run_event_rows()
        .await
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 4);
    let record = |seq: u64| {
        rows.iter()
            .find(|row| {
                row["seq"]
                    .as_u64()
                    .or_else(|| row["seq"].as_str()?.parse().ok())
                    == Some(seq)
            })
            .unwrap()
    };
    let deferred = record(1);
    let create = record(2);
    let explicit = record(3);
    assert_eq!(explicit["project_id"], project.to_string());
    assert_eq!(
        deferred["project_id"],
        project.to_string(),
        "deferred update must join P at start A"
    );
    assert_eq!(deferred["run_id"], run.to_string());
    assert_eq!(deferred["trace_id"], run.to_string());
    assert_eq!(deferred["start_time"], explicit["start_time"]);
    assert_ne!(deferred["start_time"], create["start_time"]);
    target.drop().await;
    h.drop().await;
}

/// A historical, non-materialized multipart feedback record.
async fn archived_inline_feedback(
    h: &Harness,
    received_at: Timestamp,
    seq: u64,
    id: orrery_core::ids::FeedbackId,
    run: RunId,
) {
    let body = orrery_ingest::testing::Multipart::new().json(
        &format!("feedback.{id}"),
        &json!({"run_id":run,"key":"quality","score":0.5}),
    );
    let content_type = body.content_type();
    h.archive
        .append_urgent(ArchiveRecord {
            envelope: ArchiveEnvelope {
                request_id: RequestId::new_v7(),
                received_at,
                workspace_id: h.scope.workspace_id(),
                protocol: ArchiveProtocol::LangsmithMultipart,
                path: "/langsmith/runs/multipart".to_owned(),
                content_type: Some(content_type),
                content_encoding: None,
                project_hint: None,
                seq_base: seq,
                seq_count: 1,
                mapping_rules: 3,
                rejected_feedback: Vec::new(),
                feedback_materialized: false,
                redacted_keys: Vec::new(),
                scrubbed_ops: Vec::new(),
                scrubbed: false,
            },
            body: Bytes::from(body.finish()),
        })
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn inline_replayed_feedback_prefers_the_stored_create_over_an_update_hint() {
    let h = Harness::new().await;
    let project =
        h.pg.meta
            .projects()
            .get_or_create(&h.scope, "inline")
            .await
            .unwrap()
            .id;
    let received = Timestamp::now();
    let start_a = received.saturating_add_micros(-10_000_000);
    let start_b = start_a.saturating_add_micros(1_000_000);
    let run = RunId::new_v7();
    archived(
        &h,
        received,
        1,
        &json!({"post": [{"id":run,"trace_id":run,
        "name":"create-B","run_type":"chain","start_time":start_b,"session_id":project,
        "dotted_order":dotted_order(None,start_b,run)}]}),
    )
    .await;
    archived(
        &h,
        received.saturating_add_micros(1_000_000),
        2,
        &json!({"patch":[{"id":run,"trace_id":run,"session_id":project,
            "dotted_order":dotted_order(None,start_a,run),"end_time":received}]}),
    )
    .await;
    let feedback = orrery_core::ids::FeedbackId::new_v7();
    archived_inline_feedback(
        &h,
        received.saturating_add_micros(2_000_000),
        3,
        feedback,
        run,
    )
    .await;
    let target = TestClickHouse::create().await;
    let replay = Ingest::start(
        IngestStores {
            storage: Arc::new(target.storage.clone()),
            meta: h.pg.meta.clone(),
            blob: h.blob.clone(),
            archive: Arc::clone(&h.archive),
        },
        IngestConfig::default(),
    );
    let report = replay
        .replay_workspace_into(
            h.scope.workspace_id(),
            orrery_ingest::ReplayMode::Fresh,
            true,
        )
        .await
        .unwrap();
    replay.shutdown().await;
    assert!(report.failed.is_empty(), "{report:?}");
    assert!(report.skipped.is_empty(), "{report:?}");
    assert_eq!(report.records, 3);
    assert_eq!(report.written, 3);
    let row = target
        .storage
        .get_feedback(&h.scope, feedback)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.id, feedback);
    assert_eq!(row.run_id, Some(run));
    assert_eq!(row.key, "quality");
    assert_eq!(row.score, Some(orrery_core::feedback::Score::Number(0.5)));
    assert_eq!(row.project_id, Some(project));
    assert_eq!(
        row.run_start_time,
        Some(start_b),
        "a stored start wins over an update-only identity"
    );
    assert_ne!(row.run_start_time, Some(start_a));
    let identities = target
        .storage
        .ingest_identities(&h.scope, &[run])
        .await
        .unwrap();
    assert_eq!(
        identities.len(),
        2,
        "both conflicting starts must be present"
    );
    let a = identities
        .iter()
        .find(|entry| entry.identity.start_time == start_a)
        .unwrap();
    let b = identities
        .iter()
        .find(|entry| entry.identity.start_time == start_b)
        .unwrap();
    assert!(!a.has_start);
    assert!(b.has_start);
    assert!(a.last_received_at > b.last_received_at);
    assert!(
        identities
            .iter()
            .all(|entry| entry.identity.project_id == project
                && entry.identity.run_id == run
                && entry.identity.trace_id.as_uuid() == run.as_uuid())
    );
    target.drop().await;
    h.drop().await;
}
