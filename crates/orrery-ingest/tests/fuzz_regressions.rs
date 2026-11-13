//! Inputs a fuzz target found a bug with, kept forever: every file under
//! `tests/fuzz_regressions/<target>/`, or `<target>_<cause>/` when a target
//! found several, replays here, with the oracle that failed.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::unwrap_used,
    unsafe_code
)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::path::PathBuf;
use std::time::Duration;

use bytes::Bytes;
use futures_util::stream;
use orrery_blob::BlobStore;
use orrery_core::ids::{RequestId, WorkspaceId, WorkspaceScope};
use orrery_ingest::IngestError;
use orrery_ingest::budget::MemoryBudget;
use orrery_ingest::json;
use orrery_ingest::langsmith::batch::parse_single;
use orrery_ingest::langsmith::fields::normalize as normalize_op;
use orrery_ingest::langsmith::identity::draft;
use orrery_ingest::langsmith::multipart::{AttachmentSink, PartLimits, read_multipart};
use orrery_ingest::langsmith::op::{OpKind, RunOp};
use orrery_ingest::otlp::normalize::normalize as normalize_spans;
use orrery_ingest::otlp::proto::{
    AnyValue, ExportTraceServiceRequest, KeyValue, ResourceSpans, ScopeSpans, Span, Value as Any,
};
use orrery_ingest::otlp::shape::proto_shape;
use orrery_ingest::shape::{
    JSON_VALUE_BYTES, LANGSMITH_JSON_TEXT_COPIES, OPERATION_BYTES, OTLP_JSON_TEXT_COPIES,
    OTLP_JSON_VALUE_BYTES, OTLP_MESSAGE_BYTES, PROTOBUF_TEXT_COPIES, Shape, decoding_bytes,
    json_shape, repaired_bytes,
};
use prost::Message as _;

thread_local! {
    static LIVE: Cell<usize> = const { Cell::new(0) };
    static PEAK: Cell<usize> = const { Cell::new(0) };
}

/// The system allocator, counted per thread so tests running at once do not
/// disturb each other's measurements.
struct Counting;

fn grew(bytes: usize) {
    // A thread being torn down has no counters left: nothing measures it.
    let _ = LIVE.try_with(|live| {
        live.set(live.get() + bytes);
        let _ = PEAK.try_with(|peak| peak.set(peak.get().max(live.get())));
    });
}

fn shrank(bytes: usize) {
    let _ = LIVE.try_with(|live| live.set(live.get().saturating_sub(bytes)));
}

// SAFETY: every call is forwarded to `System` unchanged; the counters do not
// affect the memory returned, and they allocate nothing.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        grew(layout.size());
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        grew(layout.size());
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        shrank(layout.size());
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if new_size > layout.size() {
            grew(new_size - layout.size());
        } else {
            shrank(layout.size() - new_size);
        }
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Starts a measurement on this thread: the bytes live now.
fn mark() -> usize {
    let start = LIVE.get();
    PEAK.set(start);
    start
}

/// The most bytes held at once on this thread since `start`.
fn peak_since(start: usize) -> usize {
    PEAK.get().saturating_sub(start)
}

/// The most bytes `work` held at once on this thread, what it returned
/// included.
fn peak_during<T>(work: impl FnOnce() -> T) -> usize {
    let start = mark();
    let kept = work();
    let peak = peak_since(start);
    drop(kept);
    peak
}

/// What a request takes whatever its body (an error's box, an empty
/// collection), as in the `prescan_bounds` fuzz target.
const FIXED_BYTES: usize = 4 * 1024;

/// What `POST /runs` reserves for `body` covers what decoding it builds. The
/// caller holds the body, which is one of the copies reserved.
fn assert_single_within_its_reservation(body: &[u8]) {
    let shape = Shape {
        operations: 1,
        ..json_shape(body)
    };
    let built = peak_during(|| {
        let object = parse_single(body).ok()?;
        let run = RunOp::decode(OpKind::Post, object, None, true).ok()?;
        let (head, fields) = normalize_op(run);
        let placed = draft(&head);
        Some((head, fields, placed))
    });
    let reserved = decoding_bytes(
        repaired_bytes(body),
        LANGSMITH_JSON_TEXT_COPIES,
        usize::MAX / 8,
    ) + shape.memory(JSON_VALUE_BYTES);
    assert!(
        built + body.len() <= reserved + FIXED_BYTES,
        "built {built} of {reserved} for a body of {}: {shape:?}",
        body.len(),
    );
}

/// What an OTLP/JSON request reserves for `body` covers what decoding and
/// normalizing it builds.
fn assert_otlp_json_within_its_reservation(body: &[u8]) {
    let shape = json_shape(body);
    let built = peak_during(|| {
        orrery_ingest::otlp::json::decode(body)
            .ok()
            .map(|decoded| normalize_spans(&decoded.request))
    });
    let reserved = decoding_bytes(repaired_bytes(body), OTLP_JSON_TEXT_COPIES, usize::MAX / 8)
        + shape.memory(OTLP_JSON_VALUE_BYTES);
    assert!(
        built + body.len() <= reserved + FIXED_BYTES,
        "built {built} of {reserved} for a body of {}: {shape:?}",
        body.len(),
    );
}

/// The inputs of `target`.
fn inputs(target: &str) -> Vec<Vec<u8>> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fuzz_regressions")
        .join(target);
    let inputs: Vec<Vec<u8>> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| std::fs::read(entry.unwrap().path()).unwrap())
        .collect();
    assert!(!inputs.is_empty());
    inputs
}

/// A body just past the decoded limit, round-tripped through each encoding:
/// the `body_decode` target recorded the correct refusal as a crash (its 19
/// crash inputs, one kept here), so the refusal is what stays pinned.
#[tokio::test(flavor = "current_thread")]
async fn body_decode_refuses_round_trips_past_the_decoded_limit() {
    use std::io::Write as _;

    use orrery_ingest::body::{BodyLimits, ContentEncoding, decode_to_bytes};

    const MAX_DECODED: usize = 256 * 1024;
    for input in inputs("body_decode") {
        let body = &input[1..];
        assert!(body.len() > MAX_DECODED, "{} bytes", body.len());
        let limits = BodyLimits {
            max_body_bytes: 1024 * 1024,
            max_decoded_bytes: MAX_DECODED,
            zstd_window_log_max: 23,
            ..BodyLimits::default()
        };
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gzip.write_all(body).unwrap();
        for (encoding, raw) in [
            (ContentEncoding::Identity, body.to_vec()),
            (ContentEncoding::Gzip, gzip.finish().unwrap()),
            (ContentEncoding::Zstd, orrery_ingest::testing::zstd(body)),
        ] {
            let budget = MemoryBudget::new(64 * 1024 * 1024, Duration::ZERO);
            let mut reservation = budget.reservation();
            let outcome =
                decode_to_bytes(Bytes::from(raw), encoding, limits, &mut reservation, 0).await;
            assert!(
                matches!(outcome, Err(IngestError::DecodedTooLarge { .. })),
                "{encoding:?}: {outcome:?}"
            );
        }
    }
}

/// A request with a group before its spans decoded, and its prescan stopped
/// at the group: the spans escaped the operation limit and the reservation.
#[test]
fn otlp_proto_spans_never_exceed_the_prescan() {
    for input in inputs("otlp_proto") {
        let request = ExportTraceServiceRequest::decode(Bytes::from(input.clone())).unwrap();
        let spans: usize = request
            .resource_spans
            .iter()
            .flat_map(|group| &group.scope_spans)
            .map(|scope| scope.spans.len())
            .sum();
        assert!(spans > 0);
        assert!(spans <= proto_shape(&input).operations);
    }
}

/// A batch whose invalid UTF-8 made its text a copy of its own: the
/// reservation counted the bytes as sent, not the text decoding works on.
#[test]
fn prescan_bounds_reservations_cover_the_repaired_text() {
    for input in inputs("prescan_bounds") {
        // The target's first byte selects the batch path.
        let body = &input[1..];
        let text = json::repair(body);
        assert!(repaired_bytes(body) >= text.len());
        assert_ne!(text.as_bytes(), body, "this input needs a repair");
        let reserved = decoding_bytes(
            repaired_bytes(body),
            LANGSMITH_JSON_TEXT_COPIES,
            256 * 1024 * 1024,
        );
        // The decoded text, then the tree and the payloads, each of which
        // a growing buffer can hold twice over.
        assert!(reserved >= body.len() + 4 * text.len());
    }
}

/// A body of small objects: each became a map of about 640 bytes, for the
/// 128 bytes a value reserved.
#[test]
fn prescan_bounds_reservations_cover_objects() {
    for input in inputs("prescan_bounds_objects") {
        // The target's first byte selects the single-operation path.
        assert_eq!(input[0] % 10, 3);
        assert_single_within_its_reservation(&input[1..]);
    }
    let one_key = vec![r#"{"a":1}"#; 1_000].join(",");
    let nested = vec![r#"{"a":{"a":{"a":{"a":1}}}}"#; 1_000].join(",");
    let twelve_keys =
        vec![r#"{"a":0,"b":0,"c":0,"d":0,"e":0,"f":0,"g":0,"h":0,"i":0,"j":0,"k":0,"l":0}"#; 300]
            .join(",");
    for objects in [one_key, nested, twelve_keys] {
        let body = format!(r#"{{"inputs":[{objects}]}}"#);
        assert_single_within_its_reservation(body.as_bytes());
        let body = format!(r#"{{"resourceSpans":[{{"resource":{{"attributes":[{objects}]}}}}]}}"#);
        assert_otlp_json_within_its_reservation(body.as_bytes());
    }
}

/// Text just past a power of two, as in the `prescan_bounds` fuzz target,
/// repeated from `unit`.
fn large_text(unit: &[u8]) -> Vec<u8> {
    unit.repeat((2 * 1024 * 1024 + 64) / unit.len() + 1)
}

/// An OTLP request with one span whose attribute holds `text`: what it
/// reserves covers what decoding and normalizing it builds.
fn assert_otlp_proto_within_its_reservation(text: &[u8]) {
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
    let body = ExportTraceServiceRequest {
        resource_spans: vec![ResourceSpans {
            resource: None,
            scope_spans: vec![ScopeSpans {
                scope: None,
                spans: vec![span],
            }],
        }],
    }
    .encode_to_vec();
    let shape = proto_shape(&body);
    let bytes = Bytes::copy_from_slice(&body);
    let built = peak_during(|| {
        ExportTraceServiceRequest::decode(bytes)
            .ok()
            .map(|request| normalize_spans(&request))
    });
    let reserved = decoding_bytes(repaired_bytes(&body), PROTOBUF_TEXT_COPIES, usize::MAX / 8)
        + shape.memory(OTLP_MESSAGE_BYTES);
    assert!(
        built + body.len() <= reserved + FIXED_BYTES,
        "built {built} of {reserved} for a body of {}: {shape:?}",
        body.len(),
    );
}

/// A multipart request whose main part holds `text`: what it reserves as it
/// is read covers what reading and decoding it builds.
async fn assert_multipart_within_its_reservation(text: &[u8]) {
    const RUN: &str = "01a17e76-9c64-738e-9cc4-e33934b7a2de";
    let head = format!(r#"{{"id":"{RUN}","start_time":"2026-10-27T17:44:24Z","inputs":{{"t":""#);
    let part = [head.as_bytes(), text, br#""}}"#].concat();
    let envelope = format!(
        "--b\r\nContent-Disposition: form-data; name=\"post.{RUN}\"\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        part.len()
    );
    let body = Bytes::from([envelope.as_bytes(), &part, b"\r\n--b--\r\n"].concat());
    drop(part);
    let blob = BlobStore::in_memory();
    let sink = AttachmentSink {
        blob: &blob,
        scope: WorkspaceScope::new(WorkspaceId::from_uuid(uuid::Uuid::nil())),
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
    let limits = PartLimits {
        max_operations: 8,
        max_parts: 64,
        max_decoded: usize::MAX / 8,
    };
    let start = mark();
    let request = read_multipart(
        stream::iter(chunks),
        "b",
        &sink,
        limits,
        &mut reservation,
        0,
    )
    .await
    .unwrap();
    let mut kept = Vec::new();
    for op in request.ops {
        let run = RunOp::decode(op.kind, op.main.unwrap(), None, false).unwrap();
        let (head, fields) = normalize_op(run);
        let placed = draft(&head);
        kept.push((head, fields, placed));
    }
    assert_eq!(kept.len(), 1);
    let built = peak_since(start);
    let reserved = reservation.reserved();
    assert!(
        built <= reserved + OPERATION_BYTES,
        "built {built} of {reserved} reserved for a body of {}",
        body.len(),
    );
}

/// A multipart body with one main part and `count` attachments named
/// `name_bytes` long: each holds its name until the request ends, and a body
/// that repeats the bytes of a name reserved a flat charge for its part.
async fn attachments_reservation(count: usize, name_bytes: usize) -> (usize, usize) {
    const RUN: &str = "01a17e76-9c64-738e-9cc4-e33934b7a2de";
    let mut body = format!(
        "--b\r\nContent-Disposition: form-data; name=\"post.{RUN}\"\r\n\r\n\
         {{\"id\":\"{RUN}\",\"start_time\":\"2026-10-27T17:44:24Z\"}}\r\n"
    )
    .into_bytes();
    for index in 0..count {
        let name = format!("{index:0>name_bytes$}");
        body.extend_from_slice(
            format!(
                "--b\r\nContent-Disposition: form-data; name=\"attachment.{RUN}.{name}\"\r\n\
                 Content-Type: text/plain\r\n\r\nx\r\n"
            )
            .as_bytes(),
        );
    }
    body.extend_from_slice(b"--b--\r\n");
    let body = Bytes::from(body);
    let dir = tempfile::tempdir().unwrap();
    // On disk: the bytes of an in-memory store would count as the request's.
    let url = url::Url::from_directory_path(dir.path()).unwrap();
    let blob = BlobStore::open(&url).await.unwrap();
    let sink = AttachmentSink {
        blob: &blob,
        scope: WorkspaceScope::new(WorkspaceId::from_uuid(uuid::Uuid::nil())),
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
    let limits = PartLimits {
        max_operations: 8,
        max_parts: count + 1,
        max_decoded: usize::MAX / 8,
    };
    let start = mark();
    let request = read_multipart(
        stream::iter(chunks),
        "b",
        &sink,
        limits,
        &mut reservation,
        0,
    )
    .await
    .unwrap();
    let built = peak_since(start);
    assert_eq!(request.ops[0].attachments.len(), count);
    drop(request);
    (built, reservation.reserved())
}

/// Attachments are not held, but their names are: 4,000 parts of a 1 KiB
/// name built 15 MiB against the 1 MiB their flat charge reserved.
#[tokio::test(flavor = "current_thread")]
async fn multipart_reservations_cover_attachment_names() {
    for name_bytes in [8, 1_024] {
        let (built, reserved) = attachments_reservation(2_000, name_bytes).await;
        assert!(
            built <= reserved,
            "built {built} of {reserved} reserved for names of {name_bytes} bytes",
        );
    }
}

/// Large valid text with a stray byte at each end: the replacements outgrew
/// the buffer `String::from_utf8_lossy` started from, which doubled, so two
/// bytes took another copy of the text.
#[tokio::test(flavor = "current_thread")]
async fn prescan_bounds_reservations_cover_text_that_repair_outgrows() {
    let (mut otlp, mut multipart) = (0, 0);
    for input in inputs("prescan_bounds_large_text") {
        // The target's first byte selects the path, the rest is the unit
        // its large text repeats.
        let text = large_text(&input[1..]);
        assert_ne!(json::repair(&text).as_bytes(), text, "needs a repair");
        match input[0] % 10 {
            9 => {
                otlp += 1;
                assert_otlp_proto_within_its_reservation(&text);
            }
            4 => {
                multipart += 1;
                assert_multipart_within_its_reservation(&text).await;
            }
            other => panic!("no path {other}"),
        }
    }
    assert!(otlp > 0 && multipart > 0);
}
