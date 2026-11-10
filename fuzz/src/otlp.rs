//! OTLP messages for the targets: structure-aware generation, the
//! OTLP/JSON encoding of a request, and a neutral view of a decoded request
//! to compare with the reference (prost's `opentelemetry-proto`) types.

use arbitrary::{Result, Unstructured};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use opentelemetry_proto::tonic::collector::trace::v1 as reference;
use opentelemetry_proto::tonic::common::v1 as reference_common;
use orrery_ingest::otlp::proto::{
    AnyValue, ArrayValue, Event, ExportTraceServiceRequest, InstrumentationScope, KeyValue,
    KeyValueList, Link, Resource, ResourceSpans, ScopeSpans, Span, Status, Value, text,
};
use serde_json::{Map, Value as Json, json};

/// Attribute keys the mapping rules read.
const KEYS: &[&str] = &[
    "langsmith.trace.name",
    "langsmith.span.kind",
    "langsmith.metadata.ls_model_name",
    "langsmith.metadata.ls_provider",
    "langsmith.metadata.user",
    "langsmith.trace.session_id",
    "langsmith.trace.session_name",
    "langsmith.reference_example_id",
    "gen_ai.response.model",
    "gen_ai.request.model",
    "gen_ai.provider.name",
    "gen_ai.system",
    "gen_ai.operation.name",
    "gen_ai.prompt",
    "gen_ai.completion",
    "gen_ai.input.messages",
    "gen_ai.output.messages",
    "gen_ai.usage.input_tokens",
    "gen_ai.usage.output_tokens",
    "gen_ai.usage.total_tokens",
    "gen_ai.conversation.id",
    "gen_ai.request.temperature",
    "llm.model_name",
    "llm.provider",
    "llm.invocation_parameters",
    "llm.token_count.prompt",
    "llm.token_count.completion",
    "llm.cost.total",
    "openinference.span.kind",
    "input.value",
    "input.mime_type",
    "output.value",
    "output.mime_type",
    "metadata",
    "session.id",
    "tag.tags",
    "langfuse.observation.usage_details",
    "langfuse.observation.cost_details",
    "langfuse.observation.input",
    "langfuse.observation.metadata",
    "langfuse.trace.metadata",
    "traceloop.entity.name",
    "traceloop.association.properties.user",
    "ai.model.id",
    "ai.operationId",
    "ai.prompt.messages",
    "ai.response.text",
    "ai.usage.tokens",
];

pub fn string(u: &mut Unstructured<'_>) -> Result<String> {
    let text: &str = u.arbitrary()?;
    Ok(text.chars().take(64).collect())
}

fn text_bytes(u: &mut Unstructured<'_>) -> Result<Bytes> {
    Ok(Bytes::from(string(u)?))
}

fn key(u: &mut Unstructured<'_>) -> Result<Bytes> {
    Ok(if u.arbitrary::<bool>()? {
        Bytes::from_static(u.choose(KEYS)?.as_bytes())
    } else {
        text_bytes(u)?
    })
}

fn any_value(u: &mut Unstructured<'_>, depth: u8) -> Result<AnyValue> {
    let choice = u.int_in_range(0..=if depth == 0 { 5_u8 } else { 7 })?;
    let value = match choice {
        0 => None,
        1 => Some(Value::StringValue(text_bytes(u)?)),
        2 => Some(Value::BoolValue(u.arbitrary()?)),
        3 => Some(Value::IntValue(u.arbitrary()?)),
        4 => Some(Value::DoubleValue(u.arbitrary()?)),
        5 => Some(Value::BytesValue(Bytes::from(u.arbitrary::<Vec<u8>>()?))),
        6 => {
            let count = u.int_in_range(0..=3_u8)?;
            let values = (0..count)
                .map(|_| any_value(u, depth - 1))
                .collect::<Result<_>>()?;
            Some(Value::ArrayValue(ArrayValue { values }))
        }
        _ => {
            let values = attributes(u, depth - 1)?;
            Some(Value::KvlistValue(KeyValueList { values }))
        }
    };
    Ok(AnyValue { value })
}

fn attributes(u: &mut Unstructured<'_>, depth: u8) -> Result<Vec<KeyValue>> {
    let count = u.int_in_range(0..=6_u8)?;
    (0..count)
        .map(|_| {
            Ok(KeyValue {
                key: key(u)?,
                value: if u.ratio(1, 16)? {
                    None
                } else {
                    Some(any_value(u, depth)?)
                },
            })
        })
        .collect()
}

fn id<const N: usize>(u: &mut Unstructured<'_>) -> Result<Bytes> {
    let mut id = [0_u8; N];
    u.fill_buffer(&mut id)?;
    id[N - 1] |= 1;
    Ok(Bytes::copy_from_slice(&id))
}

fn span(u: &mut Unstructured<'_>) -> Result<Span> {
    let events = (0..u.int_in_range(0..=2_u8)?)
        .map(|_| {
            Ok(Event {
                time_unix_nano: u.arbitrary()?,
                name: key(u)?,
                attributes: attributes(u, 1)?,
                dropped_attributes_count: u.arbitrary()?,
            })
        })
        .collect::<Result<_>>()?;
    let links = (0..u.int_in_range(0..=2_u8)?)
        .map(|_| {
            Ok(Link {
                trace_id: id::<16>(u)?,
                span_id: id::<8>(u)?,
                trace_state: text_bytes(u)?,
                attributes: attributes(u, 1)?,
                dropped_attributes_count: u.arbitrary()?,
                flags: u.arbitrary()?,
            })
        })
        .collect::<Result<_>>()?;
    Ok(Span {
        trace_id: id::<16>(u)?,
        span_id: id::<8>(u)?,
        trace_state: text_bytes(u)?,
        parent_span_id: if u.arbitrary()? {
            id::<8>(u)?
        } else {
            Bytes::new()
        },
        flags: u.arbitrary()?,
        name: text_bytes(u)?,
        kind: u.int_in_range(0..=5)?,
        start_time_unix_nano: u
            .int_in_range(1_000_000_000_000_000_000..=2_000_000_000_000_000_000)?,
        end_time_unix_nano: u.arbitrary::<u8>()? as u64 * 1_000_000_000 + 2_000_000_000_000_000_000,
        attributes: attributes(u, 2)?,
        dropped_attributes_count: u.arbitrary()?,
        events,
        dropped_events_count: u.arbitrary()?,
        links,
        dropped_links_count: u.arbitrary()?,
        status: if u.arbitrary()? {
            Some(Status {
                message: text_bytes(u)?,
                code: u.int_in_range(0..=2)?,
            })
        } else {
            None
        },
    })
}

/// A request of a few valid spans; every text is valid UTF-8.
pub fn request(u: &mut Unstructured<'_>) -> Result<ExportTraceServiceRequest> {
    let spans = (0..u.int_in_range(1..=3_u8)?)
        .map(|_| span(u))
        .collect::<Result<_>>()?;
    let scope = if u.arbitrary()? {
        Some(InstrumentationScope {
            name: text_bytes(u)?,
            version: text_bytes(u)?,
            attributes: attributes(u, 1)?,
            dropped_attributes_count: u.arbitrary()?,
        })
    } else {
        None
    };
    let resource = if u.arbitrary()? {
        Some(Resource {
            attributes: attributes(u, 1)?,
            dropped_attributes_count: u.arbitrary()?,
        })
    } else {
        None
    };
    Ok(ExportTraceServiceRequest {
        resource_spans: vec![ResourceSpans {
            resource,
            scope_spans: vec![ScopeSpans { scope, spans }],
        }],
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn json_text(bytes: &[u8]) -> Json {
    Json::String(text(bytes).into_owned())
}

fn any_value_json(value: &AnyValue) -> Json {
    match &value.value {
        None => json!({}),
        Some(Value::StringValue(text)) => json!({"stringValue": json_text(text)}),
        Some(Value::BoolValue(flag)) => json!({"boolValue": flag}),
        Some(Value::IntValue(int)) => json!({"intValue": int.to_string()}),
        Some(Value::DoubleValue(double)) => {
            let number = serde_json::Number::from_f64(*double).map_or_else(
                || {
                    Json::String(
                        if double.is_nan() {
                            "NaN"
                        } else if *double > 0.0 {
                            "Infinity"
                        } else {
                            "-Infinity"
                        }
                        .to_owned(),
                    )
                },
                Json::Number,
            );
            json!({"doubleValue": number})
        }
        Some(Value::ArrayValue(array)) => {
            let values: Vec<Json> = array.values.iter().map(any_value_json).collect();
            json!({"arrayValue": {"values": values}})
        }
        Some(Value::KvlistValue(list)) => {
            json!({"kvlistValue": {"values": attributes_json(&list.values)}})
        }
        Some(Value::BytesValue(bytes)) => json!({"bytesValue": STANDARD.encode(bytes)}),
    }
}

fn attributes_json(pairs: &[KeyValue]) -> Vec<Json> {
    pairs
        .iter()
        .map(|pair| {
            let mut object = Map::new();
            object.insert("key".to_owned(), json_text(&pair.key));
            if let Some(value) = &pair.value {
                object.insert("value".to_owned(), any_value_json(value));
            }
            Json::Object(object)
        })
        .collect()
}

fn span_json(span: &Span) -> Json {
    let events: Vec<Json> = span
        .events
        .iter()
        .map(|event| {
            json!({
                "timeUnixNano": event.time_unix_nano.to_string(),
                "name": json_text(&event.name),
                "attributes": attributes_json(&event.attributes),
                "droppedAttributesCount": event.dropped_attributes_count,
            })
        })
        .collect();
    let links: Vec<Json> = span
        .links
        .iter()
        .map(|link| {
            json!({
                "traceId": hex(&link.trace_id),
                "spanId": hex(&link.span_id),
                "traceState": json_text(&link.trace_state),
                "attributes": attributes_json(&link.attributes),
                "droppedAttributesCount": link.dropped_attributes_count,
                "flags": link.flags,
            })
        })
        .collect();
    let mut object = json!({
        "traceId": hex(&span.trace_id),
        "spanId": hex(&span.span_id),
        "traceState": json_text(&span.trace_state),
        "parentSpanId": hex(&span.parent_span_id),
        "flags": span.flags,
        "name": json_text(&span.name),
        "kind": span.kind,
        "startTimeUnixNano": span.start_time_unix_nano.to_string(),
        "endTimeUnixNano": span.end_time_unix_nano.to_string(),
        "attributes": attributes_json(&span.attributes),
        "droppedAttributesCount": span.dropped_attributes_count,
        "events": events,
        "droppedEventsCount": span.dropped_events_count,
        "links": links,
        "droppedLinksCount": span.dropped_links_count,
    });
    if let Some(status) = &span.status {
        object["status"] = json!({"message": json_text(&status.message), "code": status.code});
    }
    object
}

/// `request` in OTLP/JSON, written from the OTLP specification.
pub fn to_json(request: &ExportTraceServiceRequest) -> Json {
    let groups: Vec<Json> = request
        .resource_spans
        .iter()
        .map(|group| {
            let scopes: Vec<Json> = group
                .scope_spans
                .iter()
                .map(|scope_spans| {
                    let spans: Vec<Json> = scope_spans.spans.iter().map(span_json).collect();
                    let mut object = json!({"spans": spans});
                    if let Some(scope) = &scope_spans.scope {
                        object["scope"] = json!({
                            "name": json_text(&scope.name),
                            "version": json_text(&scope.version),
                            "attributes": attributes_json(&scope.attributes),
                            "droppedAttributesCount": scope.dropped_attributes_count,
                        });
                    }
                    object
                })
                .collect();
            let mut object = json!({"scopeSpans": scopes});
            if let Some(resource) = &group.resource {
                object["resource"] = json!({
                    "attributes": attributes_json(&resource.attributes),
                    "droppedAttributesCount": resource.dropped_attributes_count,
                });
            }
            object
        })
        .collect();
    json!({"resourceSpans": groups})
}

/// A double's bits, one NaN for all: OTLP/JSON has a single spelling of it.
fn double_bits(double: f64) -> u64 {
    if double.is_nan() {
        f64::NAN.to_bits()
    } else {
        double.to_bits()
    }
}

/// The fields both decoders read, as JSON, with text as text.
fn ours_value(value: &AnyValue) -> Json {
    match &value.value {
        None => Json::Null,
        Some(Value::StringValue(bytes)) => json!({"s": json_text(bytes)}),
        Some(Value::BoolValue(flag)) => json!({"b": flag}),
        Some(Value::IntValue(int)) => json!({"i": int}),
        Some(Value::DoubleValue(double)) => json!({"d": double_bits(*double)}),
        Some(Value::ArrayValue(array)) => {
            Json::Array(array.values.iter().map(ours_value).collect())
        }
        Some(Value::KvlistValue(list)) => json!({"l": ours_attributes(&list.values)}),
        Some(Value::BytesValue(bytes)) => json!({"x": hex(bytes)}),
    }
}

fn ours_attributes(pairs: &[KeyValue]) -> Json {
    pairs
        .iter()
        .map(|pair| json!([json_text(&pair.key), pair.value.as_ref().map(ours_value)]))
        .collect()
}

/// A decoded request of ours as the neutral view.
pub fn ours_view(request: &ExportTraceServiceRequest) -> Json {
    request
        .resource_spans
        .iter()
        .map(|group| {
            let scopes: Json = group
                .scope_spans
                .iter()
                .map(|scope_spans| {
                    let spans: Json = scope_spans
                        .spans
                        .iter()
                        .map(|span| {
                            let events: Json = span
                                .events
                                .iter()
                                .map(|e| {
                                    json!([
                                        e.time_unix_nano,
                                        json_text(&e.name),
                                        ours_attributes(&e.attributes),
                                        e.dropped_attributes_count
                                    ])
                                })
                                .collect();
                            let links: Json = span
                                .links
                                .iter()
                                .map(|l| {
                                    json!([
                                        hex(&l.trace_id),
                                        hex(&l.span_id),
                                        json_text(&l.trace_state),
                                        ours_attributes(&l.attributes),
                                        l.dropped_attributes_count,
                                        l.flags
                                    ])
                                })
                                .collect();
                            json!([
                                hex(&span.trace_id),
                                hex(&span.span_id),
                                json_text(&span.trace_state),
                                hex(&span.parent_span_id),
                                span.flags,
                                json_text(&span.name),
                                span.kind,
                                span.start_time_unix_nano,
                                span.end_time_unix_nano,
                                ours_attributes(&span.attributes),
                                span.dropped_attributes_count,
                                events,
                                span.dropped_events_count,
                                links,
                                span.dropped_links_count,
                                span.status
                                    .as_ref()
                                    .map(|s| json!([json_text(&s.message), s.code])),
                            ])
                        })
                        .collect();
                    let scope = scope_spans.scope.as_ref().map(|s| {
                        json!([
                            json_text(&s.name),
                            json_text(&s.version),
                            ours_attributes(&s.attributes),
                            s.dropped_attributes_count
                        ])
                    });
                    json!([scope, spans])
                })
                .collect();
            let resource = group
                .resource
                .as_ref()
                .map(|r| json!([ours_attributes(&r.attributes), r.dropped_attributes_count]));
            json!([resource, scopes])
        })
        .collect()
}

/// In a reference view: a value ingest does not read, so the views differ.
pub const UNREAD: &str = "a variant ingest does not read";

fn reference_value(value: &reference_common::AnyValue) -> Json {
    use reference_common::any_value::Value as V;
    match &value.value {
        None => Json::Null,
        Some(V::StringValue(text)) => json!({"s": text}),
        Some(V::BoolValue(flag)) => json!({"b": flag}),
        Some(V::IntValue(int)) => json!({"i": int}),
        Some(V::DoubleValue(double)) => json!({"d": double_bits(*double)}),
        Some(V::ArrayValue(array)) => {
            Json::Array(array.values.iter().map(reference_value).collect())
        }
        Some(V::KvlistValue(list)) => json!({"l": reference_attributes(&list.values)}),
        Some(V::BytesValue(bytes)) => json!({"x": hex(bytes)}),
        // A profiles-only string table index, which ingest skips as an
        // unknown field (`crates/orrery-ingest/src/otlp/proto.rs`).
        Some(_) => Json::String(UNREAD.to_owned()),
    }
}

fn reference_attributes(pairs: &[reference_common::KeyValue]) -> Json {
    pairs
        .iter()
        .map(|pair| json!([pair.key, pair.value.as_ref().map(reference_value)]))
        .collect()
}

/// A request decoded by the reference types as the neutral view.
pub fn reference_view(request: &reference::ExportTraceServiceRequest) -> Json {
    request
        .resource_spans
        .iter()
        .map(|group| {
            let scopes: Json = group
                .scope_spans
                .iter()
                .map(|scope_spans| {
                    let spans: Json = scope_spans
                        .spans
                        .iter()
                        .map(|span| {
                            let events: Json = span
                                .events
                                .iter()
                                .map(|e| {
                                    json!([
                                        e.time_unix_nano,
                                        e.name,
                                        reference_attributes(&e.attributes),
                                        e.dropped_attributes_count
                                    ])
                                })
                                .collect();
                            let links: Json = span
                                .links
                                .iter()
                                .map(|l| {
                                    json!([
                                        hex(&l.trace_id),
                                        hex(&l.span_id),
                                        l.trace_state,
                                        reference_attributes(&l.attributes),
                                        l.dropped_attributes_count,
                                        l.flags
                                    ])
                                })
                                .collect();
                            json!([
                                hex(&span.trace_id),
                                hex(&span.span_id),
                                span.trace_state,
                                hex(&span.parent_span_id),
                                span.flags,
                                span.name,
                                span.kind,
                                span.start_time_unix_nano,
                                span.end_time_unix_nano,
                                reference_attributes(&span.attributes),
                                span.dropped_attributes_count,
                                events,
                                span.dropped_events_count,
                                links,
                                span.dropped_links_count,
                                span.status.as_ref().map(|s| json!([s.message, s.code])),
                            ])
                        })
                        .collect();
                    let scope = scope_spans.scope.as_ref().map(|s| {
                        json!([
                            s.name,
                            s.version,
                            reference_attributes(&s.attributes),
                            s.dropped_attributes_count
                        ])
                    });
                    json!([scope, spans])
                })
                .collect();
            let resource = group.resource.as_ref().map(|r| {
                json!([
                    reference_attributes(&r.attributes),
                    r.dropped_attributes_count
                ])
            });
            json!([resource, scopes])
        })
        .collect()
}
