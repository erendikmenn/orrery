//! F-07: OTLP/JSON, differentially against the protobuf path: a request
//! written in both encodings normalizes to the same events.

use arbitrary::Unstructured;
use bytes::Bytes;
use orrery_ingest::otlp::json::decode;
use orrery_ingest::otlp::normalize::normalize;
use orrery_ingest::otlp::proto::ExportTraceServiceRequest;
use orrery_ingest::shape::json_array_elements;
use prost::Message as _;

use crate::otlp;

const SPANS: &[&[&str]] = &[
    &["resourceSpans", "resource_spans"],
    &["scopeSpans", "scope_spans"],
    &["spans"],
];

fn raw(data: &[u8]) {
    let Ok(decoded) = decode(data) else { return };
    let spans: usize = decoded
        .request
        .resource_spans
        .iter()
        .flat_map(|group| &group.scope_spans)
        .map(|scope| scope.spans.len())
        .sum();
    let rejected: usize = decoded.rejected.iter().map(|r| r.count).sum();
    let text = orrery_ingest::json::repair(data);
    let prescan = json_array_elements(&text, SPANS);
    assert!(spans + rejected <= prescan, "{spans}+{rejected} of {prescan}: {text:?}");
    assert_eq!(normalize(&decoded.request).len(), spans);
}

fn equivalent(data: &[u8]) -> Option<()> {
    let mut u = Unstructured::new(data);
    let request = otlp::request(&mut u).ok()?;
    let body = serde_json::to_vec(&otlp::to_json(&request)).unwrap();
    let decoded = decode(&body).expect("a request in OTLP/JSON");
    assert!(decoded.rejected.is_empty(), "{:?}", decoded.rejected);
    let wire = request.encode_to_vec();
    let protobuf = ExportTraceServiceRequest::decode(Bytes::from(wire)).unwrap();
    assert_eq!(otlp::ours_view(&decoded.request), otlp::ours_view(&protobuf));
    assert_eq!(normalize(&decoded.request), normalize(&protobuf));
    Some(())
}

pub fn run(data: &[u8]) {
    raw(data);
    equivalent(data);
}
