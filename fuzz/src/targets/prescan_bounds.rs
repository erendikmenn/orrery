//! F-05: reservation soundness: what a request reserves before decoding
//! (`crates/orrery-ingest/src/shape.rs`: copies of its text, and its shape)
//! covers the memory decoding builds, measured by the counting allocator.
//!
//! The decoded body is held by the caller here as in the pipeline, and it is
//! one of the copies the reservation counts, so the bytes that decoding may
//! add are the reservation less the body's own.
//!
//! The cap of `decoding_bytes` (twice the decoded limit, which a request
//! within the limits must not exceed) is not exercised: a body past 100 MiB
//! is no fuzz input, so this says nothing about that range.

use std::time::Duration;

use arbitrary::Unstructured;
use bytes::Bytes;
use futures_util::stream;
use orrery_blob::BlobStore;
use orrery_core::ids::{RequestId, WorkspaceId, WorkspaceScope};
use orrery_ingest::IngestError;
use orrery_ingest::budget::MemoryBudget;
use orrery_ingest::json;
use orrery_ingest::langsmith::batch::{parse_batch, parse_single};
use orrery_ingest::langsmith::fields::normalize as normalize_op;
use orrery_ingest::langsmith::identity::draft;
use orrery_ingest::langsmith::multipart::{AttachmentSink, PartLimits, read_multipart};
use orrery_ingest::langsmith::op::{OpKind, RunOp};
use orrery_ingest::otlp::normalize::normalize as normalize_spans;
use orrery_ingest::otlp::proto::ExportTraceServiceRequest;
use orrery_ingest::otlp::shape::proto_shape;
use orrery_ingest::shape::{
    JSON_VALUE_BYTES, LANGSMITH_JSON_TEXT_COPIES, OTLP_JSON_TEXT_COPIES, OTLP_JSON_VALUE_BYTES,
    OTLP_MESSAGE_BYTES, OPERATION_BYTES, PROTOBUF_TEXT_COPIES, Shape, decoding_bytes,
    json_array_elements, json_shape, repaired_bytes,
};
use prost::Message as _;
use serde_json::{Map, Value};

use crate::alloc::{mark, peak_during, peak_since};

const SPANS: &[&[&str]] = &[
    &["resourceSpans", "resource_spans"],
    &["scopeSpans", "scope_spans"],
    &["spans"],
];
/// No cap: the bodies here are far below the decoded limit.
const MAX_DECODED: usize = usize::MAX / 8;
/// The text of the large bodies. A growing buffer doubles, so just past a
/// power of two is where it holds the most for its bytes; and the reservation
/// grows in steps of 1 MiB (`budget.rs`), which a multipart body has to pass
/// for a charge to be visible.
const LARGE_TEXT: usize = 2 * 1024 * 1024 + 64;

/// What a request takes whatever its body: an error's box, an empty
/// collection. The reservation itself grows in steps of 1 MiB.
const FIXED_BYTES: usize = 4 * 1024;

fn within(built: usize, body: &[u8], text: usize, copies: usize, shape: Shape, value_bytes: usize) {
    let reserved = decoding_bytes(text, copies, MAX_DECODED) + shape.memory(value_bytes);
    let available = reserved - body.len() + FIXED_BYTES;
    assert!(
        built <= available,
        "built {built} of {available} for a body of {}, text {text}: {shape:?}",
        body.len(),
    );
}

fn candidate(kind: OpKind, object: Map<String, Value>, id_wins: bool) -> Option<impl Sized> {
    let run = RunOp::decode(kind, object, None, id_wins).ok()?;
    let (head, fields) = normalize_op(run);
    let placed = draft(&head);
    Some((head, fields, placed))
}

fn batch(body: &[u8]) {
    let (text, shape) = {
        let text = json::repair(body);
        let shape = Shape {
            operations: json_array_elements(&text, &[&["post", "patch"]]),
            ..json_shape(text.as_bytes())
        };
        (text.len(), shape)
    };
    assert!(text <= repaired_bytes(body) + 3);
    let (_, built) = peak_during(|| {
        let Ok(ops) = parse_batch(body) else { return Vec::new() };
        let mut candidates = Vec::with_capacity(ops.len());
        for (kind, op) in ops {
            if let Ok(object) = op {
                candidates.push(candidate(kind, object, false));
            }
        }
        candidates
    });
    within(built, body, repaired_bytes(body), LANGSMITH_JSON_TEXT_COPIES, shape, JSON_VALUE_BYTES);
}

fn single(body: &[u8]) {
    let shape = Shape { operations: 1, ..json_shape(body) };
    let (_, built) = peak_during(|| {
        parse_single(body)
            .ok()
            .and_then(|object| candidate(OpKind::Post, object, true))
    });
    within(built, body, repaired_bytes(body), LANGSMITH_JSON_TEXT_COPIES, shape, JSON_VALUE_BYTES);
}

fn otlp_json(body: &[u8]) {
    let shape = {
        let text = json::repair(body);
        Shape {
            operations: json_array_elements(&text, SPANS),
            ..json_shape(text.as_bytes())
        }
    };
    let (_, built) = peak_during(|| {
        orrery_ingest::otlp::json::decode(body)
            .ok()
            .map(|decoded| normalize_spans(&decoded.request))
    });
    within(built, body, repaired_bytes(body), OTLP_JSON_TEXT_COPIES, shape, OTLP_JSON_VALUE_BYTES);
}

fn otlp_proto(body: &[u8]) {
    let shape = proto_shape(body);
    let bytes = Bytes::copy_from_slice(body);
    let (_, built) = peak_during(|| {
        ExportTraceServiceRequest::decode(bytes)
            .ok()
            .map(|request| normalize_spans(&request))
    });
    within(built, body, repaired_bytes(body), PROTOBUF_TEXT_COPIES, shape, OTLP_MESSAGE_BYTES);
}

/// Large text repeated from `unit`, safe inside a JSON string: the input
/// decides whether it is valid UTF-8.
fn large_text(unit: &[u8]) -> Vec<u8> {
    let unit: Vec<u8> = unit
        .iter()
        .take(64)
        .map(|byte| if matches!(byte, b'"' | b'\\' | 0..=0x1f) { b'x' } else { *byte })
        .collect();
    let unit = if unit.is_empty() { b"x".to_vec() } else { unit };
    unit.repeat(LARGE_TEXT / unit.len() + 1)
}

const RUN: &str = "01a17e76-9c64-738e-9cc4-e33934b7a2de";
const START: &str = r#""start_time":"2026-10-27T17:44:24Z""#;

/// A run operation whose `inputs` hold `text`.
fn large_operation(text: &[u8]) -> Vec<u8> {
    let head = format!(r#"{{"id":"{RUN}",{START},"inputs":{{"t":""#);
    [head.as_bytes(), text, br#""}}"#].concat()
}

/// An OTLP/JSON request with a span whose attribute holds `text`.
fn large_otlp_json(text: &[u8]) -> Vec<u8> {
    let head = r#"{"resourceSpans":[{"scopeSpans":[{"spans":[{"traceId":"0102030405060708090a0b0c0d0e0f10","spanId":"0102030405060708","name":"s","startTimeUnixNano":"1793000000000000000","attributes":[{"key":"input.value","value":{"stringValue":""#;
    [head.as_bytes(), text, br#""}}]}]}]}]}"#].concat()
}

/// The same request in protobuf, with the attribute's bytes as they are.
fn large_otlp_proto(text: &[u8]) -> Vec<u8> {
    use orrery_ingest::otlp::proto::{
        AnyValue, KeyValue, ResourceSpans, ScopeSpans, Span, Value as Any,
    };
    let span = Span {
        trace_id: Bytes::from_static(&[1; 16]),
        span_id: Bytes::from_static(&[1; 8]),
        name: Bytes::from_static(b"s"),
        start_time_unix_nano: 1_793_000_000_000_000_000,
        attributes: vec![KeyValue {
            key: Bytes::from_static(b"input.value"),
            value: Some(AnyValue {
                value: Some(Any::StringValue(Bytes::copy_from_slice(text))),
            }),
        }],
        ..Span::default()
    };
    ExportTraceServiceRequest {
        resource_spans: vec![ResourceSpans {
            resource: None,
            scope_spans: vec![ScopeSpans { scope: None, spans: vec![span] }],
        }],
    }
    .encode_to_vec()
}

fn part(body: &mut Vec<u8>, name: &str, data: &[u8]) {
    body.extend_from_slice(
        format!(
            "--b\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            data.len()
        )
        .as_bytes(),
    );
    body.extend_from_slice(data);
    body.extend_from_slice(b"\r\n");
}

/// A multipart body with one large JSON part: the main part or a field.
fn multipart_body(unit: &[u8], as_field: bool) -> Vec<u8> {
    let text = large_text(unit);
    let mut body = Vec::with_capacity(text.len() + 512);
    if as_field {
        part(&mut body, &format!("post.{RUN}"), format!(r#"{{"id":"{RUN}",{START}}}"#).as_bytes());
        part(&mut body, &format!("post.{RUN}.inputs"), &[br#"{"t":""#.as_slice(), &text, br#""}"#].concat());
    } else {
        part(&mut body, &format!("post.{RUN}"), &large_operation(&text));
    }
    body.extend_from_slice(b"--b--\r\n");
    body
}

/// Bytes per attachment an in-memory blob store holds (measured up to 2.3 KiB) for its entry and its
/// path, which are not the request's memory: without them, a product
/// reservation is checked against the store's own bookkeeping.
const MEMORY_STORE_ENTRY_BYTES: usize = 3_072;

/// A body of many small values, of a kind `unit` picks, in one field part:
/// the shape of its JSON, not its bytes, is what it reserves.
fn many_values_body(unit: &[u8]) -> Vec<u8> {
    let value = ["0", "{\"a\":0}", "[]", "\"x\""][usize::from(unit.first().copied().unwrap_or(0)) % 4];
    let count = 2_048 + usize::from(unit.get(1).copied().unwrap_or(0)) * 256;
    let values = vec![value; count].join(",");
    let mut body = Vec::with_capacity(values.len() + 512);
    part(&mut body, &format!("post.{RUN}"), format!(r#"{{"id":"{RUN}",{START}}}"#).as_bytes());
    part(&mut body, &format!("post.{RUN}.inputs"), format!(r#"{{"t":[{values}]}}"#).as_bytes());
    body.extend_from_slice(b"--b--\r\n");
    body
}

/// A body of one main part and attachment parts with names as long as
/// `unit` picks: each holds its name, the bytes go to the store.
fn attachments_body(unit: &[u8]) -> (Vec<u8>, usize) {
    let count = 1 + usize::from(unit.first().copied().unwrap_or(0)) * 8;
    let name_bytes = 1 + usize::from(unit.get(1).copied().unwrap_or(0)) * 4;
    let mut body = Vec::new();
    part(&mut body, &format!("post.{RUN}"), format!(r#"{{"id":"{RUN}",{START}}}"#).as_bytes());
    for index in 0..count {
        let name = format!("{index:0>name_bytes$}");
        part(&mut body, &format!("attachment.{RUN}.{name}"), b"x");
    }
    body.extend_from_slice(b"--b--\r\n");
    (body, count)
}

async fn multipart(body: Vec<u8>, stored_attachments: usize) {
    let body = Bytes::from(body);
    let blob = BlobStore::in_memory();
    let scope = WorkspaceScope::new(WorkspaceId::from_uuid(uuid::Uuid::nil()));
    let sink = AttachmentSink {
        blob: &blob,
        scope,
        request_id: RequestId::from_uuid(uuid::Uuid::nil()),
        limit: 1024 * 1024,
        forbidden: false,
    };
    let budget = MemoryBudget::new(1024 * 1024 * 1024, Duration::ZERO);
    let mut reservation = budget.reservation();
    let chunks: Vec<Result<Bytes, IngestError>> = (0..body.len())
        .step_by(64 * 1024)
        .map(|at| Ok(body.slice(at..body.len().min(at + 64 * 1024))))
        .collect();
    let start = mark();
    let limits = PartLimits { max_operations: 8, max_parts: 4_096, max_decoded: MAX_DECODED };
    let request = read_multipart(stream::iter(chunks), "b", &sink, limits, &mut reservation, 0).await;
    let mut kept = Vec::new();
    if let Ok(request) = request {
        for op in request.ops {
            let Ok(mut main) = op.main else { continue };
            for (name, bytes) in op.fields {
                if let Ok(value) = json::parse(&bytes) {
                    main.insert(name.to_owned(), value);
                }
            }
            kept.push(candidate(op.kind, main, false));
        }
    }
    let built = peak_since(start);
    let reserved = reservation.reserved() + stored_attachments * MEMORY_STORE_ENTRY_BYTES;
    assert!(
        built <= reserved + OPERATION_BYTES,
        "built {built} of {reserved} reserved for a body of {}",
        body.len(),
    );
    drop(kept);
}

pub fn run(data: &[u8]) {
    let mut u = Unstructured::new(data);
    let mode = u.arbitrary::<u8>().unwrap_or(0) % 12;
    let body = u.take_rest();
    match mode {
        0 => batch(body),
        1 => otlp_json(body),
        2 => otlp_proto(body),
        3 => single(body),
        4 => crate::block_on(multipart(multipart_body(body, false), 0)),
        5 => crate::block_on(multipart(multipart_body(body, true), 0)),
        6 => {
            let op = large_operation(&large_text(body));
            batch(&[br#"{"post":["#.as_slice(), &op, b"]}"].concat());
        }
        7 => single(&large_operation(&large_text(body))),
        8 => otlp_json(&large_otlp_json(&large_text(body))),
        9 => otlp_proto(&large_otlp_proto(&large_text(body))),
        10 => crate::block_on(multipart(many_values_body(body), 0)),
        _ => {
            let (body, count) = attachments_body(body);
            crate::block_on(multipart(body, count));
        }
    }
}
