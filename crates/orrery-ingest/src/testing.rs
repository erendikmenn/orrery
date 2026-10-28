//! Test support (feature `testing`): building LangSmith request bodies the
//! way the SDKs do, for the integration tests and benchmarks of this crate
//! and the crates above it.

// Test support: failures panic, so a broken test setup stops the test.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

use std::io::Write as _;

use orrery_core::dotted_order::segment_text;
use orrery_core::ids::RunId;
use orrery_core::time::Timestamp;
use serde_json::Value;

/// A `multipart/form-data` body, part by part.
#[derive(Clone, Debug)]
pub struct Multipart {
    boundary: String,
    body: Vec<u8>,
}

impl Default for Multipart {
    fn default() -> Self {
        Self::new()
    }
}

impl Multipart {
    /// An empty body with a random boundary.
    pub fn new() -> Self {
        Self {
            boundary: format!("orrery-{}", uuid::Uuid::new_v4().simple()),
            body: Vec::new(),
        }
    }

    /// The `Content-Type` header of the body.
    pub fn content_type(&self) -> String {
        format!("multipart/form-data; boundary={}", self.boundary)
    }

    /// Adds a part.
    #[must_use]
    pub fn part(mut self, name: &str, content_type: &str, data: &[u8]) -> Self {
        let _ = write!(
            self.body,
            "--{}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\
             Content-Type: {content_type}\r\nContent-Length: {}\r\n\r\n",
            self.boundary,
            data.len()
        );
        self.body.extend_from_slice(data);
        self.body.extend_from_slice(b"\r\n");
        self
    }

    /// Adds a JSON part.
    #[must_use]
    pub fn json(self, name: &str, value: &Value) -> Self {
        let data = serde_json::to_vec(value).unwrap_or_default();
        self.part(name, "application/json", &data)
    }

    /// The finished body (with the closing boundary).
    pub fn finish(mut self) -> Vec<u8> {
        let _ = write!(self.body, "--{}--\r\n", self.boundary);
        self.body
    }
}

/// The `dotted_order` of a run under `parent` (a root when `None`).
pub fn dotted_order(parent: Option<&str>, start_time: Timestamp, run_id: RunId) -> String {
    let own = segment_text(start_time, run_id);
    match parent {
        Some(parent) => format!("{parent}.{own}"),
        None => own,
    }
}

/// `data` compressed with zstd (level 3), as the Python SDK sends it.
pub fn zstd(data: &[u8]) -> Vec<u8> {
    zstd::bulk::compress(data, 3).unwrap_or_default()
}

/// `data` compressed with gzip, as the JS SDK sends it.
pub fn gzip(data: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let _ = encoder.write_all(data);
    encoder.finish().unwrap_or_default()
}

/// Building OTLP trace requests, with orrery's own OTLP message types
/// (checked against the OpenTelemetry crate's in `otlp::proto`).
pub mod otlp {
    use bytes::Bytes;
    use orrery_core::ids::{RunId, TraceId};
    use orrery_core::time::Timestamp;
    use prost::Message as _;
    use serde_json::Value;

    pub use crate::otlp::proto::{
        AnyValue, Event, ExportTraceServiceRequest, InstrumentationScope, KeyValue, Link, Resource,
        ResourceSpans, ScopeSpans, Span, Status, Value as Any,
    };

    /// An attribute from a JSON scalar or array of scalars (strings,
    /// booleans, integers, floats).
    pub fn attribute(key: &str, value: &Value) -> KeyValue {
        KeyValue {
            key: Bytes::from(key.to_owned()),
            value: Some(any(value)),
        }
    }

    fn any(value: &Value) -> AnyValue {
        let value = match value {
            Value::String(text) => Some(Any::StringValue(Bytes::from(text.clone()))),
            Value::Bool(flag) => Some(Any::BoolValue(*flag)),
            Value::Number(n) => n.as_i64().map_or_else(
                || n.as_f64().map(Any::DoubleValue),
                |int| Some(Any::IntValue(int)),
            ),
            Value::Array(items) => Some(Any::ArrayValue(crate::otlp::proto::ArrayValue {
                values: items.iter().map(any).collect(),
            })),
            Value::Object(object) => Some(Any::KvlistValue(crate::otlp::proto::KeyValueList {
                values: object.iter().map(|(k, v)| attribute(k, v)).collect(),
            })),
            Value::Null => None,
        };
        AnyValue { value }
    }

    /// Attributes from `(name, value)` pairs.
    pub fn attributes(pairs: &[(&str, Value)]) -> Vec<KeyValue> {
        pairs.iter().map(|(k, v)| attribute(k, v)).collect()
    }

    /// Nanoseconds since the Unix epoch of `time`.
    pub fn nanos(time: Timestamp) -> u64 {
        u64::try_from(time.as_micros()).unwrap_or_default() * 1_000
    }

    /// A fresh random 16-byte trace id.
    pub fn trace_id() -> [u8; 16] {
        *uuid::Uuid::new_v4().as_bytes()
    }

    /// A fresh random 8-byte span id.
    pub fn span_id() -> [u8; 8] {
        let bytes = uuid::Uuid::new_v4();
        let mut id = [0_u8; 8];
        id.copy_from_slice(&bytes.as_bytes()[..8]);
        id
    }

    /// The run id orrery gives a span (`docs/contracts/data-model.md`
    /// section 3.3).
    pub fn run_id(trace: [u8; 16], span: [u8; 8]) -> RunId {
        let mut bytes = [0_u8; 16];
        bytes[..8].copy_from_slice(&span);
        bytes[8..].copy_from_slice(&trace[8..]);
        RunId::from_bytes(bytes)
    }

    /// The trace id orrery gives a span's trace.
    pub fn trace(trace: [u8; 16]) -> TraceId {
        TraceId::from_bytes(trace)
    }

    /// An ended span named `name`.
    pub fn span(
        trace: [u8; 16],
        span: [u8; 8],
        parent: Option<[u8; 8]>,
        name: &str,
        start: Timestamp,
        end: Option<Timestamp>,
        attributes: Vec<KeyValue>,
    ) -> Span {
        Span {
            trace_id: Bytes::copy_from_slice(&trace),
            span_id: Bytes::copy_from_slice(&span),
            parent_span_id: parent.map_or_else(Bytes::new, |p| Bytes::copy_from_slice(&p)),
            name: Bytes::from(name.to_owned()),
            kind: 1,
            start_time_unix_nano: nanos(start),
            end_time_unix_nano: end.map_or(0, nanos),
            attributes,
            ..Span::default()
        }
    }

    /// A request with `spans` under one resource with `resource`
    /// attributes and one scope.
    pub fn request(resource: Vec<KeyValue>, spans: Vec<Span>) -> ExportTraceServiceRequest {
        ExportTraceServiceRequest {
            resource_spans: vec![ResourceSpans {
                resource: Some(Resource {
                    attributes: resource,
                    dropped_attributes_count: 0,
                }),
                scope_spans: vec![ScopeSpans {
                    scope: Some(InstrumentationScope {
                        name: Bytes::from_static(b"orrery-test"),
                        ..InstrumentationScope::default()
                    }),
                    spans,
                }],
            }],
        }
    }

    /// The protobuf encoding of `request`.
    pub fn encode(request: &ExportTraceServiceRequest) -> Vec<u8> {
        request.encode_to_vec()
    }

    /// A unary gRPC message frame around `message`.
    pub fn grpc_frame(message: &[u8], compressed: bool) -> Vec<u8> {
        let mut frame = Vec::with_capacity(message.len() + 5);
        frame.push(u8::from(compressed));
        frame.extend_from_slice(
            &u32::try_from(message.len())
                .unwrap_or(u32::MAX)
                .to_be_bytes(),
        );
        frame.extend_from_slice(message);
        frame
    }
}
