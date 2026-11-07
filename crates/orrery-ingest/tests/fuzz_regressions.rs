//! Inputs a fuzz target found a bug with, kept forever: every file under
//! `tests/fuzz_regressions/<target>/` replays here, with the oracle that
//! failed.

#![allow(clippy::unwrap_used)]

use std::path::PathBuf;

use bytes::Bytes;
use orrery_ingest::otlp::proto::ExportTraceServiceRequest;
use orrery_ingest::otlp::shape::proto_shape;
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
