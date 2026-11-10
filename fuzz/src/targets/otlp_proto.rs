//! F-06: protobuf OTLP requests, differentially against the
//! `opentelemetry-proto` prost types, with lenient text.

use arbitrary::Unstructured;
use bytes::Bytes;
use opentelemetry_proto::tonic::collector::trace::v1 as reference;
use orrery_ingest::otlp::normalize::normalize;
use orrery_ingest::otlp::proto::{ExportTraceServiceRequest, text};
use orrery_ingest::otlp::shape::proto_shape;
use prost::Message as _;

use crate::otlp;

fn raw(data: &[u8]) {
    let ours = ExportTraceServiceRequest::decode(Bytes::copy_from_slice(data));
    let shape = proto_shape(data);
    if let Ok(reference) = reference::ExportTraceServiceRequest::decode(data) {
        // What the reference reads, ours reads the same.
        let ours = ours.as_ref().expect("a message the reference accepts");
        let view = otlp::reference_view(&reference);
        if !view.to_string().contains(otlp::UNREAD) {
            assert_eq!(otlp::ours_view(ours), view);
        }
    }
    let Ok(request) = ours else { return };
    let spans: usize = request
        .resource_spans
        .iter()
        .flat_map(|group| &group.scope_spans)
        .map(|scope| scope.spans.len())
        .sum();
    assert!(spans <= shape.operations, "{spans} spans, prescan {shape:?}");
    let normalized = normalize(&request);
    assert_eq!(normalized.len(), spans);
    // Encoding what was decoded and decoding it again changes nothing
    // (compared as views: a NaN value is not equal to itself).
    let bytes = request.encode_to_vec();
    let again = ExportTraceServiceRequest::decode(Bytes::from(bytes)).unwrap();
    assert_eq!(otlp::ours_view(&again), otlp::ours_view(&request));
}

/// A span named with arbitrary bytes is kept, with U+FFFD for what is not
/// UTF-8, and the rest of the request is untouched.
fn invalid_text(data: &[u8]) -> Option<()> {
    let mut u = Unstructured::new(data);
    let mut request = otlp::request(&mut u).ok()?;
    let name = Bytes::copy_from_slice(u.take_rest());
    let span = &mut request.resource_spans[0].scope_spans[0].spans[0];
    span.name = name.clone();
    span.attributes.clear();
    let wire = request.encode_to_vec();
    let decoded = ExportTraceServiceRequest::decode(Bytes::from(wire)).ok()?;
    assert_eq!(otlp::ours_view(&decoded), otlp::ours_view(&request));
    if let Some(Ok(span)) = normalize(&decoded).first()
        && !name.is_empty()
    {
        assert_eq!(span.fields.name.as_deref(), Some(text(&name).as_ref()));
    }
    Some(())
}

pub fn run(data: &[u8]) {
    raw(data);
    invalid_text(data);
}
