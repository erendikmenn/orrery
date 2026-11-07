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

use bytes::Bytes;
use orrery_ingest::json;
use orrery_ingest::langsmith::batch::parse_single;
use orrery_ingest::langsmith::fields::normalize as normalize_op;
use orrery_ingest::langsmith::identity::draft;
use orrery_ingest::langsmith::op::{OpKind, RunOp};
use orrery_ingest::otlp::normalize::normalize as normalize_spans;
use orrery_ingest::otlp::proto::ExportTraceServiceRequest;
use orrery_ingest::otlp::shape::proto_shape;
use orrery_ingest::shape::{
    JSON_VALUE_BYTES, LANGSMITH_JSON_TEXT_COPIES, OTLP_JSON_TEXT_COPIES, OTLP_JSON_VALUE_BYTES,
    Shape, decoding_bytes, json_shape, repaired_bytes,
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

/// The most bytes `work` held at once on this thread, what it returned
/// included.
fn peak_during<T>(work: impl FnOnce() -> T) -> usize {
    let start = LIVE.get();
    PEAK.set(start);
    let kept = work();
    let peak = PEAK.get();
    drop(kept);
    peak.saturating_sub(start)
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
