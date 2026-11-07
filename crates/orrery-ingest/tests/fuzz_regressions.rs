//! Inputs a fuzz target found a bug with, kept forever: every file under
//! `tests/fuzz_regressions/<target>/` replays here, with the oracle that
//! failed.

#![allow(clippy::expect_used, clippy::indexing_slicing, clippy::unwrap_used)]

use std::path::PathBuf;

use bytes::Bytes;
use orrery_ingest::json;
use orrery_ingest::otlp::proto::ExportTraceServiceRequest;
use orrery_ingest::otlp::shape::proto_shape;
use orrery_ingest::shape::{LANGSMITH_JSON_TEXT_COPIES, decoding_bytes, repaired_bytes};
use prost::Message as _;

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
