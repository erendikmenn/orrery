//! F-08: the mapping rules on spans built to collide: for a field several
//! conventions name, the order of `docs/contracts/data-model.md` section 4.1
//! decides, and raw attributes are cut at 8 KiB.

use arbitrary::{Result, Unstructured};
use bytes::Bytes;
use orrery_ingest::otlp::normalize::{MAX_RAW_TEXT_BYTES, NormalizedSpan, normalize};
use orrery_ingest::otlp::proto::{
    AnyValue, ExportTraceServiceRequest, KeyValue, ResourceSpans, ScopeSpans, Span, Value,
};
use orrery_core::run::{Payload, truncate_utf8};
use serde_json::Value as Json;

use crate::otlp;

/// The contract's order for `model` (data model 4.1, the OTLP column).
const MODEL: &[&str] = &[
    "langsmith.metadata.ls_model_name",
    "gen_ai.response.model",
    "gen_ai.request.model",
    "llm.model_name",
    "langfuse.observation.model.name",
];
/// The contract's order for `provider`.
const PROVIDER: &[&str] = &[
    "langsmith.metadata.ls_provider",
    "gen_ai.provider.name",
    "gen_ai.system",
    "llm.provider",
    "llm.system",
];
/// The contract's order for a run's name, before the span's.
const NAME: &[&str] = &["langsmith.trace.name", "traceloop.entity.name"];
/// The first keys of the order for `inputs` that hold plain text.
const INPUTS: &[&str] = &["input.value", "gen_ai.prompt", "langfuse.observation.input"];

fn pair(key: &str, value: String) -> KeyValue {
    KeyValue {
        key: Bytes::copy_from_slice(key.as_bytes()),
        value: Some(AnyValue {
            value: Some(Value::StringValue(Bytes::from(value))),
        }),
    }
}

/// `names` as attributes, each present or not, in an arbitrary order;
/// returns the value of the first present in the order of `names`.
fn collide(
    u: &mut Unstructured<'_>,
    names: &[&str],
    attributes: &mut Vec<KeyValue>,
) -> Result<Option<String>> {
    let mut winner = None;
    for (i, name) in names.iter().enumerate() {
        if u.arbitrary()? {
            let value = format!("{name}-{i}-{}", otlp::string(u)?);
            let value: String = value.chars().filter(|c| *c != '\0').collect();
            winner.get_or_insert_with(|| value.clone());
            attributes.push(pair(name, value));
        }
    }
    Ok(winner)
}

fn walk_strings(value: &Json, check: &mut impl FnMut(&str)) {
    match value {
        Json::String(text) => check(text),
        Json::Array(items) => items.iter().for_each(|v| walk_strings(v, check)),
        Json::Object(map) => map.values().for_each(|v| walk_strings(v, check)),
        _ => {}
    }
}

fn check_raw(span: &NormalizedSpan, long: Option<(&str, &str)>) {
    let Some(text) = &span.fields.attributes else {
        return;
    };
    let raw: Json = orrery_ingest::json::parse(text.as_bytes()).expect("attributes are JSON");
    walk_strings(&raw, &mut |text| {
        assert!(text.len() <= MAX_RAW_TEXT_BYTES, "{} bytes", text.len());
    });
    if let Some((key, value)) = long {
        assert_eq!(
            raw["span"][key].as_str(),
            Some(truncate_utf8(value, MAX_RAW_TEXT_BYTES)),
            "cut on a character boundary"
        );
        let truncated = raw["truncated"]["span"].as_array().expect("truncated keys");
        assert!(truncated.iter().any(|name| name == key));
    }
}

fn payload_text(payload: Option<&Payload>) -> Option<&str> {
    payload.map(|payload| payload.text.as_str())
}

fn collisions(data: &[u8]) -> Result<()> {
    let mut u = Unstructured::new(data);
    let base = otlp::request(&mut u)?;
    let mut span: Span = base.resource_spans[0].scope_spans[0].spans[0].clone();
    let mut attributes = Vec::new();
    let model = collide(&mut u, MODEL, &mut attributes)?;
    let provider = collide(&mut u, PROVIDER, &mut attributes)?;
    let name = collide(&mut u, NAME, &mut attributes)?;
    let input = collide(&mut u, INPUTS, &mut attributes)?;
    let long = if u.arbitrary()? {
        let unit = otlp::string(&mut u)?;
        let unit = if unit.is_empty() { "é".to_owned() } else { unit };
        let value = unit.repeat(MAX_RAW_TEXT_BYTES / unit.len() + 2);
        attributes.push(pair("fuzz.long", value.clone()));
        Some(value)
    } else {
        None
    };
    // The order of the attributes on the wire must not matter.
    let rotate = u.arbitrary::<u8>()? as usize % attributes.len().max(1);
    attributes.rotate_left(rotate);
    span.attributes = attributes;
    let request = ExportTraceServiceRequest {
        resource_spans: vec![ResourceSpans {
            resource: None,
            scope_spans: vec![ScopeSpans { scope: None, spans: vec![span] }],
        }],
    };
    let normalized = normalize(&request);
    let Some(Ok(span)) = normalized.first() else {
        return Ok(());
    };
    if model.is_some() {
        assert_eq!(span.fields.model, model);
    }
    if provider.is_some() {
        assert_eq!(span.fields.provider, provider);
    }
    if name.is_some() {
        assert_eq!(span.fields.name, name);
    }
    if let Some(input) = input {
        let text = payload_text(span.fields.inputs.as_ref()).expect("inputs");
        let payload: Json = orrery_ingest::json::parse(text.as_bytes()).expect("inputs are JSON");
        assert_eq!(payload["input"].as_str(), Some(input.as_str()), "{text}");
    }
    check_raw(span, long.as_deref().map(|value| ("fuzz.long", value)));
    Ok(())
}

fn free_form(data: &[u8]) -> Result<()> {
    let mut u = Unstructured::new(data);
    let request = otlp::request(&mut u)?;
    for span in normalize(&request).iter().flatten() {
        check_raw(span, None);
        for payload in [&span.fields.inputs, &span.fields.outputs, &span.fields.events]
            .into_iter()
            .flatten()
        {
            orrery_ingest::json::parse(payload.text.as_bytes()).expect("a payload is JSON");
        }
    }
    Ok(())
}

pub fn run(data: &[u8]) {
    let _ = collisions(data);
    let _ = free_form(data);
}
