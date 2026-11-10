//! The [`Shape`] of an OTLP protobuf request, read from its wire format
//! without decoding it ([`crate::shape`]): its spans, and the other
//! messages decoding builds (resource and scope spans, key-value pairs,
//! values, events, links, statuses), following the fields of
//! [`super::proto`]. Strings and bytes are slices of the body when
//! decoded, so only messages count. Malformed input counts what came
//! before the malformation (decoding then fails anyway), and nesting
//! deeper than prost's recursion limit is not followed (prost refuses
//! it). Whatever prost skips is skipped here, groups included: a body
//! that hid its spans behind one would be admitted uncounted.

use crate::shape::Shape;

/// prost's recursion limit: decoding refuses messages nested deeper.
const MAX_NESTING: usize = 100;

/// The messages of the OTLP trace request whose fields are messages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Message {
    Request,
    ResourceSpans,
    Resource,
    ScopeSpans,
    Scope,
    Span,
    Event,
    Link,
    Status,
    KeyValue,
    AnyValue,
    ArrayValue,
    KeyValueList,
}

impl Message {
    /// The message type of field `field`, when it holds a message.
    const fn field(self, field: u64) -> Option<Self> {
        match (self, field) {
            (Self::Request, 1) => Some(Self::ResourceSpans),
            (Self::ResourceSpans, 1) => Some(Self::Resource),
            (Self::ResourceSpans, 2) => Some(Self::ScopeSpans),
            (Self::Resource | Self::KeyValueList, 1)
            | (Self::Scope | Self::Event, 3)
            | (Self::Span, 9)
            | (Self::Link, 4) => Some(Self::KeyValue),
            (Self::ScopeSpans, 1) => Some(Self::Scope),
            (Self::ScopeSpans, 2) => Some(Self::Span),
            (Self::Span, 11) => Some(Self::Event),
            (Self::Span, 13) => Some(Self::Link),
            (Self::Span, 15) => Some(Self::Status),
            (Self::KeyValue, 2) | (Self::ArrayValue, 1) => Some(Self::AnyValue),
            (Self::AnyValue, 5) => Some(Self::ArrayValue),
            (Self::AnyValue, 6) => Some(Self::KeyValueList),
            _ => None,
        }
    }
}

/// A varint at the start of `bytes`, and the bytes after it.
fn varint(bytes: &[u8]) -> Option<(u64, &[u8])> {
    let mut value: u64 = 0;
    for (index, &byte) in bytes.iter().enumerate().take(10) {
        value |= u64::from(byte & 0x7f) << (7 * index);
        if byte & 0x80 == 0 {
            return Some((value, bytes.get(index + 1..)?));
        }
    }
    None
}

/// The bytes after the value of a field with wire type `wire` that starts
/// `rest`: what prost skips of an unknown field. Groups are fields too: a
/// request may hold one anywhere, and the messages after it still decode.
fn skip(wire: u64, field: u64, rest: &[u8], depth: usize) -> Option<&[u8]> {
    match wire {
        0 => Some(varint(rest)?.1),
        1 => rest.get(8..),
        5 => rest.get(4..),
        2 => {
            let (length, rest) = varint(rest)?;
            rest.get(usize::try_from(length).ok()?..)
        }
        3 if depth < MAX_NESTING => {
            let mut bytes = rest;
            loop {
                let (key, after) = varint(bytes)?;
                if key & 7 == 4 {
                    return (key >> 3 == field).then_some(after);
                }
                bytes = skip(key & 7, key >> 3, after, depth + 1)?;
            }
        }
        _ => None,
    }
}

/// Counts the messages of `bytes`, a message of type `message` nested
/// `depth` levels deep, into `shape`. `None` on malformed input.
fn count(mut bytes: &[u8], message: Message, depth: usize, shape: &mut Shape) -> Option<()> {
    while !bytes.is_empty() {
        let (key, rest) = varint(bytes)?;
        let field = key >> 3;
        bytes = match key & 7 {
            2 => {
                let (length, rest) = varint(rest)?;
                let length = usize::try_from(length).ok()?;
                let body = rest.get(..length)?;
                if let Some(inner) = message.field(field) {
                    if inner == Message::Span {
                        shape.operations = shape.operations.saturating_add(1);
                    } else {
                        shape.values = shape.values.saturating_add(1);
                    }
                    if depth < MAX_NESTING {
                        count(body, inner, depth + 1, shape)?;
                    }
                }
                rest.get(length..)?
            }
            wire => skip(wire, field, rest, depth)?,
        };
    }
    Some(())
}

/// The shape of an `ExportTraceServiceRequest` in protobuf.
pub fn proto_shape(bytes: &[u8]) -> Shape {
    let mut shape = Shape::default();
    let _ = count(bytes, Message::Request, 0, &mut shape);
    shape
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use prost::Message as _;

    use super::*;
    use crate::otlp::proto::{
        AnyValue, ArrayValue, Event, ExportTraceServiceRequest, KeyValue, Link, ResourceSpans,
        ScopeSpans, Span, Value,
    };

    fn kv(value: Option<Value>) -> KeyValue {
        KeyValue {
            key: Bytes::from_static(b"k"),
            value: Some(AnyValue { value }),
        }
    }

    /// A span after an unknown field of each wire type, groups nested.
    #[test]
    fn spans_behind_unknown_fields_are_counted() {
        let span = |rest: &[u8]| -> Vec<u8> {
            // A ResourceSpans with one ScopeSpans with one empty span.
            let mut bytes = rest.to_vec();
            bytes.extend_from_slice(&[0x0a, 0x04, 0x12, 0x02, 0x12, 0x00]);
            bytes
        };
        for unknown in [
            &b"\x78\x01"[..],                        // 15: varint
            b"\x79\x01\x02\x03\x04\x05\x06\x07\x08", // 15: 64 bits
            b"\x7d\x01\x02\x03\x04",                 // 15: 32 bits
            b"\x7a\x01\x00",                         // 15: bytes
            b"\x7b\x7c",                             // 15: an empty group
            b"\x7b\x78\x01\x73\x74\x7c",             // a group in a group
        ] {
            let body = span(unknown);
            let decoded = ExportTraceServiceRequest::decode(Bytes::from(body.clone())).unwrap();
            assert_eq!(decoded.resource_spans.len(), 1, "{unknown:?}");
            assert_eq!(proto_shape(&body).operations, 1, "{unknown:?}");
        }
    }

    #[test]
    fn malformed_groups_stop_the_count_as_they_stop_decoding() {
        for broken in [&b"\x7b"[..], b"\x7b\x74", b"\x7c"] {
            let mut body = broken.to_vec();
            body.extend_from_slice(&[0x0a, 0x04, 0x12, 0x02, 0x12, 0x00]);
            assert!(ExportTraceServiceRequest::decode(Bytes::from(body.clone())).is_err());
            assert_eq!(proto_shape(&body).operations, 0);
        }
    }

    #[test]
    fn spans_and_messages_are_counted_from_the_wire() {
        let span = Span {
            attributes: vec![
                kv(Some(Value::StringValue(Bytes::from_static(b"v")))),
                kv(Some(Value::ArrayValue(ArrayValue {
                    values: vec![AnyValue { value: None }, AnyValue { value: None }],
                }))),
            ],
            events: vec![Event::default()],
            links: vec![Link::default()],
            ..Span::default()
        };
        let request = ExportTraceServiceRequest {
            resource_spans: vec![ResourceSpans {
                scope_spans: vec![
                    ScopeSpans {
                        spans: vec![span, Span::default()],
                        ..ScopeSpans::default()
                    },
                    ScopeSpans::default(),
                ],
                ..ResourceSpans::default()
            }],
        };
        let bytes = request.encode_to_vec();
        let shape = proto_shape(&bytes);
        assert_eq!(shape.operations, 2);
        // resource spans, two scope spans, two key-values, three values
        // (one holding an array), the array, an event and a link; the
        // empty span and scope spans still count.
        assert!(shape.values >= 11, "{shape:?}");
    }

    #[test]
    fn tiny_spans_cannot_hide_from_the_count() {
        // The 2-byte empty spans of the decompression-ratio attack.
        let request = ExportTraceServiceRequest {
            resource_spans: vec![ResourceSpans {
                scope_spans: vec![ScopeSpans {
                    spans: vec![Span::default(); 10_000],
                    ..ScopeSpans::default()
                }],
                ..ResourceSpans::default()
            }],
        };
        assert_eq!(proto_shape(&request.encode_to_vec()).operations, 10_000);
    }

    #[test]
    fn malformed_input_counts_what_came_first() {
        assert_eq!(proto_shape(b""), Shape::default());
        assert_eq!(proto_shape(b"\xff\xff\xff"), Shape::default());
        // A field whose length runs past the end.
        assert_eq!(proto_shape(b"\x0a\x7f\x00"), Shape::default());
        // Deeply nested arrays stop being followed at prost's limit.
        let mut value = AnyValue { value: None };
        for _ in 0..200 {
            value = AnyValue {
                value: Some(Value::ArrayValue(ArrayValue {
                    values: vec![value],
                })),
            };
        }
        let bytes = KeyValue {
            key: Bytes::new(),
            value: Some(value),
        }
        .encode_to_vec();
        let mut shape = Shape::default();
        assert!(count(&bytes, Message::KeyValue, 0, &mut shape).is_some());
        assert!(shape.values <= 2 * MAX_NESTING + 2, "{shape:?}");
    }

    #[test]
    fn every_message_field_counts_what_it_holds() {
        use crate::otlp::proto::{InstrumentationScope, KeyValueList, Resource, Status};

        // Each kind of message holding a key-value pair of a string.
        let plain = || kv(Some(Value::StringValue(Bytes::from_static(b"v"))));
        let span = Span {
            attributes: vec![
                plain(),
                kv(Some(Value::KvlistValue(KeyValueList {
                    values: vec![plain()],
                }))),
            ],
            events: vec![Event {
                attributes: vec![plain()],
                ..Event::default()
            }],
            links: vec![Link {
                attributes: vec![plain()],
                ..Link::default()
            }],
            status: Some(Status::default()),
            ..Span::default()
        };
        let request = ExportTraceServiceRequest {
            resource_spans: vec![ResourceSpans {
                resource: Some(Resource {
                    attributes: vec![plain()],
                    ..Resource::default()
                }),
                scope_spans: vec![ScopeSpans {
                    scope: Some(InstrumentationScope {
                        attributes: vec![plain()],
                        ..InstrumentationScope::default()
                    }),
                    spans: vec![span],
                }],
            }],
        };
        let shape = proto_shape(&request.encode_to_vec());
        assert_eq!(shape.operations, 1, "{shape:?}");
        // Messages, by level: resource spans 1, its resource 1 + a pair 2,
        // scope spans 1, its scope 1 + a pair 2, the span's plain pair 2, its
        // list pair 2 + the list 1 + its pair 2, an event 1 + a pair 2, a
        // link 1 + a pair 2, the status 1.
        assert_eq!(shape.values, 22, "{shape:?}");
    }

    #[test]
    fn scalar_fields_are_stepped_over() {
        let scalars = Span {
            kind: 3,
            start_time_unix_nano: 1,
            flags: 1,
            ..Span::default()
        };
        let request = ExportTraceServiceRequest {
            resource_spans: vec![ResourceSpans {
                scope_spans: vec![ScopeSpans {
                    spans: vec![scalars, Span::default()],
                    ..ScopeSpans::default()
                }],
                ..ResourceSpans::default()
            }],
        };
        let shape = proto_shape(&request.encode_to_vec());
        // Stepping over the scalars of the first span reaches the second.
        assert_eq!(shape.operations, 2, "{shape:?}");
    }

    #[test]
    fn nesting_is_followed_down_to_the_limit_only() {
        let mut value = AnyValue { value: None };
        for _ in 0..5 {
            value = AnyValue {
                value: Some(Value::ArrayValue(ArrayValue {
                    values: vec![value],
                })),
            };
        }
        let mut shape = Shape::default();
        count(
            &value.encode_to_vec(),
            Message::AnyValue,
            MAX_NESTING - 1,
            &mut shape,
        );
        // The array at the last followed level counts, what it holds is seen
        // and counted once, and nothing inside that is followed.
        assert_eq!(shape.values, 2, "{shape:?}");
    }
}
