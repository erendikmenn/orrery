//! The OTLP/JSON encoding of trace requests.
//!
//! OTLP/JSON is the proto3 JSON mapping of [`super::proto`] with OTLP's
//! deviations: trace and span ids are hex strings, enums are numbers
//! (OTLP's rule) and object keys are lowerCamelCase. The decoder follows
//! the OpenTelemetry Collector in what it accepts beyond that, so any
//! exporter the Collector takes works here too:
//!
//! - keys in lowerCamelCase or in their original `snake_case`;
//! - enums as numbers or as their names (`SPAN_KIND_SERVER`);
//! - 64-bit integers as numbers or decimal strings, doubles also as
//!   `"NaN"`, `"Infinity"` and `"-Infinity"`;
//! - unknown keys are ignored, `null` is the default value;
//! - ids as hex (case-insensitive) or, failing that, as base64 (what a
//!   plain proto3 JSON encoder writes).
//!
//! The body is decoded leniently ([`crate::json::parse`]: lone surrogate
//! escapes and invalid UTF-8 become U+FFFD). A body that is not a JSON
//! object, or whose `resourceSpans` is not an array, is refused as a
//! whole. A span with a field of the wrong type is rejected on its own
//! (OTLP partial success), and so are all spans of a resource or scope
//! whose own fields are invalid; every other span is kept.

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use bytes::Bytes;
use serde_json::{Map, Value as Json};

use super::proto::{
    AnyValue, ArrayValue, Event, ExportTraceServiceRequest, InstrumentationScope, KeyValue,
    KeyValueList, Link, Resource, ResourceSpans, ScopeSpans, Span, Status, Value,
};
use crate::error::IngestError;

/// A field of a span, resource or scope that does not hold a value of
/// its type. Names the field, never its value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{field} {problem}")]
pub struct FieldError {
    /// The field (lowerCamelCase).
    pub field: &'static str,
    /// What is wrong with it.
    pub problem: &'static str,
}

impl FieldError {
    const fn new(field: &'static str, problem: &'static str) -> Self {
        Self { field, problem }
    }
}

/// Spans of a JSON request that could not be decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RejectedSpans {
    /// How many spans.
    pub count: usize,
    /// The first invalid field.
    pub error: FieldError,
}

/// A decoded OTLP/JSON request: the spans that decoded, and those that
/// did not.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DecodedJson {
    /// The request without the rejected spans.
    pub request: ExportTraceServiceRequest,
    /// The rejected spans.
    pub rejected: Vec<RejectedSpans>,
    /// The position among the body's spans, rejected ones included, of each
    /// span of `request`, in order.
    pub raw_positions: Vec<u32>,
}

type Result<T> = std::result::Result<T, FieldError>;

/// Decodes an OTLP/JSON `ExportTraceServiceRequest`.
pub fn decode(body: &[u8]) -> std::result::Result<DecodedJson, IngestError> {
    let value =
        crate::json::parse(body).map_err(|_| IngestError::Unreadable("the body is not JSON"))?;
    let Json::Object(object) = value else {
        return Err(IngestError::Unreadable("the body is not a JSON object"));
    };
    let mut decoded = DecodedJson::default();
    let groups = match get(&object, "resourceSpans", "resource_spans") {
        None => return Ok(decoded),
        Some(Json::Array(groups)) => groups,
        Some(_) => return Err(IngestError::Unreadable("resourceSpans is not an array")),
    };
    let mut next = 0_u32;
    for group in groups {
        if let Some(group) = resource_spans(group, &mut decoded, &mut next) {
            decoded.request.resource_spans.push(group);
        }
    }
    Ok(decoded)
}

/// The value of `camel` (or `snake`), unless it is absent or `null`.
fn get<'a>(object: &'a Map<String, Json>, camel: &str, snake: &str) -> Option<&'a Json> {
    object
        .get(camel)
        .or_else(|| object.get(snake))
        .filter(|value| !value.is_null())
}

/// The number of spans a `resourceSpans` or `scopeSpans` entry holds, for
/// counting rejected spans without decoding them.
fn count_spans(value: &Json, nested: bool) -> usize {
    let Some(object) = value.as_object() else {
        return 0;
    };
    if nested {
        match get(object, "scopeSpans", "scope_spans") {
            Some(Json::Array(scopes)) => scopes.iter().map(|s| count_spans(s, false)).sum(),
            _ => 0,
        }
    } else {
        match get(object, "spans", "spans") {
            Some(Json::Array(spans)) => spans.len(),
            _ => 0,
        }
    }
}

fn resource_spans(value: &Json, out: &mut DecodedJson, next: &mut u32) -> Option<ResourceSpans> {
    let decoded = (|| {
        let object = value
            .as_object()
            .ok_or(FieldError::new("resourceSpans", "is not an object"))?;
        let resource = get(object, "resource", "resource")
            .map(resource)
            .transpose()?;
        let scopes = match get(object, "scopeSpans", "scope_spans") {
            None => &[][..],
            Some(Json::Array(scopes)) => scopes.as_slice(),
            Some(_) => return Err(FieldError::new("scopeSpans", "is not an array")),
        };
        Ok((resource, scopes))
    })();
    match decoded {
        Ok((resource, scopes)) => Some(ResourceSpans {
            resource,
            scope_spans: scopes
                .iter()
                .filter_map(|scope| scope_spans(scope, out, next))
                .collect(),
        }),
        Err(error) => {
            let count = count_spans(value, true);
            *next = next.saturating_add(u32::try_from(count).unwrap_or(u32::MAX));
            reject(&mut out.rejected, count, error);
            None
        }
    }
}

fn reject(rejected: &mut Vec<RejectedSpans>, count: usize, error: FieldError) {
    if count > 0 {
        rejected.push(RejectedSpans { count, error });
    }
}

fn resource(value: &Json) -> Result<Resource> {
    let object = value
        .as_object()
        .ok_or(FieldError::new("resource", "is not an object"))?;
    Ok(Resource {
        attributes: attributes(object)?,
        dropped_attributes_count: u32_field(
            object,
            "droppedAttributesCount",
            "dropped_attributes_count",
        )?,
    })
}

fn scope_spans(value: &Json, out: &mut DecodedJson, next: &mut u32) -> Option<ScopeSpans> {
    let decoded = (|| {
        let object = value
            .as_object()
            .ok_or(FieldError::new("scopeSpans", "is not an object"))?;
        let scope = get(object, "scope", "scope").map(scope).transpose()?;
        let spans = match get(object, "spans", "spans") {
            None => &[][..],
            Some(Json::Array(spans)) => spans.as_slice(),
            Some(_) => return Err(FieldError::new("spans", "is not an array")),
        };
        Ok((scope, spans))
    })();
    match decoded {
        Ok((scope, spans)) => {
            let mut kept = Vec::with_capacity(spans.len());
            for value in spans {
                let at = *next;
                *next = next.saturating_add(1);
                match span(value) {
                    Ok(span) => {
                        out.raw_positions.push(at);
                        kept.push(span);
                    }
                    Err(error) => reject(&mut out.rejected, 1, error),
                }
            }
            Some(ScopeSpans { scope, spans: kept })
        }
        Err(error) => {
            let count = count_spans(value, false);
            *next = next.saturating_add(u32::try_from(count).unwrap_or(u32::MAX));
            reject(&mut out.rejected, count, error);
            None
        }
    }
}

fn scope(value: &Json) -> Result<InstrumentationScope> {
    let object = value
        .as_object()
        .ok_or(FieldError::new("scope", "is not an object"))?;
    Ok(InstrumentationScope {
        name: string_field(object, "name", "name")?,
        version: string_field(object, "version", "version")?,
        attributes: attributes(object)?,
        dropped_attributes_count: u32_field(
            object,
            "droppedAttributesCount",
            "dropped_attributes_count",
        )?,
    })
}

fn span(value: &Json) -> Result<Span> {
    let object = value
        .as_object()
        .ok_or(FieldError::new("spans", "is not an object"))?;
    Ok(Span {
        trace_id: id_field(object, "traceId", "trace_id", 16)?,
        span_id: id_field(object, "spanId", "span_id", 8)?,
        trace_state: string_field(object, "traceState", "trace_state")?,
        parent_span_id: id_field(object, "parentSpanId", "parent_span_id", 8)?,
        flags: u32_field(object, "flags", "flags")?,
        name: string_field(object, "name", "name")?,
        kind: enum_field(object, "kind", "kind", SPAN_KINDS)?,
        start_time_unix_nano: u64_field(object, "startTimeUnixNano", "start_time_unix_nano")?,
        end_time_unix_nano: u64_field(object, "endTimeUnixNano", "end_time_unix_nano")?,
        attributes: attributes(object)?,
        dropped_attributes_count: u32_field(
            object,
            "droppedAttributesCount",
            "dropped_attributes_count",
        )?,
        events: list(object, "events", "events", event)?,
        dropped_events_count: u32_field(object, "droppedEventsCount", "dropped_events_count")?,
        links: list(object, "links", "links", link)?,
        dropped_links_count: u32_field(object, "droppedLinksCount", "dropped_links_count")?,
        status: get(object, "status", "status").map(status).transpose()?,
    })
}

fn event(value: &Json) -> Result<Event> {
    let object = value
        .as_object()
        .ok_or(FieldError::new("events", "is not an object"))?;
    Ok(Event {
        time_unix_nano: u64_field(object, "timeUnixNano", "time_unix_nano")?,
        name: string_field(object, "name", "name")?,
        attributes: attributes(object)?,
        dropped_attributes_count: u32_field(
            object,
            "droppedAttributesCount",
            "dropped_attributes_count",
        )?,
    })
}

fn link(value: &Json) -> Result<Link> {
    let object = value
        .as_object()
        .ok_or(FieldError::new("links", "is not an object"))?;
    Ok(Link {
        trace_id: id_field(object, "traceId", "trace_id", 16)?,
        span_id: id_field(object, "spanId", "span_id", 8)?,
        trace_state: string_field(object, "traceState", "trace_state")?,
        attributes: attributes(object)?,
        dropped_attributes_count: u32_field(
            object,
            "droppedAttributesCount",
            "dropped_attributes_count",
        )?,
        flags: u32_field(object, "flags", "flags")?,
    })
}

fn status(value: &Json) -> Result<Status> {
    let object = value
        .as_object()
        .ok_or(FieldError::new("status", "is not an object"))?;
    Ok(Status {
        message: string_field(object, "message", "message")?,
        code: enum_field(object, "code", "code", STATUS_CODES)?,
    })
}

/// `SpanKind` names.
const SPAN_KINDS: &[(&str, i32)] = &[
    ("SPAN_KIND_UNSPECIFIED", 0),
    ("SPAN_KIND_INTERNAL", 1),
    ("SPAN_KIND_SERVER", 2),
    ("SPAN_KIND_CLIENT", 3),
    ("SPAN_KIND_PRODUCER", 4),
    ("SPAN_KIND_CONSUMER", 5),
];

/// `Status.StatusCode` names.
const STATUS_CODES: &[(&str, i32)] = &[
    ("STATUS_CODE_UNSET", 0),
    ("STATUS_CODE_OK", 1),
    ("STATUS_CODE_ERROR", 2),
];

fn list<T>(
    object: &Map<String, Json>,
    camel: &'static str,
    snake: &str,
    item: fn(&Json) -> Result<T>,
) -> Result<Vec<T>> {
    match get(object, camel, snake) {
        None => Ok(Vec::new()),
        Some(Json::Array(items)) => items.iter().map(item).collect(),
        Some(_) => Err(FieldError::new(camel, "is not an array")),
    }
}

fn attributes(object: &Map<String, Json>) -> Result<Vec<KeyValue>> {
    list(object, "attributes", "attributes", key_value)
}

fn key_value(value: &Json) -> Result<KeyValue> {
    let object = value.as_object().ok_or(FieldError::new(
        "attributes",
        "holds an entry that is not an object",
    ))?;
    Ok(KeyValue {
        key: string_field(object, "key", "key")?,
        value: get(object, "value", "value").map(any_value).transpose()?,
    })
}

fn any_value(value: &Json) -> Result<AnyValue> {
    let object = value
        .as_object()
        .ok_or(FieldError::new("value", "is not an object"))?;
    let value = if let Some(text) = get(object, "stringValue", "string_value") {
        Value::StringValue(Bytes::from(
            text.as_str()
                .ok_or(FieldError::new("stringValue", "is not a string"))?
                .to_owned(),
        ))
    } else if let Some(flag) = get(object, "boolValue", "bool_value") {
        Value::BoolValue(
            flag.as_bool()
                .ok_or(FieldError::new("boolValue", "is not a boolean"))?,
        )
    } else if let Some(int) = get(object, "intValue", "int_value") {
        Value::IntValue(
            i64_value(int).ok_or(FieldError::new("intValue", "is not a 64-bit integer"))?,
        )
    } else if let Some(double) = get(object, "doubleValue", "double_value") {
        Value::DoubleValue(
            f64_value(double).ok_or(FieldError::new("doubleValue", "is not a number"))?,
        )
    } else if let Some(array) = get(object, "arrayValue", "array_value") {
        let array = array
            .as_object()
            .ok_or(FieldError::new("arrayValue", "is not an object"))?;
        Value::ArrayValue(ArrayValue {
            values: list(array, "values", "values", any_value)?,
        })
    } else if let Some(kvlist) = get(object, "kvlistValue", "kvlist_value") {
        let kvlist = kvlist
            .as_object()
            .ok_or(FieldError::new("kvlistValue", "is not an object"))?;
        Value::KvlistValue(KeyValueList {
            values: list(kvlist, "values", "values", key_value)?,
        })
    } else if let Some(bytes) = get(object, "bytesValue", "bytes_value") {
        let text = bytes
            .as_str()
            .ok_or(FieldError::new("bytesValue", "is not a string"))?;
        Value::BytesValue(Bytes::from(
            base64(text).ok_or(FieldError::new("bytesValue", "is not base64"))?,
        ))
    } else {
        return Ok(AnyValue { value: None });
    };
    Ok(AnyValue { value: Some(value) })
}

fn string_field(object: &Map<String, Json>, camel: &'static str, snake: &str) -> Result<Bytes> {
    match get(object, camel, snake) {
        None => Ok(Bytes::new()),
        Some(Json::String(text)) => Ok(Bytes::from(text.clone())),
        Some(_) => Err(FieldError::new(camel, "is not a string")),
    }
}

fn u64_field(object: &Map<String, Json>, camel: &'static str, snake: &str) -> Result<u64> {
    get(object, camel, snake).map_or(Ok(0), |value| {
        u64_value(value).ok_or(FieldError::new(camel, "is not an unsigned 64-bit integer"))
    })
}

fn u32_field(object: &Map<String, Json>, camel: &'static str, snake: &str) -> Result<u32> {
    get(object, camel, snake).map_or(Ok(0), |value| {
        u64_value(value)
            .and_then(|n| u32::try_from(n).ok())
            .ok_or(FieldError::new(camel, "is not an unsigned 32-bit integer"))
    })
}

fn enum_field(
    object: &Map<String, Json>,
    camel: &'static str,
    snake: &str,
    names: &[(&str, i32)],
) -> Result<i32> {
    match get(object, camel, snake) {
        None => Ok(0),
        // An unknown name reads as the default, like an unknown number
        // would be kept as is.
        Some(Json::String(name)) if i64_value(&Json::String(name.clone())).is_none() => Ok(names
            .iter()
            .find(|(known, _)| known == name)
            .map_or(0, |(_, number)| *number)),
        Some(value) => i64_value(value)
            .and_then(|n| i32::try_from(n).ok())
            .ok_or(FieldError::new(camel, "is not an enum value")),
    }
}

fn id_field(
    object: &Map<String, Json>,
    camel: &'static str,
    snake: &str,
    len: usize,
) -> Result<Bytes> {
    match get(object, camel, snake) {
        None => Ok(Bytes::new()),
        Some(Json::String(text)) => id(text, len)
            .map(Bytes::from)
            .ok_or(FieldError::new(camel, "is not a hex id")),
        Some(_) => Err(FieldError::new(camel, "is not a string")),
    }
}

/// A trace id as it appears in OTLP/JSON, when `text` is one.
pub(crate) fn trace_id_of(text: &str) -> Option<[u8; 16]> {
    id(text, 16)?.try_into().ok()
}

/// An id of `len` bytes as hex, or (what proto3 JSON encoders write) as
/// base64; the empty string is no id. Other lengths are kept and refused
/// later with the span's other id checks.
fn id(text: &str, len: usize) -> Option<Vec<u8>> {
    if text.is_empty() {
        return Some(Vec::new());
    }
    if text.len() == len * 2 && text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return hex(text);
    }
    base64(text).or_else(|| hex(text))
}

fn hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    text.as_bytes()
        .chunks_exact(2)
        .map(|pair| {
            let digits = std::str::from_utf8(pair).ok()?;
            u8::from_str_radix(digits, 16).ok()
        })
        .collect()
}

fn base64(text: &str) -> Option<Vec<u8>> {
    [STANDARD, URL_SAFE, STANDARD_NO_PAD, URL_SAFE_NO_PAD]
        .iter()
        .find_map(|engine| engine.decode(text).ok())
}

/// The largest integer a double holds exactly (2^53).
const MAX_EXACT_DOUBLE: f64 = 9_007_199_254_740_992.0;

fn u64_value(value: &Json) -> Option<u64> {
    match value {
        Json::Number(number) => number.as_u64().or_else(|| {
            let float = number.as_f64()?;
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            (float >= 0.0 && float.fract() == 0.0 && float <= MAX_EXACT_DOUBLE)
                .then_some(float as u64)
        }),
        Json::String(text) => text.parse().ok(),
        _ => None,
    }
}

fn i64_value(value: &Json) -> Option<i64> {
    match value {
        Json::Number(number) => number.as_i64().or_else(|| {
            let float = number.as_f64()?;
            #[allow(clippy::cast_possible_truncation)]
            (float.fract() == 0.0 && float.abs() <= MAX_EXACT_DOUBLE).then_some(float as i64)
        }),
        Json::String(text) => text.parse().ok(),
        _ => None,
    }
}

fn f64_value(value: &Json) -> Option<f64> {
    match value {
        Json::Number(number) => number.as_f64(),
        Json::String(text) => match text.as_str() {
            "NaN" => Some(f64::NAN),
            "Infinity" => Some(f64::INFINITY),
            "-Infinity" => Some(f64::NEG_INFINITY),
            other => other.parse().ok(),
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn decode_value(value: &Json) -> DecodedJson {
        decode(value.to_string().as_bytes()).unwrap()
    }

    fn one_span(span: &Json) -> std::result::Result<Span, FieldError> {
        let decoded =
            decode_value(&json!({"resourceSpans": [{"scopeSpans": [{"spans": [span]}]}]}));
        match decoded.rejected.first() {
            Some(rejected) => Err(rejected.error),
            None => Ok(decoded.request.resource_spans[0].scope_spans[0].spans[0].clone()),
        }
    }

    #[test]
    fn decodes_every_field_in_camel_and_snake_case() {
        let camel = one_span(&json!({
            "traceId": "5B8EFFF798038103D269B633813FC60C",
            "spanId": "eee19b7ec3c1b174",
            "parentSpanId": "",
            "traceState": "a=b",
            "flags": 257,
            "name": "chat",
            "kind": 3,
            "startTimeUnixNano": "1544712660000000000",
            "endTimeUnixNano": 1_544_712_661_000_000_000_u64,
            "attributes": [
                {"key": "s", "value": {"stringValue": "x"}},
                {"key": "b", "value": {"boolValue": true}},
                {"key": "i", "value": {"intValue": "-7"}},
                {"key": "d", "value": {"doubleValue": "Infinity"}},
                {"key": "a", "value": {"arrayValue": {"values": [{"intValue": 1}]}}},
                {"key": "k", "value": {"kvlistValue": {"values": [{"key": "n", "value": {}}]}}},
                {"key": "y", "value": {"bytesValue": "AQI="}},
                {"key": "none"},
            ],
            "droppedAttributesCount": 1,
            "events": [{"timeUnixNano": "5", "name": "e", "attributes": []}],
            "droppedEventsCount": "2",
            "links": [{"traceId": "5b8efff798038103d269b633813fc60c", "spanId": "eee19b7ec3c1b173", "flags": 1}],
            "droppedLinksCount": 3,
            "status": {"code": "STATUS_CODE_ERROR", "message": "boom"},
            "unknownField": {"ignored": true},
        }))
        .unwrap();
        assert_eq!(camel.trace_id.len(), 16);
        assert_eq!(camel.trace_id[0], 0x5b);
        assert!(camel.parent_span_id.is_empty());
        assert_eq!(camel.kind, 3);
        assert_eq!(camel.flags, 257);
        assert_eq!(camel.start_time_unix_nano, 1_544_712_660_000_000_000);
        assert_eq!(camel.end_time_unix_nano, 1_544_712_661_000_000_000);
        assert_eq!(camel.attributes.len(), 8);
        assert_eq!(
            camel.attributes[2].value,
            Some(AnyValue {
                value: Some(Value::IntValue(-7))
            })
        );
        assert!(matches!(
            camel.attributes[3].value.as_ref().unwrap().value,
            Some(Value::DoubleValue(d)) if d.is_infinite()
        ));
        assert_eq!(
            camel.attributes[6].value.as_ref().unwrap().value,
            Some(Value::BytesValue(Bytes::from_static(&[1, 2])))
        );
        assert_eq!(camel.attributes[7].value, None);
        assert_eq!(
            (
                camel.dropped_attributes_count,
                camel.dropped_events_count,
                camel.dropped_links_count
            ),
            (1, 2, 3)
        );
        assert_eq!(camel.events[0].time_unix_nano, 5);
        assert_eq!(camel.links[0].flags, 1);
        let status = camel.status.clone().unwrap();
        assert_eq!((status.code, &status.message[..]), (2, &b"boom"[..]));

        let snake = one_span(&json!({
            "trace_id": "5b8efff798038103d269b633813fc60c",
            "span_id": "eee19b7ec3c1b174",
            "trace_state": "a=b",
            "flags": 257,
            "name": "chat",
            "kind": "SPAN_KIND_CLIENT",
            "start_time_unix_nano": 1_544_712_660_000_000_000_u64,
            "end_time_unix_nano": "1544712661000000000",
        }))
        .unwrap();
        assert_eq!(snake.trace_id, camel.trace_id);
        assert_eq!(snake.kind, 3);
        assert_eq!(snake.end_time_unix_nano, camel.end_time_unix_nano);
    }

    #[test]
    fn base64_ids_and_nulls_are_accepted() {
        let span = one_span(&json!({
            "traceId": "W47/95gDgQPSabYzgT/GDA==",
            "spanId": "7uGbfsPBsXQ=",
            "parentSpanId": null,
            "name": null,
            "kind": "SPAN_KIND_SOMETHING_NEW",
        }))
        .unwrap();
        assert_eq!(span.trace_id[0], 0x5b);
        assert_eq!(span.span_id.len(), 8);
        assert!(span.parent_span_id.is_empty());
        assert!(span.name.is_empty());
        assert_eq!(span.kind, 0);
    }

    #[test]
    fn a_bad_span_is_rejected_alone() {
        let decoded = decode_value(&json!({"resourceSpans": [{
            "resource": {"attributes": [{"key": "service.name", "value": {"stringValue": "svc"}}]},
            "scopeSpans": [{"scope": {"name": "lib"}, "spans": [
                {"traceId": "not-hex!", "spanId": "eee19b7ec3c1b174"},
                {"traceId": "5b8efff798038103d269b633813fc60c", "spanId": "eee19b7ec3c1b174", "startTimeUnixNano": "soon"},
                {"traceId": "5b8efff798038103d269b633813fc60c", "spanId": "eee19b7ec3c1b174", "attributes": [{"key": "x", "value": {"intValue": 1.5}}]},
                {"traceId": "5b8efff798038103d269b633813fc60c", "spanId": "eee19b7ec3c1b174"},
            ]}],
        }]}));
        let fields: Vec<_> = decoded
            .rejected
            .iter()
            .map(|r| (r.count, r.error.field))
            .collect();
        assert_eq!(
            fields,
            [(1, "traceId"), (1, "startTimeUnixNano"), (1, "intValue")]
        );
        let group = &decoded.request.resource_spans[0];
        assert_eq!(group.scope_spans[0].spans.len(), 1);
        assert_eq!(
            &group.scope_spans[0].scope.as_ref().unwrap().name[..],
            b"lib"
        );
        assert_eq!(group.resource.as_ref().unwrap().attributes.len(), 1);
    }

    #[test]
    fn a_bad_resource_or_scope_rejects_its_spans() {
        let spans = json!([{"traceId": "5b8efff798038103d269b633813fc60c"}, {}]);
        let decoded = decode_value(&json!({"resourceSpans": [
            {"resource": {"attributes": "nope"}, "scopeSpans": [{"spans": spans}, {"spans": [{}]}]},
            {"scopeSpans": [{"scope": {"name": 1}, "spans": spans}, {"spans": [{}]}]},
        ]}));
        assert_eq!(
            decoded.rejected,
            [
                RejectedSpans {
                    count: 3,
                    error: FieldError::new("attributes", "is not an array")
                },
                RejectedSpans {
                    count: 2,
                    error: FieldError::new("name", "is not a string")
                },
            ]
        );
        assert_eq!(decoded.request.resource_spans.len(), 1);
        assert_eq!(decoded.request.resource_spans[0].scope_spans.len(), 1);
    }

    #[test]
    fn unreadable_bodies_fail_as_a_whole() {
        for body in [&b"not json"[..], b"[]", br#"{"resourceSpans": {}}"#] {
            assert!(matches!(decode(body), Err(IngestError::Unreadable(_))));
        }
        assert_eq!(decode(b"{}").unwrap(), DecodedJson::default());
        // A lone surrogate escape (JavaScript) is decoded as U+FFFD.
        let decoded =
            decode(br#"{"resourceSpans":[{"scopeSpans":[{"spans":[{"name":"\ud83d x"}]}]}]}"#)
                .unwrap();
        let name = &decoded.request.resource_spans[0].scope_spans[0].spans[0].name;
        assert_eq!(std::str::from_utf8(name).unwrap(), "\u{FFFD} x");
    }

    #[test]
    fn whole_floats_read_as_integers_within_the_exact_range() {
        assert_eq!(u64_value(&json!(5.0)), Some(5));
        assert_eq!(
            u64_value(&json!(9_007_199_254_740_992.0_f64)),
            Some(1 << 53)
        );
        for bad in [
            json!(5.5),
            json!(-1.0),
            json!(1e300),
            json!(9.1e15_f64 * 2.0),
        ] {
            assert_eq!(u64_value(&bad), None, "{bad}");
        }
        assert_eq!(i64_value(&json!(5.0)), Some(5));
        assert_eq!(i64_value(&json!(-5.0)), Some(-5));
        assert_eq!(
            i64_value(&json!(-9_007_199_254_740_992.0_f64)),
            Some(-(1 << 53))
        );
        for bad in [json!(5.5), json!(1e300), json!(9.1e15_f64 * 2.0)] {
            assert_eq!(i64_value(&bad), None, "{bad}");
        }
    }

    #[test]
    fn enums_read_names_numbers_and_numeric_strings() {
        const NAMES: &[(&str, i32)] = &[("SPAN_KIND_SERVER", 2)];
        let field = |value: Json| {
            enum_field(
                json!({"kind": value}).as_object().unwrap(),
                "kind",
                "kind",
                NAMES,
            )
        };
        assert_eq!(field(json!("SPAN_KIND_SERVER")).unwrap(), 2);
        assert_eq!(field(json!(4)).unwrap(), 4);
        assert_eq!(field(json!("4")).unwrap(), 4);
        // An unknown name reads as the default.
        assert_eq!(field(json!("SPAN_KIND_OTHER")).unwrap(), 0);
        assert!(field(json!(1_i64 << 40)).is_err());
    }

    #[test]
    fn ids_of_the_exact_hex_length_are_hex_and_others_base64() {
        // Eight characters is hex only for a four-byte id.
        assert_eq!(id("abcd1234", 4), Some(vec![0xab, 0xcd, 0x12, 0x34]));
        assert_eq!(id("abcd1234", 8), base64("abcd1234"));
        // The right length but not hex is not hex.
        assert_eq!(id("zzzzzzzz", 4), base64("zzzzzzzz"));
        assert_eq!(id("", 8), Some(Vec::new()));
    }

    #[test]
    fn a_rejected_group_without_spans_is_not_reported() {
        let decoded = decode_value(&json!({"resourceSpans": [{
            "resource": "not an object",
        }]}));
        assert!(decoded.rejected.is_empty(), "{:?}", decoded.rejected.len());
    }
}
