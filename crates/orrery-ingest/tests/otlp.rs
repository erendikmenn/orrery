//! OTLP ingest against real ClickHouse and Postgres and a file blob store
//! (`docs/architecture.md` section 5.2, `docs/contracts/data-model.md`
//! sections 3 and 4).

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]
// Each test is one scenario from request to stored state.
#![allow(clippy::too_many_lines)]

mod common;

use orrery_blob::ArchiveProtocol;
use orrery_core::ids::ProjectId;
use orrery_core::run::RunStatus;
use orrery_core::time::Timestamp;
use orrery_ingest::otlp::OtlpFormat;
use orrery_ingest::testing::otlp::{
    attributes, encode, grpc_frame, request, run_id, span, span_id, trace, trace_id,
};
use orrery_ingest::testing::{gzip, zstd};
use orrery_ingest::{IngestError, OtlpRequest, OtlpTransport, RejectReason};
use orrery_storage::Storage as _;
use serde_json::{Value, json};

use crate::common::{Harness, chunked, json};

fn now_minus(seconds: i64) -> Timestamp {
    Timestamp::now().saturating_add_micros(-seconds * 1_000_000)
}

impl Harness {
    fn otlp<'a>(
        &self,
        path: &'a str,
        transport: OtlpTransport,
        encoding: Option<&'a str>,
        project: Option<&'a str>,
    ) -> OtlpRequest<'a> {
        let content_type = match transport {
            OtlpTransport::Http(format) => Some(format.content_type()),
            OtlpTransport::Grpc => Some("application/grpc"),
        };
        OtlpRequest {
            info: self.info(path, content_type, encoding),
            transport,
            project: project.map(str::as_bytes),
        }
    }
}

const PROTOBUF: OtlpTransport = OtlpTransport::Http(OtlpFormat::Protobuf);
const JSON: OtlpTransport = OtlpTransport::Http(OtlpFormat::Json);

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn protobuf_spans_are_stored_as_runs_with_offload_and_archive() {
    let h = Harness::new().await;
    let (trace_bytes, root, child) = (trace_id(), span_id(), span_id());
    let (start, end) = (now_minus(10), now_minus(1));
    let big = "lorem ipsum ".repeat(8_000);
    let messages =
        json!([{"role": "user", "parts": [{"type": "text", "content": big}]}]).to_string();
    let request = request(
        attributes(&[("service.name", json!("svc"))]),
        vec![
            span(
                trace_bytes,
                root,
                None,
                "invoke_agent helper",
                start,
                Some(end),
                attributes(&[
                    ("gen_ai.operation.name", json!("invoke_agent")),
                    ("gen_ai.conversation.id", json!("conv-1")),
                ]),
            ),
            span(
                trace_bytes,
                child,
                Some(root),
                "chat m",
                now_minus(9),
                Some(now_minus(2)),
                attributes(&[
                    ("gen_ai.operation.name", json!("chat")),
                    ("gen_ai.request.model", json!("m-1")),
                    ("gen_ai.provider.name", json!("openrouter")),
                    ("gen_ai.usage.input_tokens", json!(12)),
                    ("gen_ai.usage.output_tokens", json!(3)),
                    ("gen_ai.input.messages", json!(messages)),
                    (
                        "gen_ai.output.messages",
                        json!(r#"[{"role":"assistant","parts":[{"type":"text","content":"ok"}]}]"#),
                    ),
                ]),
            ),
        ],
    );
    let body = encode(&request);
    let outcome = h
        .ingest
        .otlp(h.otlp("/v1/traces", PROTOBUF, None, None), chunked(&body))
        .await
        .unwrap();
    assert_eq!(
        (outcome.accepted, outcome.rejected, outcome.message),
        (2, 0, None)
    );

    let default = h.project("default").await.unwrap();
    let root_run = h.run(run_id(trace_bytes, root)).await.unwrap();
    assert_eq!(root_run.summary.trace_id, trace(trace_bytes));
    assert_eq!(root_run.summary.project_id, default);
    assert_eq!(
        root_run.summary.name.as_deref(),
        Some("invoke_agent helper")
    );
    assert_eq!(
        root_run.summary.run_type.as_ref().unwrap().as_str(),
        "chain"
    );
    assert_eq!(root_run.summary.thread_id.as_deref(), Some("conv-1"));
    assert_eq!(root_run.summary.status, RunStatus::Success);
    assert_eq!(root_run.summary.parent_run_id, None);
    assert!(!root_run.has_start);

    let llm = h.run(run_id(trace_bytes, child)).await.unwrap();
    assert_eq!(llm.summary.parent_run_id, Some(run_id(trace_bytes, root)));
    assert_eq!(llm.summary.run_type.as_ref().unwrap().as_str(), "llm");
    assert_eq!(llm.summary.model.as_deref(), Some("m-1"));
    assert_eq!(llm.summary.provider.as_deref(), Some("openrouter"));
    assert_eq!(
        (
            llm.summary.tokens.prompt_tokens,
            llm.summary.tokens.completion_tokens,
            llm.summary.tokens.total_tokens
        ),
        (Some(12), Some(3), Some(15))
    );
    // The large inputs went to the blob store; outputs are inline.
    let inputs = llm.inputs.as_ref().unwrap();
    let pointer = inputs.pointer.clone().expect("offloaded inputs");
    let full = h.blob.fetch_payload(&h.scope, &pointer).await.unwrap();
    assert_eq!(json(&full)["messages"][0]["parts"][0]["content"], big);
    assert_eq!(
        json(&llm.outputs.as_ref().unwrap().text)["messages"][0]["role"],
        "assistant"
    );
    let raw = json(llm.attributes.as_ref().unwrap());
    assert_eq!(raw["resource"]["service.name"], "svc");
    assert_eq!(raw["scope"]["name"], "orrery-test");
    assert_eq!(raw["truncated"], json!({"span": ["gen_ai.input.messages"]}));
    let extra = json(&llm.extra.as_ref().unwrap().text);
    assert_eq!(extra["metadata"]["ls_model_name"], "m-1");

    // The trace loads as a tree, and the raw request is archived as sent.
    let tree =
        h.ch.storage
            .get_trace(&h.scope, trace(trace_bytes))
            .await
            .unwrap()
            .unwrap();
    assert_eq!(tree.runs.len(), 2);
    let segments = h
        .blob
        .list_archive_segments(h.scope.workspace_id())
        .await
        .unwrap();
    let records = h.blob.read_archive_segment(&segments[0]).await.unwrap();
    assert_eq!(records.len(), 1);
    let envelope = &records[0].envelope;
    assert_eq!(envelope.protocol, ArchiveProtocol::OtlpHttpProtobuf);
    assert_eq!(envelope.path, "/v1/traces");
    assert_eq!(envelope.seq_count, 2);
    assert_eq!(envelope.mapping_rules, orrery_ingest::otlp::MAPPING_RULES);
    assert_eq!(envelope.project_hint, None);
    assert_eq!(&records[0].body[..], &body[..]);
    h.drop().await;
}

/// A double has no lexeme: protobuf and JSON store the same bytes, however the
/// JSON spelled it. A change of this text is a mapping change.
#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn doubles_store_their_shortest_text_on_both_transports() {
    let h = Harness::new().await;
    let trace = trace_id();
    let hex = |bytes: &[u8]| {
        bytes.iter().fold(String::new(), |mut text, b| {
            use std::fmt::Write as _;
            let _ = write!(text, "{b:02x}");
            text
        })
    };
    // The attribute, its double, the text a JSON exporter may send, what is
    // stored.
    let doubles: [(&str, f64, &str, &str); 7] = [
        ("a", 1e-6, "1e-06", "1e-6"),
        ("b", 1000.0, "1E+003", "1000.0"),
        ("c", 1e15, "1000000000000000", "1000000000000000.0"),
        ("d", 1e16, "1e16", "1e+16"),
        ("e", -0.0, "-0.0", "-0.0"),
        ("f", 1e-6, r#""1e-06""#, "1e-6"),
        ("g", 0.1, "0.1000000000000000055", "0.1"),
    ];
    let stored = doubles
        .iter()
        .map(|(key, _, _, text)| format!(r#""{key}":{text}"#))
        .collect::<Vec<_>>()
        .join(",");

    let binary = span_id();
    let pairs: Vec<(&str, Value)> = doubles
        .iter()
        .map(|(key, double, _, _)| (*key, json!(double)))
        .collect();
    let spans = vec![span(
        trace,
        binary,
        None,
        "binary",
        now_minus(5),
        None,
        attributes(&pairs),
    )];
    let request = request(vec![], spans);
    h.ingest
        .otlp(
            h.otlp("/v1/traces", PROTOBUF, None, Some("doubles")),
            chunked(&encode(&request)),
        )
        .await
        .unwrap();

    let text = span_id();
    let wire = doubles
        .iter()
        .map(|(key, _, wire, _)| format!(r#"{{"key":"{key}","value":{{"doubleValue":{wire}}}}}"#))
        .collect::<Vec<_>>()
        .join(",");
    let refused = span_id();
    let infinite = span_id();
    let body = format!(
        r#"{{"resourceSpans":[{{"scopeSpans":[{{"spans":[
        {{"traceId":"{trace_hex}","spanId":"{text_id}","name":"text","startTimeUnixNano":"{start}","attributes":[{wire}]}},
        {{"traceId":"{trace_hex}","spanId":"{refused_id}","name":"refused","startTimeUnixNano":"{start}","attributes":[{{"key":"x","value":{{"doubleValue":1e400}}}}]}},
        {{"traceId":"{trace_hex}","spanId":"{infinite_id}","name":"infinite","startTimeUnixNano":"{start}","attributes":[{{"key":"x","value":{{"doubleValue":"1e400"}}}}]}}
        ]}}]}}]}}"#,
        trace_hex = hex(&trace),
        text_id = hex(&text),
        refused_id = hex(&refused),
        infinite_id = hex(&infinite),
        start = now_minus(5).as_micros() * 1_000,
    );
    let outcome = h
        .ingest
        .otlp(
            h.otlp("/v1/traces", JSON, None, Some("doubles")),
            chunked(body.as_bytes()),
        )
        .await
        .unwrap();
    // The number `1e400` is no double; the string reads as IEEE infinity.
    assert_eq!((outcome.accepted, outcome.rejected), (2, 1));

    for id in [binary, text] {
        let attributes = h.run(run_id(trace, id)).await.unwrap().attributes.unwrap();
        assert!(
            attributes.contains(&format!(r#""span":{{{stored}}}"#)),
            "{attributes}"
        );
    }
    let attributes = h
        .run(run_id(trace, infinite))
        .await
        .unwrap()
        .attributes
        .unwrap();
    assert!(
        attributes.contains(r#""span":{"x":"Infinity"}"#),
        "{attributes}"
    );
    assert!(h.run(run_id(trace, refused)).await.is_none());
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn json_spans_are_rejected_one_by_one() {
    let h = Harness::new().await;
    let (trace_bytes, good, old) = (trace_id(), span_id(), span_id());
    let hex = |bytes: &[u8]| {
        bytes.iter().fold(String::new(), |mut text, b| {
            use std::fmt::Write as _;
            let _ = write!(text, "{b:02x}");
            text
        })
    };
    let nanos = |time: Timestamp| (time.as_micros() * 1_000).to_string();
    let span = |id: &[u8], start: Timestamp| {
        json!({
            "traceId": hex(&trace_bytes), "spanId": hex(id), "name": "work",
            "startTimeUnixNano": nanos(start), "endTimeUnixNano": nanos(now_minus(1)),
            "attributes": [{"key": "langsmith.span.kind", "value": {"stringValue": "tool"}}],
        })
    };
    let mut zero_trace = span(&span_id(), now_minus(5));
    zero_trace["traceId"] = json!("00000000000000000000000000000000");
    let mut wrong_type = span(&span_id(), now_minus(5));
    wrong_type["name"] = json!(7);
    let unknown_project = {
        let mut s = span(&span_id(), now_minus(5));
        s["attributes"] = json!([{"key": "langsmith.trace.session_id",
            "value": {"stringValue": ProjectId::new_v7().to_string()}}]);
        s
    };
    let body = json!({"resourceSpans": [{"scopeSpans": [{"spans": [
        span(&good, now_minus(5)),
        span(&old, now_minus(500 * 24 * 3600)),
        zero_trace,
        wrong_type,
        unknown_project,
    ]}]}]});
    let compressed = gzip(body.to_string().as_bytes());
    let outcome = h
        .ingest
        .otlp(
            h.otlp(
                "/langsmith/otel/v1/traces",
                JSON,
                Some("gzip"),
                Some("from-header"),
            ),
            chunked(&compressed),
        )
        .await
        .unwrap();
    assert_eq!((outcome.accepted, outcome.rejected), (1, 4));
    let message = outcome.message.unwrap();
    assert!(message.starts_with("4 of 5 spans rejected: "), "{message}");
    for reason in [
        "a field has the wrong type (1)",
        "invalid trace id (1)",
        "start time outside the accepted window (1)",
        "unknown langsmith.trace.session_id (1)",
    ] {
        assert!(message.contains(reason), "{message}");
    }
    let counters = h.ingest.counters();
    assert_eq!(counters.rejected(RejectReason::InvalidId), 1);
    assert_eq!(counters.rejected(RejectReason::OutOfWindow), 1);
    assert_eq!(counters.rejected(RejectReason::UnknownProject), 1);
    assert_eq!(counters.rejected(RejectReason::InvalidField), 1);

    // The header named the project, created on first use.
    let project = h.project("from-header").await.unwrap();
    let run = h.run(run_id(trace_bytes, good)).await.unwrap();
    assert_eq!(run.summary.project_id, project);
    assert_eq!(run.summary.run_type.as_ref().unwrap().as_str(), "tool");
    let segments = h
        .blob
        .list_archive_segments(h.scope.workspace_id())
        .await
        .unwrap();
    let records = h.blob.read_archive_segment(&segments[0]).await.unwrap();
    let envelope = &records[0].envelope;
    assert_eq!(envelope.protocol, ArchiveProtocol::OtlpHttpJson);
    assert_eq!(envelope.content_encoding.as_deref(), Some("gzip"));
    assert_eq!(envelope.project_hint.as_deref(), Some("from-header"));
    assert_eq!(envelope.seq_count, 4);
    assert_eq!(&records[0].body[..], &compressed[..]);
    h.drop().await;
}

async fn project_of(h: &Harness, trace_bytes: [u8; 16], span: [u8; 8]) -> ProjectId {
    h.run(run_id(trace_bytes, span))
        .await
        .unwrap()
        .summary
        .project_id
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn projects_follow_span_header_and_resource_attributes() {
    let h = Harness::new().await;
    let existing =
        h.pg.meta
            .projects()
            .get_or_create(&h.scope, "by-id")
            .await
            .unwrap()
            .id;
    let trace_bytes = trace_id();
    let ids: Vec<[u8; 8]> = (0..4).map(|_| span_id()).collect();
    let start = now_minus(5);
    let spans = vec![
        span(
            trace_bytes,
            ids[0],
            None,
            "a",
            start,
            Some(now_minus(1)),
            attributes(&[
                ("langsmith.trace.session_id", json!(existing.to_string())),
                ("langsmith.trace.session_name", json!("ignored")),
            ]),
        ),
        span(
            trace_bytes,
            ids[1],
            None,
            "b",
            start,
            Some(now_minus(1)),
            attributes(&[("langsmith.trace.session_name", json!("by-name"))]),
        ),
        span(
            trace_bytes,
            ids[2],
            None,
            "c",
            start,
            Some(now_minus(1)),
            vec![],
        ),
    ];
    let body = encode(&request(
        attributes(&[("orrery.project", json!("from-resource"))]),
        spans,
    ));
    let outcome = h
        .ingest
        .otlp(
            h.otlp("/v1/traces", PROTOBUF, None, Some("from-header")),
            chunked(&body),
        )
        .await
        .unwrap();
    assert_eq!(outcome.accepted, 3);
    assert_eq!(project_of(&h, trace_bytes, ids[0]).await, existing);
    assert_eq!(
        project_of(&h, trace_bytes, ids[1]).await,
        h.project("by-name").await.unwrap()
    );
    assert_eq!(
        project_of(&h, trace_bytes, ids[2]).await,
        h.project("from-header").await.unwrap()
    );

    // Without the header, the resource attribute names the project.
    let body = encode(&request(
        attributes(&[("orrery.project", json!("from-resource"))]),
        vec![span(
            trace_bytes,
            ids[3],
            None,
            "d",
            start,
            Some(now_minus(1)),
            vec![],
        )],
    ));
    h.ingest
        .otlp(h.otlp("/v1/traces", PROTOBUF, None, None), chunked(&body))
        .await
        .unwrap();
    assert_eq!(
        project_of(&h, trace_bytes, ids[3]).await,
        h.project("from-resource").await.unwrap()
    );

    // A header that cannot be a project name refuses the request.
    let long = "x".repeat(1_025);
    let refused = h
        .ingest
        .otlp(
            h.otlp("/v1/traces", PROTOBUF, None, Some(&long)),
            chunked(&body),
        )
        .await;
    assert!(matches!(refused, Err(IngestError::Invalid(_))));
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn grpc_messages_and_open_spans_are_ingested() {
    let h = Harness::new().await;
    let (trace_bytes, id) = (trace_id(), span_id());
    let start = now_minus(30);
    let open = request(
        vec![],
        vec![span(trace_bytes, id, None, "long job", start, None, vec![])],
    );
    let message = encode(&open);
    let compressed = gzip(&message);
    let frame = grpc_frame(&compressed, true);
    let outcome = h
        .ingest
        .otlp(
            h.otlp(
                "/opentelemetry.proto.collector.trace.v1.TraceService/Export",
                OtlpTransport::Grpc,
                Some("gzip"),
                None,
            ),
            chunked(&frame),
        )
        .await
        .unwrap();
    assert_eq!(outcome.accepted, 1);
    // An open span is visible as a pending run.
    let run = h.run(run_id(trace_bytes, id)).await.unwrap();
    assert_eq!(run.summary.status, RunStatus::Pending);
    assert!(run.has_start);

    // The archive keeps the message as received (still compressed).
    let segments = h
        .blob
        .list_archive_segments(h.scope.workspace_id())
        .await
        .unwrap();
    let records = h.blob.read_archive_segment(&segments[0]).await.unwrap();
    let envelope = &records[0].envelope;
    assert_eq!(envelope.protocol, ArchiveProtocol::OtlpGrpc);
    assert_eq!(envelope.content_type.as_deref(), Some("application/grpc"));
    assert_eq!(envelope.content_encoding.as_deref(), Some("gzip"));
    assert_eq!(&records[0].body[..], &compressed[..]);

    // The normalized start reserves the create across protocol boundaries.
    let body = serde_json::to_vec(&json!({
        "id": run.summary.id, "trace_id": run.summary.trace_id,
        "session_id": run.summary.project_id, "start_time": start,
        "name": "conflicting LangSmith create"
    }))
    .unwrap();
    let conflict = h
        .ingest
        .create_run(
            h.info("/langsmith/runs", Some("application/json"), None),
            chunked(&body),
        )
        .await;
    assert!(
        matches!(conflict, Err(IngestError::Conflict)),
        "{conflict:?}"
    );

    // The same span, ended, completes the run.
    let ended = encode(&request(
        vec![],
        vec![span(
            trace_bytes,
            id,
            None,
            "long job",
            start,
            Some(now_minus(1)),
            vec![],
        )],
    ));
    h.ingest
        .otlp(
            h.otlp("/v1/traces", PROTOBUF, Some("zstd"), None),
            chunked(&zstd(&ended)),
        )
        .await
        .unwrap();
    let run = h.run(run_id(trace_bytes, id)).await.unwrap();
    assert_eq!(run.summary.status, RunStatus::Success);
    assert!(run.summary.end_time.is_some());
    assert!(run.has_start);
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn unreadable_and_empty_requests() {
    let h = Harness::new().await;
    let refused = h
        .ingest
        .otlp(
            h.otlp("/v1/traces", PROTOBUF, None, None),
            chunked(b"\xff\xff\xff"),
        )
        .await;
    assert!(
        matches!(refused, Err(IngestError::Unreadable(_))),
        "{refused:?}"
    );
    let refused = h
        .ingest
        .otlp(h.otlp("/v1/traces", JSON, None, None), chunked(b"[1, 2]"))
        .await;
    assert!(matches!(refused, Err(IngestError::Unreadable(_))));
    let refused = h
        .ingest
        .otlp(
            h.otlp("/v1/traces", PROTOBUF, Some("br"), None),
            chunked(b""),
        )
        .await;
    assert!(matches!(refused, Err(IngestError::UnsupportedEncoding)));
    let refused = h
        .ingest
        .otlp(
            h.otlp("/x", OtlpTransport::Grpc, None, None),
            chunked(&grpc_frame(b"", true)),
        )
        .await;
    assert!(matches!(refused, Err(IngestError::Unreadable(_))));

    // An empty export is fine and stores nothing.
    let empty: Value = json!({});
    for (transport, body) in [
        (JSON, serde_json::to_vec(&empty).unwrap()),
        (PROTOBUF, Vec::new()),
    ] {
        let outcome = h
            .ingest
            .otlp(h.otlp("/v1/traces", transport, None, None), chunked(&body))
            .await
            .unwrap();
        assert_eq!((outcome.accepted, outcome.rejected), (0, 0));
    }
    assert!(
        h.blob
            .list_archive_segments(h.scope.workspace_id())
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(h.ingest.counters().requests, 0);
    h.drop().await;
}

/// A protobuf export of `n` empty spans (2 bytes each), written on the
/// wire directly.
fn empty_spans_protobuf(n: usize) -> Vec<u8> {
    fn field(tag: u8, body: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        let mut length = body.len();
        loop {
            let byte = u8::try_from(length & 0x7f).unwrap();
            length >>= 7;
            if length == 0 {
                out.push(byte);
                break;
            }
            out.push(byte | 0x80);
        }
        out.extend_from_slice(body);
        out
    }
    let spans = b"\x12\x00".repeat(n);
    field(0x0a, &field(0x12, &spans))
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn spans_are_capped_before_they_are_decoded() {
    let h = Harness::new().await;
    // 1,000,000 empty spans: 2 MB, a few kB gzipped.
    let compressed = gzip(&empty_spans_protobuf(1_000_000));
    assert!(compressed.len() < 100_000);
    let result = h
        .ingest
        .otlp(
            h.otlp("/v1/traces", PROTOBUF, Some("gzip"), None),
            chunked(&compressed),
        )
        .await;
    assert!(
        matches!(
            result,
            Err(IngestError::TooManyOperations { limit: 100_000 })
        ),
        "{result:?}"
    );
    let mut json_body = br#"{"resourceSpans":[{"scopeSpans":[{"spans":["#.to_vec();
    for i in 0..200_000 {
        if i > 0 {
            json_body.push(b',');
        }
        json_body.extend_from_slice(b"{}");
    }
    json_body.extend_from_slice(b"]}]}]}");
    let result = h
        .ingest
        .otlp(
            h.otlp("/v1/traces", JSON, Some("gzip"), None),
            chunked(&gzip(&json_body)),
        )
        .await;
    assert!(
        matches!(
            result,
            Err(IngestError::TooManyOperations { limit: 100_000 })
        ),
        "{result:?}"
    );
    // Within the limit, the empty spans are rejected one by one.
    let outcome = h
        .ingest
        .otlp(
            h.otlp("/v1/traces", PROTOBUF, None, None),
            chunked(&empty_spans_protobuf(1_000)),
        )
        .await
        .unwrap();
    assert_eq!((outcome.accepted, outcome.rejected), (0, 1_000));
    h.drop().await;
}
