//! Identity attribute redaction (`docs/contracts/data-model.md` section
//! 4.4, ADR 0034), against real ClickHouse and Postgres and a file blob
//! store: a canary email sent on every attribute map appears in no
//! ClickHouse column and no payload blob, is listed by key, and stays in
//! the archive; a policy adjusts the set; replay removes what the envelope
//! recorded.

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]
#![allow(clippy::too_many_lines)]

mod common;

use std::{path::Path, sync::Arc};

use bytes::Bytes;
use orrery_core::redaction::RedactionPolicy;
use orrery_core::time::Timestamp;
use orrery_ingest::otlp::OtlpFormat;
use orrery_ingest::otlp::proto::{
    Event, ExportTraceServiceRequest, InstrumentationScope, KeyValue, Link, Resource,
    ResourceSpans, ScopeSpans,
};
use orrery_ingest::testing::otlp::{attributes, encode, span, span_id, trace, trace_id};
use orrery_ingest::{Ingest, IngestConfig, IngestError, IngestStores, OtlpRequest, OtlpTransport};
use orrery_storage::Storage as _;
use orrery_storage::testing::TestClickHouse;
use serde_json::{Value, json};

use crate::common::{Harness, chunked};

const CANARY: &str = "canary.person@example.invalid";

fn identity() -> Vec<KeyValue> {
    attributes(&[
        ("user.email", json!(CANARY)),
        ("user.account_id", json!("acct-1")),
        ("user.id", json!("subject-1")),
        ("gen_ai.system", json!("anthropic")),
    ])
}

/// One span with the canary on every attribute map.
fn request_with_canary(t: [u8; 16], s: [u8; 8]) -> ExportTraceServiceRequest {
    let at = Timestamp::now().saturating_add_micros(-1_000_000);
    let mut traced = span(t, s, None, "canary", at, Some(at), identity());
    traced.events = vec![Event {
        name: Bytes::from_static(b"note"),
        time_unix_nano: u64::try_from(at.as_micros()).unwrap() * 1_000,
        attributes: identity(),
        ..Event::default()
    }];
    traced.links = vec![Link {
        trace_id: Bytes::copy_from_slice(&trace_id()),
        span_id: Bytes::copy_from_slice(&span_id()),
        attributes: identity(),
        ..Link::default()
    }];
    ExportTraceServiceRequest {
        resource_spans: vec![ResourceSpans {
            resource: Some(Resource {
                attributes: identity(),
                dropped_attributes_count: 0,
            }),
            scope_spans: vec![ScopeSpans {
                scope: Some(InstrumentationScope {
                    attributes: identity(),
                    ..InstrumentationScope::default()
                }),
                spans: vec![traced],
            }],
        }],
    }
}

async fn send(h: &Harness, request: &ExportTraceServiceRequest) -> Result<(), IngestError> {
    let otlp = OtlpRequest {
        info: h.info(
            "/v1/traces",
            Some(OtlpFormat::Protobuf.content_type()),
            None,
        ),
        transport: OtlpTransport::Http(OtlpFormat::Protobuf),
        project: None,
    };
    let body = encode(request);
    let outcome = h.ingest.otlp(otlp, chunked(&body)).await?;
    assert_eq!(outcome.rejected, 0, "{outcome:?}");
    Ok(())
}

/// Every blob of the store except the archive, decompressed when it is
/// zstd.
fn non_archive_blobs(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in std::fs::read_dir(next).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
                continue;
            }
            let name = path.to_string_lossy().into_owned();
            if name.contains("/archive/") {
                continue;
            }
            let bytes = std::fs::read(&path).unwrap();
            let decoded = zstd::decode_all(bytes.as_slice()).unwrap_or(bytes);
            found.push((name, decoded));
        }
    }
    found
}

async fn archived(h: &Harness) -> Vec<orrery_blob::ArchiveRecord> {
    let mut records = Vec::new();
    for key in h
        .blob
        .list_archive_segments(h.scope.workspace_id())
        .await
        .unwrap()
    {
        records.extend(h.blob.read_archive_segment(&key).await.unwrap());
    }
    records
}

async fn run_attributes(h: &Harness, run: orrery_core::ids::RunId) -> Value {
    let detail = h.run(run).await.expect("the run is stored");
    serde_json::from_str(detail.attributes.as_deref().expect("attributes")).unwrap()
}

/// Observe one envelope against empty trace tables, using the same real
/// metadata and blobs. Replay preserves event time and seq, so competing
/// redaction variants must not share a live row with the same version.
async fn replayed_attributes(
    h: &Harness,
    record: orrery_blob::ArchiveRecord,
    run: orrery_core::ids::RunId,
) -> Value {
    let target = TestClickHouse::create().await;
    let ingest = Ingest::start(
        IngestStores {
            storage: Arc::new(target.storage.clone()),
            meta: h.pg.meta.clone(),
            blob: h.blob.clone(),
            archive: Arc::clone(&h.archive),
        },
        IngestConfig::default(),
    );
    ingest.replay_record(record).await.unwrap();
    let detail = target
        .storage
        .get_run(&h.scope, run, None)
        .await
        .unwrap()
        .expect("the replayed run is stored");
    let attributes =
        serde_json::from_str(detail.attributes.as_deref().expect("attributes")).unwrap();
    ingest.shutdown().await;
    target.drop().await;
    attributes
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_canary_is_stored_nowhere_but_the_archive() {
    let h = Harness::new().await;
    let (t, s) = (trace_id(), span_id());
    let request = request_with_canary(t, s);
    send(&h, &request).await.unwrap();

    let run = orrery_ingest::testing::otlp::run_id(t, s);
    let raw = run_attributes(&h, run).await;
    assert!(!raw.to_string().contains(CANARY), "{raw}");
    assert_eq!(
        raw["redacted"],
        json!({
            "span": ["user.account_id", "user.email"],
            "resource": ["user.account_id", "user.email"],
            "scope": ["user.account_id", "user.email"],
            "events": ["user.account_id", "user.email"],
            "links": ["user.account_id", "user.email"],
        })
    );
    // Pseudonymous identifiers stay.
    assert_eq!(raw["span"]["user.id"], "subject-1");
    assert_eq!(raw["resource"]["user.id"], "subject-1");

    let tables = h.ch.tables_containing(CANARY).await;
    assert_eq!(tables, Vec::<String>::new());
    // The scan does find a value that is stored (it reads the states of
    // aggregates too).
    let tables = h.ch.tables_containing("subject-1").await;
    assert!(tables.iter().any(|t| t == "run_events"), "{tables:?}");

    for (name, bytes) in non_archive_blobs(h.dir.path()) {
        assert!(
            memchr::memmem::find(&bytes, CANARY.as_bytes()).is_none(),
            "{name}"
        );
    }

    // The archive holds the request as received, and lists the keys.
    let records = archived(&h).await;
    assert_eq!(records.len(), 1);
    assert_eq!(
        records[0].envelope.redacted_keys,
        ["user.account_id", "user.email"]
    );
    assert!(memchr::memmem::find(&records[0].body, CANARY.as_bytes()).is_some());
    // The trace stays readable, and its redacted link does not leak.
    let detail = h.run(run).await.unwrap();
    let links = detail.links.as_deref().unwrap_or_default();
    assert!(!links.contains(CANARY), "{links}");
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn replay_removes_exactly_what_the_envelope_lists() {
    let h = Harness::new().await;
    let (t, s) = (trace_id(), span_id());
    send(&h, &request_with_canary(t, s)).await.unwrap();
    let run = orrery_ingest::testing::otlp::run_id(t, s);
    let before = run_attributes(&h, run).await;

    let record = archived(&h).await.remove(0);
    let mut other = record.clone();
    other.envelope.redacted_keys = vec!["user.id".to_owned()];
    // The envelope, not the policy, decides what a replay removes.
    h.pg.meta
        .redaction_policies()
        .set(
            &h.scope,
            &RedactionPolicy::new(vec!["user.email".to_owned()], Vec::new()).unwrap(),
            "test",
        )
        .await
        .unwrap();
    h.ingest.replay_record(record.clone()).await.unwrap();
    assert_eq!(run_attributes(&h, run).await, before);
    // A fresh target also proves that the current policy is ignored; an
    // existing row at the archived version cannot hide a wrong replay.
    assert_eq!(replayed_attributes(&h, record, run).await, before);
    let replayed = replayed_attributes(&h, other, run).await;
    assert_eq!(replayed["redacted"]["span"], json!(["user.id"]));
    assert_eq!(replayed["span"]["user.email"], CANARY);
    assert_eq!(replayed["span"]["user.account_id"], "acct-1");
    assert!(replayed["span"].get("user.id").is_none());
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_policy_keeps_and_drops_keys_and_applies_to_new_requests() {
    let h = Harness::new().await;
    let (t, s) = (trace_id(), span_id());
    send(&h, &request_with_canary(t, s)).await.unwrap();
    let run = orrery_ingest::testing::otlp::run_id(t, s);
    assert!(
        run_attributes(&h, run).await["span"]
            .get("user.email")
            .is_none()
    );

    // keep_keys restores the attribute for requests after the change,
    // drop_keys removes another, and session.id then leaves the thread
    // unset. A notice (forget) stands in for the 10 s lifetime.
    h.pg.meta
        .redaction_policies()
        .set(
            &h.scope,
            &RedactionPolicy::new(
                vec!["user.email".to_owned()],
                vec!["user.id".to_owned(), "session.id".to_owned()],
            )
            .unwrap(),
            "test",
        )
        .await
        .unwrap();
    h.ingest.forget_redaction_policy(h.scope.workspace_id());

    let (t2, s2) = (trace_id(), span_id());
    let at = Timestamp::now().saturating_add_micros(-1_000_000);
    let request = ExportTraceServiceRequest {
        resource_spans: vec![ResourceSpans {
            resource: None,
            scope_spans: vec![ScopeSpans {
                scope: None,
                spans: vec![span(
                    t2,
                    s2,
                    None,
                    "second",
                    at,
                    Some(at),
                    attributes(&[
                        ("user.email", json!(CANARY)),
                        ("user.id", json!("subject-2")),
                        ("session.id", json!("thread-1")),
                    ]),
                )],
            }],
        }],
    };
    send(&h, &request).await.unwrap();
    let second = orrery_ingest::testing::otlp::run_id(t2, s2);
    let raw = run_attributes(&h, second).await;
    assert_eq!(raw["span"]["user.email"], CANARY, "{raw}");
    assert!(raw["span"].get("user.id").is_none(), "{raw}");
    assert_eq!(raw["redacted"]["span"], json!(["session.id", "user.id"]));
    let detail = h.run(second).await.unwrap();
    assert_eq!(detail.summary.thread_id, None);
    // The first request is untouched by the policy change.
    assert!(
        run_attributes(&h, run).await["span"]
            .get("user.email")
            .is_none()
    );
    let _ = trace(t);
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn when_postgres_is_down_ingest_removes_at_least_as_much() {
    let h = Harness::new().await;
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
    // A request while the store answers reads the policy, keeping
    // user.email.
    let (t, s) = (trace_id(), span_id());
    send(&h, &request_with_canary(t, s)).await.unwrap();
    let run = orrery_ingest::testing::otlp::run_id(t, s);
    assert_eq!(run_attributes(&h, run).await["span"]["user.email"], CANARY);

    // With the store gone, the last policy applies without its keep_keys.
    h.pg.meta.pool().close().await;
    h.ingest.forget_redaction_policy(h.scope.workspace_id());
    let (t2, s2) = (trace_id(), span_id());
    send(&h, &request_with_canary(t2, s2)).await.unwrap();
    let second = orrery_ingest::testing::otlp::run_id(t2, s2);
    let raw = run_attributes(&h, second).await;
    assert!(raw["span"].get("user.email").is_none(), "{raw}");
    assert!(raw["span"].get("user.id").is_none(), "{raw}");

    // A workspace whose policy was never read answers 503, before anything
    // is archived.
    let before = archived(&h).await.len();
    let other = h.pg.meta.pool().clone();
    assert!(other.is_closed());
    let stranger = orrery_core::ids::WorkspaceScope::new(orrery_core::ids::WorkspaceId::new_v7());
    let info = orrery_ingest::RequestInfo {
        scope: stranger,
        job_trace: None,
        path: "/v1/traces",
        content_type: Some(OtlpFormat::Protobuf.content_type()),
        content_encoding: None,
        content_length: None,
    };
    let body = encode(&request_with_canary(trace_id(), span_id()));
    let refused = h
        .ingest
        .otlp(
            OtlpRequest {
                info,
                transport: OtlpTransport::Http(OtlpFormat::Protobuf),
                project: None,
            },
            chunked(&body),
        )
        .await;
    assert!(
        matches!(refused, Err(IngestError::Unavailable(_))),
        "{refused:?}"
    );
    assert_eq!(archived(&h).await.len(), before);
    // The store is gone: only the blob and ClickHouse sides shut down.
    h.ingest.shutdown().await;
    h.archive.shutdown().await;
    h.ch.drop().await;
}
