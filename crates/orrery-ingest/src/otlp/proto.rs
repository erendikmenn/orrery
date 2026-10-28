//! The OTLP trace messages (`opentelemetry/proto/collector/trace/v1`,
//! `trace/v1`, `common/v1`, `resource/v1`), as far as ingest reads them,
//! and the messages it answers with.
//!
//! The request types mirror the OpenTelemetry protos tag for tag, with
//! one deliberate difference: `string` fields are declared as `bytes`,
//! which has the same wire format (length-delimited). prost refuses a
//! whole message when one `string` holds invalid UTF-8; reading the bytes
//! instead lets ingest decode such text leniently (U+FFFD, like the
//! OpenTelemetry Collector, which does not validate UTF-8 either) and
//! keep the rest of the request. Bytes are sliced from the request buffer
//! without copying. Fields ingest does not use (`schema_url`,
//! `entity_refs`, the profiles-only `*_strindex` fields) are skipped as
//! unknown fields; prost's recursion limit (100 nested messages) bounds
//! deeply nested attribute values.

use std::borrow::Cow;

use bytes::Bytes;

/// Text of a `string` field: borrowed when it is valid UTF-8, else with
/// invalid sequences replaced by U+FFFD.
pub fn text(bytes: &[u8]) -> Cow<'_, str> {
    String::from_utf8_lossy(bytes)
}

/// `ExportTraceServiceRequest`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct ExportTraceServiceRequest {
    /// Spans grouped by the resource that produced them.
    #[prost(message, repeated, tag = "1")]
    pub resource_spans: Vec<ResourceSpans>,
}

/// `ResourceSpans`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct ResourceSpans {
    /// The resource (service, host, SDK).
    #[prost(message, optional, tag = "1")]
    pub resource: Option<Resource>,
    /// Spans grouped by instrumentation scope.
    #[prost(message, repeated, tag = "2")]
    pub scope_spans: Vec<ScopeSpans>,
}

/// `Resource`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct Resource {
    /// Resource attributes.
    #[prost(message, repeated, tag = "1")]
    pub attributes: Vec<KeyValue>,
    /// Attributes the producer dropped.
    #[prost(uint32, tag = "2")]
    pub dropped_attributes_count: u32,
}

/// `ScopeSpans`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct ScopeSpans {
    /// The instrumentation scope (library) that created the spans.
    #[prost(message, optional, tag = "1")]
    pub scope: Option<InstrumentationScope>,
    /// The spans.
    #[prost(message, repeated, tag = "2")]
    pub spans: Vec<Span>,
}

/// `InstrumentationScope`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct InstrumentationScope {
    /// Scope name (`string`).
    #[prost(bytes = "bytes", tag = "1")]
    pub name: Bytes,
    /// Scope version (`string`).
    #[prost(bytes = "bytes", tag = "2")]
    pub version: Bytes,
    /// Scope attributes.
    #[prost(message, repeated, tag = "3")]
    pub attributes: Vec<KeyValue>,
    /// Attributes the producer dropped.
    #[prost(uint32, tag = "4")]
    pub dropped_attributes_count: u32,
}

/// `Span`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct Span {
    /// 16 bytes; all zero is invalid.
    #[prost(bytes = "bytes", tag = "1")]
    pub trace_id: Bytes,
    /// 8 bytes; all zero is invalid.
    #[prost(bytes = "bytes", tag = "2")]
    pub span_id: Bytes,
    /// W3C `tracestate` (`string`).
    #[prost(bytes = "bytes", tag = "3")]
    pub trace_state: Bytes,
    /// 8 bytes, or empty for a root span.
    #[prost(bytes = "bytes", tag = "4")]
    pub parent_span_id: Bytes,
    /// W3C trace flags and the `SpanFlags` context bits.
    #[prost(fixed32, tag = "16")]
    pub flags: u32,
    /// Span name (`string`).
    #[prost(bytes = "bytes", tag = "5")]
    pub name: Bytes,
    /// `SpanKind` (an enum; read as its number).
    #[prost(int32, tag = "6")]
    pub kind: i32,
    /// Start, in nanoseconds since the Unix epoch.
    #[prost(fixed64, tag = "7")]
    pub start_time_unix_nano: u64,
    /// End, in nanoseconds since the Unix epoch; 0 while the span is open.
    #[prost(fixed64, tag = "8")]
    pub end_time_unix_nano: u64,
    /// Span attributes.
    #[prost(message, repeated, tag = "9")]
    pub attributes: Vec<KeyValue>,
    /// Attributes the producer dropped.
    #[prost(uint32, tag = "10")]
    pub dropped_attributes_count: u32,
    /// Span events.
    #[prost(message, repeated, tag = "11")]
    pub events: Vec<Event>,
    /// Events the producer dropped.
    #[prost(uint32, tag = "12")]
    pub dropped_events_count: u32,
    /// Links to other spans.
    #[prost(message, repeated, tag = "13")]
    pub links: Vec<Link>,
    /// Links the producer dropped.
    #[prost(uint32, tag = "14")]
    pub dropped_links_count: u32,
    /// The span's status.
    #[prost(message, optional, tag = "15")]
    pub status: Option<Status>,
}

/// `Span.Event`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct Event {
    /// When it happened, in nanoseconds since the Unix epoch.
    #[prost(fixed64, tag = "1")]
    pub time_unix_nano: u64,
    /// Event name (`string`).
    #[prost(bytes = "bytes", tag = "2")]
    pub name: Bytes,
    /// Event attributes.
    #[prost(message, repeated, tag = "3")]
    pub attributes: Vec<KeyValue>,
    /// Attributes the producer dropped.
    #[prost(uint32, tag = "4")]
    pub dropped_attributes_count: u32,
}

/// `Span.Link`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct Link {
    /// The linked span's trace (16 bytes).
    #[prost(bytes = "bytes", tag = "1")]
    pub trace_id: Bytes,
    /// The linked span (8 bytes).
    #[prost(bytes = "bytes", tag = "2")]
    pub span_id: Bytes,
    /// W3C `tracestate` (`string`).
    #[prost(bytes = "bytes", tag = "3")]
    pub trace_state: Bytes,
    /// Link attributes.
    #[prost(message, repeated, tag = "4")]
    pub attributes: Vec<KeyValue>,
    /// Attributes the producer dropped.
    #[prost(uint32, tag = "5")]
    pub dropped_attributes_count: u32,
    /// W3C trace flags and the `SpanFlags` context bits.
    #[prost(fixed32, tag = "6")]
    pub flags: u32,
}

/// `Status`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct Status {
    /// Description (`string`).
    #[prost(bytes = "bytes", tag = "2")]
    pub message: Bytes,
    /// `StatusCode`: 0 unset, 1 ok, 2 error.
    #[prost(int32, tag = "3")]
    pub code: i32,
}

/// `Status.StatusCode` `STATUS_CODE_ERROR`.
pub const STATUS_CODE_ERROR: i32 = 2;
/// `Status.StatusCode` `STATUS_CODE_OK`.
pub const STATUS_CODE_OK: i32 = 1;

/// `KeyValue`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct KeyValue {
    /// Attribute name (`string`).
    #[prost(bytes = "bytes", tag = "1")]
    pub key: Bytes,
    /// Attribute value.
    #[prost(message, optional, tag = "2")]
    pub value: Option<AnyValue>,
}

/// `AnyValue`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct AnyValue {
    /// The value; `None` is an empty value.
    #[prost(oneof = "Value", tags = "1, 2, 3, 4, 5, 6, 7")]
    pub value: Option<Value>,
}

/// The `AnyValue.value` oneof.
#[derive(Clone, PartialEq, prost::Oneof)]
pub enum Value {
    /// `string_value` (`string`).
    #[prost(bytes = "bytes", tag = "1")]
    StringValue(Bytes),
    /// `bool_value`.
    #[prost(bool, tag = "2")]
    BoolValue(bool),
    /// `int_value`.
    #[prost(int64, tag = "3")]
    IntValue(i64),
    /// `double_value`.
    #[prost(double, tag = "4")]
    DoubleValue(f64),
    /// `array_value`.
    #[prost(message, tag = "5")]
    ArrayValue(ArrayValue),
    /// `kvlist_value`.
    #[prost(message, tag = "6")]
    KvlistValue(KeyValueList),
    /// `bytes_value`.
    #[prost(bytes = "bytes", tag = "7")]
    BytesValue(Bytes),
}

/// `ArrayValue`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct ArrayValue {
    /// The elements.
    #[prost(message, repeated, tag = "1")]
    pub values: Vec<AnyValue>,
}

/// `KeyValueList`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct KeyValueList {
    /// The entries.
    #[prost(message, repeated, tag = "1")]
    pub values: Vec<KeyValue>,
}

/// `ExportTraceServiceResponse`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct ExportTraceServiceResponse {
    /// Set when some spans were rejected.
    #[prost(message, optional, tag = "1")]
    pub partial_success: Option<ExportTracePartialSuccess>,
}

/// `ExportTracePartialSuccess`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct ExportTracePartialSuccess {
    /// Spans that were not stored.
    #[prost(int64, tag = "1")]
    pub rejected_spans: i64,
    /// Why, for the producer's logs.
    #[prost(string, tag = "2")]
    pub error_message: String,
}

/// `google.rpc.Status`, the body of OTLP/HTTP error responses and the
/// `grpc-status-details-bin` of gRPC errors.
#[derive(Clone, PartialEq, prost::Message)]
pub struct RpcStatus {
    /// The gRPC status code.
    #[prost(int32, tag = "1")]
    pub code: i32,
    /// A message without request contents.
    #[prost(string, tag = "2")]
    pub message: String,
    /// Details (`google.protobuf.Any`).
    #[prost(message, repeated, tag = "3")]
    pub details: Vec<ProtoAny>,
}

/// `google.protobuf.Any`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct ProtoAny {
    /// `type.googleapis.com/<message name>`.
    #[prost(string, tag = "1")]
    pub type_url: String,
    /// The encoded message.
    #[prost(bytes = "vec", tag = "2")]
    pub value: Vec<u8>,
}

/// `google.rpc.RetryInfo`: when a gRPC client may retry
/// (`RESOURCE_EXHAUSTED` and `UNAVAILABLE` are retried after it).
#[derive(Clone, PartialEq, prost::Message)]
pub struct RetryInfo {
    /// The delay.
    #[prost(message, optional, tag = "1")]
    pub retry_delay: Option<ProtoDuration>,
}

/// `google.protobuf.Duration`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct ProtoDuration {
    /// Whole seconds.
    #[prost(int64, tag = "1")]
    pub seconds: i64,
    /// Nanoseconds on top.
    #[prost(int32, tag = "2")]
    pub nanos: i32,
}

#[cfg(test)]
mod tests {
    use opentelemetry_proto::tonic::collector::trace::v1 as reference_service;
    use opentelemetry_proto::tonic::common::v1 as reference_common;
    use opentelemetry_proto::tonic::resource::v1 as reference_resource;
    use opentelemetry_proto::tonic::trace::v1 as reference_trace;
    use proptest::prelude::*;
    use prost::Message as _;

    use super::*;

    fn kv(key: &str, value: reference_common::any_value::Value) -> reference_common::KeyValue {
        reference_common::KeyValue {
            key: key.to_owned(),
            value: Some(reference_common::AnyValue { value: Some(value) }),
            ..Default::default()
        }
    }

    /// A request with every field the decoder reads set, encoded by the
    /// OpenTelemetry crate's own types.
    fn reference_request() -> reference_service::ExportTraceServiceRequest {
        use reference_common::any_value::Value as V;
        let attributes = vec![
            kv("s", V::StringValue("été".into())),
            kv("b", V::BoolValue(true)),
            kv("i", V::IntValue(-3)),
            kv("d", V::DoubleValue(0.25)),
            kv(
                "a",
                V::ArrayValue(reference_common::ArrayValue {
                    values: vec![reference_common::AnyValue {
                        value: Some(V::IntValue(1)),
                    }],
                }),
            ),
            kv(
                "k",
                V::KvlistValue(reference_common::KeyValueList {
                    values: vec![kv("n", V::StringValue("x".into()))],
                }),
            ),
            kv("y", V::BytesValue(vec![0, 255])),
        ];
        let span = reference_trace::Span {
            trace_id: vec![1; 16],
            span_id: vec![2; 8],
            trace_state: "a=b".into(),
            parent_span_id: vec![3; 8],
            flags: 0x101,
            name: "chat".into(),
            kind: 3,
            start_time_unix_nano: 1_700_000_000_000_000_000,
            end_time_unix_nano: 1_700_000_001_000_000_000,
            attributes: attributes.clone(),
            dropped_attributes_count: 1,
            events: vec![reference_trace::span::Event {
                time_unix_nano: 5,
                name: "exception".into(),
                attributes: attributes.clone(),
                dropped_attributes_count: 2,
            }],
            dropped_events_count: 3,
            links: vec![reference_trace::span::Link {
                trace_id: vec![4; 16],
                span_id: vec![5; 8],
                trace_state: "c=d".into(),
                attributes: attributes.clone(),
                dropped_attributes_count: 4,
                flags: 1,
            }],
            dropped_links_count: 5,
            status: Some(reference_trace::Status {
                message: "boom".into(),
                code: 2,
            }),
        };
        reference_service::ExportTraceServiceRequest {
            resource_spans: vec![reference_trace::ResourceSpans {
                resource: Some(reference_resource::Resource {
                    attributes: attributes.clone(),
                    dropped_attributes_count: 6,
                    entity_refs: vec![],
                }),
                scope_spans: vec![reference_trace::ScopeSpans {
                    scope: Some(reference_common::InstrumentationScope {
                        name: "lib".into(),
                        version: "1.0".into(),
                        attributes,
                        dropped_attributes_count: 7,
                    }),
                    spans: vec![span],
                    schema_url: "https://opentelemetry.io/schemas/1.37.0".into(),
                }],
                schema_url: "ignored".into(),
            }],
        }
    }

    #[test]
    fn decodes_what_the_reference_types_encode() {
        let encoded = Bytes::from(reference_request().encode_to_vec());
        let request = ExportTraceServiceRequest::decode(encoded.clone()).unwrap();
        let group = &request.resource_spans[0];
        let resource = group.resource.as_ref().unwrap();
        assert_eq!(resource.dropped_attributes_count, 6);
        assert_eq!(resource.attributes.len(), 7);
        let scope_spans = &group.scope_spans[0];
        let scope = scope_spans.scope.as_ref().unwrap();
        assert_eq!(
            (&scope.name[..], &scope.version[..]),
            (&b"lib"[..], &b"1.0"[..])
        );
        assert_eq!(scope.dropped_attributes_count, 7);
        let span = &scope_spans.spans[0];
        assert_eq!(&span.trace_id[..], &[1; 16]);
        assert_eq!(&span.span_id[..], &[2; 8]);
        assert_eq!(&span.parent_span_id[..], &[3; 8]);
        assert_eq!(&span.trace_state[..], b"a=b");
        assert_eq!((span.flags, span.kind), (0x101, 3));
        assert_eq!(span.start_time_unix_nano, 1_700_000_000_000_000_000);
        assert_eq!(span.end_time_unix_nano, 1_700_000_001_000_000_000);
        assert_eq!(
            (
                span.dropped_attributes_count,
                span.dropped_events_count,
                span.dropped_links_count
            ),
            (1, 3, 5)
        );
        assert_eq!(&text(&span.name), "chat");
        let values: Vec<_> = span
            .attributes
            .iter()
            .map(|kv| kv.value.clone().unwrap().value.unwrap())
            .collect();
        assert_eq!(values[0], Value::StringValue(Bytes::from("été")));
        assert_eq!(values[1], Value::BoolValue(true));
        assert_eq!(values[2], Value::IntValue(-3));
        assert_eq!(values[3], Value::DoubleValue(0.25));
        assert!(matches!(&values[4], Value::ArrayValue(a) if a.values.len() == 1));
        assert!(matches!(&values[5], Value::KvlistValue(l) if &l.values[0].key[..] == b"n"));
        assert_eq!(values[6], Value::BytesValue(Bytes::from_static(&[0, 255])));
        let event = &span.events[0];
        assert_eq!(
            (event.time_unix_nano, event.dropped_attributes_count),
            (5, 2)
        );
        assert_eq!(&event.name[..], b"exception");
        let link = &span.links[0];
        assert_eq!(
            (&link.trace_id[..], &link.span_id[..]),
            (&[4; 16][..], &[5; 8][..])
        );
        assert_eq!((link.flags, link.dropped_attributes_count), (1, 4));
        assert_eq!(&link.trace_state[..], b"c=d");
        let status = span.status.as_ref().unwrap();
        assert_eq!((status.code, &status.message[..]), (2, &b"boom"[..]));

        // Re-encoded, the request decodes in the reference types to the
        // same spans (without the fields ingest skips).
        let back = reference_service::ExportTraceServiceRequest::decode(
            request.encode_to_vec().as_slice(),
        )
        .unwrap();
        let mut expected = reference_request();
        expected.resource_spans[0].schema_url.clear();
        expected.resource_spans[0].scope_spans[0].schema_url.clear();
        assert_eq!(back, expected);
    }

    #[test]
    fn invalid_utf8_keeps_the_request() {
        let mut request = reference_request();
        request.resource_spans[0].scope_spans[0].spans[0].name = "x".into();
        let mut bytes = request.encode_to_vec();
        // Turn the span name "x" into an invalid UTF-8 byte.
        let position = bytes.windows(3).position(|w| w == [0x2a, 1, b'x']).unwrap();
        bytes[position + 2] = 0xff;
        assert!(reference_service::ExportTraceServiceRequest::decode(bytes.as_slice()).is_err());
        let request = ExportTraceServiceRequest::decode(Bytes::from(bytes)).unwrap();
        let span = &request.resource_spans[0].scope_spans[0].spans[0];
        assert_eq!(text(&span.name), "\u{FFFD}");
    }

    #[test]
    fn responses_encode_as_the_reference_types_read_them() {
        let response = ExportTraceServiceResponse {
            partial_success: Some(ExportTracePartialSuccess {
                rejected_spans: 2,
                error_message: "2 spans rejected".into(),
            }),
        };
        let back = reference_service::ExportTraceServiceResponse::decode(
            response.encode_to_vec().as_slice(),
        )
        .unwrap();
        let partial = back.partial_success.unwrap();
        assert_eq!(
            (partial.rejected_spans, partial.error_message.as_str()),
            (2, "2 spans rejected")
        );
    }

    proptest! {
        #[test]
        fn arbitrary_bytes_never_panic(bytes in proptest::collection::vec(any::<u8>(), 0..512)) {
            let _ = ExportTraceServiceRequest::decode(Bytes::from(bytes));
        }
    }

    #[test]
    fn deep_nesting_is_refused() {
        // 200 nested array values exceed prost's recursion limit.
        let mut value = AnyValue {
            value: Some(Value::IntValue(1)),
        };
        for _ in 0..200 {
            value = AnyValue {
                value: Some(Value::ArrayValue(ArrayValue {
                    values: vec![value],
                })),
            };
        }
        let span = Span {
            attributes: vec![KeyValue {
                key: Bytes::from_static(b"deep"),
                value: Some(value),
            }],
            ..Span::default()
        };
        let request = ExportTraceServiceRequest {
            resource_spans: vec![ResourceSpans {
                resource: None,
                scope_spans: vec![ScopeSpans {
                    scope: None,
                    spans: vec![span],
                }],
            }],
        };
        assert!(ExportTraceServiceRequest::decode(Bytes::from(request.encode_to_vec())).is_err());
    }
}
