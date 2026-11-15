//! The two replay modes (`docs/contracts/data-model.md` section 8.4, ADR
//! 0034), against real ClickHouse and Postgres: in place a record removes
//! exactly its recorded keys and writes the same rows; into fresh tables
//! it also removes the current set; a replay never restores a redacted
//! value; and a fresh replay never touches a blob the live tables point to.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::too_many_lines
)]

mod common;

use std::sync::Arc;

use orrery_core::ids::RunId;
use orrery_core::redaction::RedactionPolicy;
use orrery_core::time::Timestamp;
use orrery_ingest::otlp::OtlpFormat;
use orrery_ingest::testing::otlp::{attributes, encode, request, run_id, span, span_id, trace_id};
use orrery_ingest::{Ingest, IngestConfig, IngestStores, OtlpRequest, OtlpTransport, ReplayMode};
use orrery_storage::Storage as _;
use orrery_storage::testing::TestClickHouse;
use serde_json::{Value, json};

use crate::common::{Harness, chunked};

const EMAIL: &str = "canary.person@example.invalid";

async fn send_span(h: &Harness, pairs: &[(&str, Value)]) -> RunId {
    let (t, s) = (trace_id(), span_id());
    let at = Timestamp::now().saturating_add_micros(-1_000_000);
    let body = encode(&request(
        vec![],
        vec![span(t, s, None, "span", at, Some(at), attributes(pairs))],
    ));
    let otlp = OtlpRequest {
        info: h.info(
            "/v1/traces",
            Some(OtlpFormat::Protobuf.content_type()),
            None,
        ),
        transport: OtlpTransport::Http(OtlpFormat::Protobuf),
        project: None,
    };
    assert_eq!(
        h.ingest.otlp(otlp, chunked(&body)).await.unwrap().rejected,
        0
    );
    run_id(t, s)
}

async fn attrs_in(storage: &orrery_storage::ClickHouseStorage, h: &Harness, run: RunId) -> Value {
    let detail = storage
        .get_run(&h.scope, run, None)
        .await
        .unwrap()
        .expect("the run is stored");
    serde_json::from_str(detail.attributes.as_deref().unwrap()).unwrap()
}

async fn fresh_ingest(h: &Harness, fresh: &TestClickHouse) -> Ingest {
    let ingest = Ingest::start(
        IngestStores {
            storage: Arc::new(fresh.storage.clone()),
            meta: h.pg.meta.clone(),
            blob: h.blob.clone(),
            archive: Arc::clone(&h.archive),
        },
        IngestConfig::default(),
    );
    ingest.reload_prices().await.unwrap();
    ingest
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn in_place_replay_rewrites_the_same_rows() {
    let h = Harness::new().await;
    let run = send_span(
        &h,
        &[("user.email", json!(EMAIL)), ("gen_ai.system", json!("x"))],
    )
    .await;
    let before = h.run(run).await.unwrap();
    // The policy changing does not change what an in-place replay removes.
    h.pg.meta
        .redaction_policies()
        .set(
            &h.scope,
            &RedactionPolicy::new(
                vec!["user.email".to_owned()],
                vec!["gen_ai.operation.name".to_owned()],
            )
            .unwrap(),
            "test",
        )
        .await
        .unwrap();
    let report = h
        .ingest
        .replay_workspace(h.scope.workspace_id(), ReplayMode::InPlace)
        .await
        .unwrap();
    assert_eq!(report.written, 1, "{report:?}");
    let after = h.run(run).await.unwrap();
    assert_eq!(after.attributes, before.attributes);
    assert_eq!(after.summary.name, before.summary.name);
    assert_eq!(h.ch.tables_containing(EMAIL).await, Vec::<String>::new());
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn fresh_replay_removes_the_current_set_and_restores_nothing() {
    let h = Harness::new().await;
    let run = send_span(
        &h,
        &[
            ("user.email", json!(EMAIL)),
            ("user.id", json!("subject-1")),
            ("gen_ai.system", json!("x")),
        ],
    )
    .await;
    assert_eq!(
        attrs_in(&h.ch.storage, &h, run).await["span"]["user.id"],
        "subject-1"
    );

    // After the record, the workspace starts keeping the email and
    // removing user.id.
    h.pg.meta
        .redaction_policies()
        .set(
            &h.scope,
            &RedactionPolicy::new(vec!["user.email".to_owned()], vec!["user.id".to_owned()])
                .unwrap(),
            "test",
        )
        .await
        .unwrap();

    let fresh = TestClickHouse::create().await;
    let replay = fresh_ingest(&h, &fresh).await;
    let report = replay
        .replay_workspace(h.scope.workspace_id(), ReplayMode::Fresh)
        .await
        .unwrap();
    assert_eq!(report.written, 1, "{report:?}");
    let raw = attrs_in(&fresh.storage, &h, run).await;
    // The recorded key stays removed, the current one is removed as well,
    // and the policy that keeps the email restores nothing.
    assert!(raw["span"].get("user.email").is_none(), "{raw}");
    assert!(raw["span"].get("user.id").is_none(), "{raw}");
    let listed = raw["redacted"]["span"].clone();
    assert_eq!(listed, json!(["user.email", "user.id"]), "{raw}");
    // In place, the same record still removes only what it recorded.
    let original = attrs_in(&h.ch.storage, &h, run).await;
    assert_eq!(original["span"]["user.id"], "subject-1", "{original}");
    assert_eq!(fresh.tables_containing(EMAIL).await, Vec::<String>::new());
    replay.shutdown().await;
    fresh.drop().await;
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn records_from_before_redaction_stay_unchanged_in_place() {
    let h = Harness::new().await;
    let run = send_span(&h, &[("user.email", json!(EMAIL))]).await;
    // A pre-feature record: rules 5, no redacted_keys.
    let mut segments = h
        .blob
        .list_archive_segments(h.scope.workspace_id())
        .await
        .unwrap();
    let mut record = h
        .blob
        .read_archive_segment(&segments.remove(0))
        .await
        .unwrap()
        .remove(0);
    record.envelope.mapping_rules = 5;
    record.envelope.redacted_keys.clear();
    h.ingest.replay_record(record.clone()).await.unwrap();
    let raw = attrs_in(&h.ch.storage, &h, run).await;
    assert_eq!(raw["span"]["user.email"], EMAIL, "{raw}");

    // Into fresh tables the same record loses the current set too, and
    // its body keeps the bytes as received.
    let fresh = TestClickHouse::create().await;
    let replay = fresh_ingest(&h, &fresh).await;
    let body = record.body.clone();
    let report = replay
        .replay_workspace(h.scope.workspace_id(), ReplayMode::Fresh)
        .await
        .unwrap();
    assert_eq!(report.written, 1, "{report:?}");
    let mut key_body = h
        .blob
        .list_archive_segments(h.scope.workspace_id())
        .await
        .unwrap();
    let archived = h
        .blob
        .read_archive_segment(&key_body.remove(0))
        .await
        .unwrap()
        .remove(0);
    assert_eq!(archived.body, body);
    let raw = attrs_in(&fresh.storage, &h, run).await;
    assert!(raw["span"].get("user.email").is_none(), "{raw}");
    replay.shutdown().await;
    fresh.drop().await;
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_fresh_replay_writes_payloads_beside_the_live_ones() {
    let h = Harness::new().await;
    let large = "x".repeat(70 * 1024);
    let run = send_span(
        &h,
        &[
            ("input.value", json!(large)),
            ("input.mime_type", json!("text/plain")),
            ("user.email", json!(EMAIL)),
        ],
    )
    .await;
    let live = h.run(run).await.unwrap();
    let live_inputs = live.inputs.clone().expect("inputs");
    let pointer = live_inputs
        .pointer
        .clone()
        .expect("the inputs are offloaded");
    let live_text = h.blob.fetch_payload(&h.scope, &pointer).await.unwrap();

    let fresh = TestClickHouse::create().await;
    let replay = fresh_ingest(&h, &fresh).await;
    replay
        .replay_workspace(h.scope.workspace_id(), ReplayMode::Fresh)
        .await
        .unwrap();
    let replayed = fresh
        .storage
        .get_run(&h.scope, run, None)
        .await
        .unwrap()
        .unwrap();
    let pointer2 = replayed
        .inputs
        .as_ref()
        .and_then(|p| p.pointer.clone())
        .expect("the replayed inputs are offloaded");
    assert!(pointer2.key().starts_with("replays/"), "{}", pointer2.key());
    assert_ne!(pointer2.key(), pointer.key());
    // The live pointer still reads the same bytes, and the replay's works.
    let live_after = h.blob.fetch_payload(&h.scope, &pointer).await.unwrap();
    assert_eq!(live_after, live_text);
    assert_eq!(
        h.blob.fetch_payload(&h.scope, &pointer2).await.unwrap(),
        live_text
    );
    replay.shutdown().await;
    fresh.drop().await;
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_corrupt_segment_is_counted_and_the_others_replay() {
    let h = Harness::new().await;
    let first = send_span(&h, &[("gen_ai.system", json!("x"))]).await;
    let second = send_span(&h, &[("gen_ai.system", json!("y"))]).await;
    let mut segments = h
        .blob
        .list_archive_segments(h.scope.workspace_id())
        .await
        .unwrap();
    assert_eq!(segments.len(), 2, "{segments:?}");
    segments.sort();
    // The first span's segment, one bit flipped in its middle.
    let corrupt = h.dir.path().join(&segments[0]);
    let mut bytes = std::fs::read(&corrupt).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle] ^= 0x01;
    std::fs::write(&corrupt, bytes).unwrap();
    let report = h
        .ingest
        .replay_workspace(h.scope.workspace_id(), ReplayMode::InPlace)
        .await
        .unwrap();
    assert_eq!(report.segments, 2, "{report:?}");
    assert_eq!(
        report.failed.get(orrery_ingest::CORRUPT_SEGMENT),
        Some(&1),
        "{report:?}"
    );
    assert_eq!(report.written, 1, "{report:?}");
    assert!(h.run(first).await.is_some());
    assert!(h.run(second).await.is_some());
    h.drop().await;
}
