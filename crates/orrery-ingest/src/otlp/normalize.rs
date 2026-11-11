//! From OTLP spans to the fields of run events
//! (`docs/contracts/data-model.md` sections 3.3, 4 and 9; mapping rules
//! version [`super::MAPPING_RULES`]).
//!
//! Every span becomes one event of its run: an `end` event carrying every
//! field when the span ended, a `start` event when it is still open
//! (`end_time_unix_nano` 0, which an in-progress exporter sends). Its ids
//! follow the deterministic OpenTelemetry id mapping, its fields the rules of the data
//! model, which take the first present attribute of each convention
//! (LangSmith, OpenInference, the `gen_ai` conventions, Langfuse, Traceloop).
//! The raw attributes of the span, its resource and its scope are always
//! kept, with string values cut to [`MAX_RAW_TEXT_BYTES`] (the request in
//! the archive keeps them whole). A span whose ids are invalid, or whose
//! project attributes cannot name a project, is rejected on its own.

use orrery_core::ids::{ExampleId, OtelSpanId, OtelTraceId, ProjectId, RunId, TraceId};
use orrery_core::run::{
    EventKind, InferredRunType, OFFLOAD_PREVIEW_BYTES, Payload, RunFields, RunType,
    classify_otlp_run_type, metadata_index, truncate_utf8,
};
use orrery_core::thread::{thread_id_from_metadata, thread_id_from_otel};
use orrery_core::time::Timestamp;
use orrery_core::usage::{ExtractedUsage, ProfileCounts, usage_from_otel_profiled};
use serde_json::{Map, Value as Json};

use super::messages::{self, EventView, parse_text};
use super::metadata;
use super::profile::{self, Producer};
use super::proto::{
    self, ExportTraceServiceRequest, InstrumentationScope, Resource, STATUS_CODE_ERROR, Span,
};
use super::redact::{Redactions, SpanRedaction};
use super::value::{Attributes, to_object};
use crate::error::RejectReason;
use crate::json::canonical;
use crate::langsmith::op::MAX_PROJECT_NAME_BYTES;

/// String values of the raw attributes are cut to this many bytes.
pub const MAX_RAW_TEXT_BYTES: usize = OFFLOAD_PREVIEW_BYTES;

/// The attributes naming a run's name, in order (`langfuse.trace.name`
/// counts only on root spans; the span name comes last).
const NAME_ATTRIBUTES: &[&str] = &["langsmith.trace.name", "traceloop.entity.name"];
/// The model attributes, in order.
const MODEL_ATTRIBUTES: &[&str] = &[
    "langsmith.metadata.ls_model_name",
    "gen_ai.response.model",
    "gen_ai.request.model",
    "llm.model_name",
    "langfuse.observation.model.name",
];
/// The Vercel AI SDK's model attributes, after [`MODEL_ATTRIBUTES`], on its
/// model calls only: the operations around them name the model too.
const AI_SDK_MODEL_ATTRIBUTES: &[&str] = &["ai.response.model", "ai.model.id"];
/// The provider attributes, in order.
const PROVIDER_ATTRIBUTES: &[&str] = &[
    "langsmith.metadata.ls_provider",
    "gen_ai.provider.name",
    "gen_ai.system",
    "llm.provider",
    "llm.system",
];
/// The Vercel AI SDK's provider attribute, like [`AI_SDK_MODEL_ATTRIBUTES`].
const AI_SDK_PROVIDER_ATTRIBUTES: &[&str] = &["ai.model.provider"];
/// Invocation parameters as one JSON object, in order; otherwise the
/// `gen_ai.request.*` attributes (without the model) are collected.
const INVOCATION_ATTRIBUTES: &[&str] = &[
    "llm.invocation_parameters",
    "langfuse.observation.model.parameters",
];
/// The attributes naming the dataset example of an experiment run.
const EXAMPLE_ATTRIBUTES: &[&str] = &[
    "langsmith.reference_example_id",
    "orrery.reference_example_id",
];
/// The span attribute naming the project by id, then by name.
const SESSION_ID_ATTRIBUTE: &str = "langsmith.trace.session_id";
const SESSION_NAME_ATTRIBUTE: &str = "langsmith.trace.session_name";
/// The resource attributes naming the project, in order.
const RESOURCE_PROJECT_ATTRIBUTES: &[&str] = &["langsmith.project", "orrery.project"];

/// The project a span names (`docs/contracts/data-model.md` section 3.1).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SpanProject {
    /// `langsmith.trace.session_id`.
    pub session_id: Option<ProjectId>,
    /// `langsmith.trace.session_name`.
    pub session_name: Option<String>,
    /// The resource's `langsmith.project` or `orrery.project`.
    pub resource_project: Option<String>,
}

/// A span as a run event, before its project is resolved.
#[derive(Clone, Debug, PartialEq)]
pub struct NormalizedSpan {
    /// The trace.
    pub trace_id: TraceId,
    /// The run.
    pub run_id: RunId,
    /// The run's start time.
    pub start_time: Timestamp,
    /// `end` for an ended span, `start` for an open one.
    pub kind: EventKind,
    /// The project it names.
    pub project: SpanProject,
    /// The fields its event provides.
    pub fields: RunFields,
    /// The span reports a token count and reached the last run-type rule,
    /// `chain` (mapping rules 7 on, `docs/contracts/data-model.md` section
    /// 4.2 rule 8).
    pub unmapped_usage: bool,
}

/// A span that cannot be stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RejectedSpan {
    /// Why.
    pub reason: RejectReason,
    /// What is wrong, without values.
    pub detail: &'static str,
    /// Its run, when its ids are valid.
    pub run_id: Option<RunId>,
}

impl RejectedSpan {
    const fn new(reason: RejectReason, detail: &'static str, run_id: Option<RunId>) -> Self {
        Self {
            reason,
            detail,
            run_id,
        }
    }
}

/// Every attribute name the mapping reads for routing, example links,
/// model, provider and usage: the `reserved` list of
/// `docs/contracts/identity-attributes-v1.json` must equal these.
#[cfg(test)]
pub(super) fn reserved_mapping_names() -> std::collections::BTreeSet<&'static str> {
    use orrery_core::usage::otel_names as usage;
    let mut names: Vec<&'static str> = Vec::new();
    names.extend_from_slice(&[SESSION_ID_ATTRIBUTE, SESSION_NAME_ATTRIBUTE]);
    names.extend_from_slice(RESOURCE_PROJECT_ATTRIBUTES);
    names.extend_from_slice(EXAMPLE_ATTRIBUTES);
    names.extend_from_slice(MODEL_ATTRIBUTES);
    names.extend_from_slice(AI_SDK_MODEL_ATTRIBUTES);
    names.extend_from_slice(PROVIDER_ATTRIBUTES);
    names.extend_from_slice(AI_SDK_PROVIDER_ATTRIBUTES);
    names.extend_from_slice(&usage::INPUT_TOKENS);
    names.extend_from_slice(&usage::OUTPUT_TOKENS);
    names.extend_from_slice(&usage::TOTAL_TOKENS);
    names.extend_from_slice(&usage::CACHE_READ_TOKENS);
    names.extend_from_slice(&usage::CACHE_WRITE_TOKENS);
    names.extend_from_slice(&usage::AUDIO_INPUT_TOKENS);
    names.extend_from_slice(&usage::REASONING_TOKENS);
    names.extend_from_slice(&usage::AUDIO_OUTPUT_TOKENS);
    names.extend_from_slice(&usage::INPUT_COST);
    names.extend_from_slice(&usage::OUTPUT_COST);
    names.extend_from_slice(&usage::TOTAL_COST);
    names.push(usage::LANGFUSE_USAGE);
    names.push(usage::LANGFUSE_COST);
    names.into_iter().collect()
}

/// What every span of a resource shares.
struct ResourceContext {
    attributes: Map<String, Json>,
    truncated: Vec<String>,
    /// The keys redaction removed.
    redacted: Vec<String>,
    dropped: u32,
    project: Result<Option<String>, RejectedSpan>,
}

impl ResourceContext {
    fn new(resource: Option<&Resource>, redacted: Vec<String>) -> Self {
        let pairs = resource.map_or(&[][..], |r| r.attributes.as_slice());
        let lookup = Attributes::new(pairs);
        let project = RESOURCE_PROJECT_ATTRIBUTES
            .iter()
            .find_map(|name| lookup.get(name))
            .map_or(Ok(None), |value| {
                project_name(value, "invalid resource project attribute").map(Some)
            })
            .map(Option::flatten);
        let mut attributes = to_object(pairs);
        let truncated = truncate_object(&mut attributes);
        Self {
            attributes,
            truncated,
            redacted,
            dropped: resource.map_or(0, |r| r.dropped_attributes_count),
            project,
        }
    }
}

/// What every span of a scope shares: its name and its raw form.
struct ScopeContext {
    /// The instrumentation scope's name, which a producer profile may read.
    name: String,
    json: Map<String, Json>,
    truncated: Vec<String>,
    /// The keys redaction removed.
    redacted: Vec<String>,
}

impl ScopeContext {
    fn new(scope: Option<&InstrumentationScope>, redacted: Vec<String>) -> Self {
        let mut json = Map::new();
        let mut truncated = Vec::new();
        if let Some(scope) = scope {
            for (key, value) in [("name", &scope.name), ("version", &scope.version)] {
                if !value.is_empty() {
                    json.insert(
                        key.to_owned(),
                        Json::String(proto::text(value).into_owned()),
                    );
                }
            }
            if !scope.attributes.is_empty() {
                let mut attributes = to_object(&scope.attributes);
                truncated = truncate_object(&mut attributes);
                json.insert("attributes".to_owned(), Json::Object(attributes));
            }
            if scope.dropped_attributes_count > 0 {
                json.insert(
                    "dropped_attributes".to_owned(),
                    Json::from(scope.dropped_attributes_count),
                );
            }
        }
        Self {
            name: scope.map_or_else(String::new, |scope| proto::text(&scope.name).into_owned()),
            json,
            truncated,
            redacted,
        }
    }
}

/// Every span of `request`, in order, as a run event or a rejection.
pub fn normalize(request: &ExportTraceServiceRequest) -> Vec<Result<NormalizedSpan, RejectedSpan>> {
    normalize_redacted(request, &Redactions::default())
}

/// Like [`normalize`], for a request [`redact`](super::redact::redact)
/// already ran on: each span lists what was removed under
/// `attributes.redacted`.
pub fn normalize_redacted(
    request: &ExportTraceServiceRequest,
    redactions: &Redactions,
) -> Vec<Result<NormalizedSpan, RejectedSpan>> {
    let mut spans = Vec::new();
    for (g, group) in request.resource_spans.iter().enumerate() {
        let resource_keys = redactions.at(g, 0, 0).0.unwrap_or_default().to_vec();
        let resource = ResourceContext::new(group.resource.as_ref(), resource_keys);
        for (s, scope_spans) in group.scope_spans.iter().enumerate() {
            let scope_keys = redactions.at(g, s, 0).1.unwrap_or_default().to_vec();
            let scope = ScopeContext::new(scope_spans.scope.as_ref(), scope_keys);
            for (i, span) in scope_spans.spans.iter().enumerate() {
                let redacted = redactions.at(g, s, i).2.cloned().unwrap_or_default();
                spans.push(normalize_span(span, &resource, &scope, &redacted));
            }
        }
    }
    spans
}

/// The ids of a span: its trace, run and parent run.
fn ids(span: &Span) -> Result<(TraceId, RunId, Option<RunId>), RejectedSpan> {
    let otel_trace = OtelTraceId::from_slice(&span.trace_id)
        .map_err(|_| RejectedSpan::new(RejectReason::InvalidId, "invalid trace id", None))?;
    let otel_span = OtelSpanId::from_slice(&span.span_id)
        .map_err(|_| RejectedSpan::new(RejectReason::InvalidId, "invalid span id", None))?;
    let run_id = RunId::from_otel(otel_span, otel_trace);
    let parent = match span.parent_span_id.len() {
        0 => None,
        8 => OtelSpanId::from_slice(&span.parent_span_id)
            .ok()
            .map(|parent| RunId::from_otel(parent, otel_trace)),
        _ => {
            return Err(RejectedSpan::new(
                RejectReason::InvalidId,
                "invalid parent span id",
                Some(run_id),
            ));
        }
    };
    Ok((TraceId::from_otel(otel_trace), run_id, parent))
}

/// A project name from an attribute value: a string of at most 1,024
/// bytes without NUL; an empty one names no project.
fn project_name(value: &Json, problem: &'static str) -> Result<Option<String>, RejectedSpan> {
    let reject = || RejectedSpan::new(RejectReason::InvalidField, problem, None);
    let name = value.as_str().ok_or_else(reject)?;
    if name.is_empty() {
        return Ok(None);
    }
    if name.len() > MAX_PROJECT_NAME_BYTES || name.contains('\0') {
        return Err(reject());
    }
    Ok(Some(name.to_owned()))
}

fn project(
    attributes: &Attributes,
    resource: &ResourceContext,
    run_id: RunId,
) -> Result<SpanProject, RejectedSpan> {
    let with_run = |rejected: RejectedSpan| RejectedSpan {
        run_id: Some(run_id),
        ..rejected
    };
    let invalid_id = || {
        RejectedSpan::new(
            RejectReason::InvalidField,
            "invalid langsmith.trace.session_id",
            Some(run_id),
        )
    };
    let session_id = match attributes.get(SESSION_ID_ATTRIBUTE) {
        None | Some(Json::Null) => None,
        Some(Json::String(text)) if text.trim().is_empty() => None,
        Some(Json::String(text)) => {
            Some(text.trim().parse::<ProjectId>().map_err(|_| invalid_id())?)
        }
        Some(_) => return Err(invalid_id()),
    };
    let session_name = attributes
        .get(SESSION_NAME_ATTRIBUTE)
        .map_or(Ok(None), |value| {
            project_name(value, "invalid langsmith.trace.session_name")
        })
        .map_err(with_run)?;
    let resource_project = resource.project.clone().map_err(with_run)?;
    Ok(SpanProject {
        session_id,
        session_name,
        resource_project,
    })
}

/// Cuts every string in `value` longer than [`MAX_RAW_TEXT_BYTES`] on a
/// character boundary; whether any was cut.
fn truncate(value: &mut Json) -> bool {
    match value {
        Json::String(text) if text.len() > MAX_RAW_TEXT_BYTES => {
            let cut = truncate_utf8(text, MAX_RAW_TEXT_BYTES).len();
            text.truncate(cut);
            true
        }
        Json::Array(items) => items
            .iter_mut()
            .fold(false, |cut, item| truncate(item) | cut),
        Json::Object(object) => object
            .values_mut()
            .fold(false, |cut, item| truncate(item) | cut),
        _ => false,
    }
}

/// Truncates the values of `object`; the keys whose values were cut.
fn truncate_object(object: &mut Map<String, Json>) -> Vec<String> {
    object
        .iter_mut()
        .filter_map(|(key, value)| truncate(value).then(|| key.clone()))
        .collect()
}

fn span_kind(kind: i32) -> Json {
    Json::String(
        match kind {
            0 => "unspecified",
            1 => "internal",
            2 => "server",
            3 => "client",
            4 => "producer",
            5 => "consumer",
            other => return Json::String(other.to_string()),
        }
        .to_owned(),
    )
}

/// The `attributes` column: the raw span, resource and scope attributes
/// and what else the span carries that no field holds.
fn raw_attributes(
    span: &Span,
    resource: &ResourceContext,
    scope: &ScopeContext,
    redacted: &SpanRedaction,
) -> String {
    let mut object = Map::new();
    let mut span_attributes = to_object(&span.attributes);
    let span_truncated = truncate_object(&mut span_attributes);
    if !span_attributes.is_empty() {
        object.insert("span".to_owned(), Json::Object(span_attributes));
    }
    if !resource.attributes.is_empty() {
        object.insert(
            "resource".to_owned(),
            Json::Object(resource.attributes.clone()),
        );
    }
    if !scope.json.is_empty() {
        object.insert("scope".to_owned(), Json::Object(scope.json.clone()));
    }
    object.insert("kind".to_owned(), span_kind(span.kind));
    if !span.trace_state.is_empty() {
        object.insert(
            "trace_state".to_owned(),
            Json::String(proto::text(&span.trace_state).into_owned()),
        );
    }
    if span.flags != 0 {
        object.insert("flags".to_owned(), Json::from(span.flags));
    }
    if let Some(status) = span
        .status
        .as_ref()
        .filter(|s| s.code != 0 || !s.message.is_empty())
    {
        let code = match status.code {
            0 => Json::String("unset".to_owned()),
            1 => Json::String("ok".to_owned()),
            2 => Json::String("error".to_owned()),
            other => Json::String(other.to_string()),
        };
        let mut json = Map::new();
        json.insert("code".to_owned(), code);
        if !status.message.is_empty() {
            json.insert(
                "message".to_owned(),
                Json::String(proto::text(&status.message).into_owned()),
            );
        }
        object.insert("status".to_owned(), Json::Object(json));
    }
    let mut dropped = Map::new();
    for (key, count) in [
        ("attributes", span.dropped_attributes_count),
        ("events", span.dropped_events_count),
        ("links", span.dropped_links_count),
        ("resource_attributes", resource.dropped),
    ] {
        if count > 0 {
            dropped.insert(key.to_owned(), Json::from(count));
        }
    }
    if !dropped.is_empty() {
        object.insert("dropped".to_owned(), Json::Object(dropped));
    }
    let mut truncated = Map::new();
    for (section, keys) in [
        ("span", span_truncated),
        ("resource", resource.truncated.clone()),
        ("scope", scope.truncated.clone()),
    ] {
        if !keys.is_empty() {
            truncated.insert(
                section.to_owned(),
                Json::Array(keys.into_iter().map(Json::String).collect()),
            );
        }
    }
    if !truncated.is_empty() {
        object.insert("truncated".to_owned(), Json::Object(truncated));
    }
    let mut listed = Map::new();
    for (section, keys) in [
        ("span", &redacted.span),
        ("resource", &resource.redacted),
        ("scope", &scope.redacted),
        ("events", &redacted.events),
        ("links", &redacted.links),
    ] {
        if !keys.is_empty() {
            listed.insert(
                section.to_owned(),
                Json::Array(keys.iter().cloned().map(Json::String).collect()),
            );
        }
    }
    if !listed.is_empty() {
        object.insert("redacted".to_owned(), Json::Object(listed));
    }
    canonical(&Json::Object(object))
}

/// The error of a span whose status is `ERROR`: the status message, else
/// `"<exception.type>: <exception.message>"` of its last `exception`
/// event, else `"error"`.
fn error(span: &Span, events: &[(String, Attributes)]) -> Option<String> {
    let status = span
        .status
        .as_ref()
        .filter(|s| s.code == STATUS_CODE_ERROR)?;
    if !status.message.is_empty() {
        return Some(proto::text(&status.message).into_owned());
    }
    let exception = events
        .iter()
        .rev()
        .find(|(name, _)| name == "exception")
        .map(|(_, attributes)| {
            match (
                attributes.str("exception.type"),
                attributes.str("exception.message"),
            ) {
                (Some(kind), Some(message)) => format!("{kind}: {message}"),
                (Some(text), None) | (None, Some(text)) => text.to_owned(),
                (None, None) => "error".to_owned(),
            }
        });
    Some(exception.unwrap_or_else(|| "error".to_owned()))
}

/// The `events` payload: `[{"name", "time", "kwargs"}]`.
fn events_json(span: &Span, events: &[(String, Attributes)]) -> Option<Json> {
    if span.events.is_empty() {
        return None;
    }
    let items = span
        .events
        .iter()
        .zip(events)
        .map(|(event, (name, _))| {
            let mut item = Map::new();
            item.insert("name".to_owned(), Json::String(name.clone()));
            item.insert(
                "time".to_owned(),
                Json::String(Timestamp::from_unix_nanos(event.time_unix_nano).to_rfc3339()),
            );
            item.insert(
                "kwargs".to_owned(),
                Json::Object(to_object(&event.attributes)),
            );
            Json::Object(item)
        })
        .collect();
    Some(Json::Array(items))
}

/// The `links` column: `[{"trace_id", "run_id", "attributes"}]` with the
/// run ids mapped like spans; links with invalid ids are left out.
fn links_json(span: &Span) -> Option<String> {
    let links: Vec<Json> = span
        .links
        .iter()
        .filter_map(|link| {
            let trace = OtelTraceId::from_slice(&link.trace_id).ok()?;
            let span = OtelSpanId::from_slice(&link.span_id).ok()?;
            let mut attributes = to_object(&link.attributes);
            truncate_object(&mut attributes);
            let mut item = Map::new();
            item.insert(
                "trace_id".to_owned(),
                Json::String(TraceId::from_otel(trace).to_string()),
            );
            item.insert(
                "run_id".to_owned(),
                Json::String(RunId::from_otel(span, trace).to_string()),
            );
            item.insert("attributes".to_owned(), Json::Object(attributes));
            Some(Json::Object(item))
        })
        .collect();
    (!links.is_empty()).then(|| canonical(&Json::Array(links)))
}

/// The time of the first streamed token: Langfuse's completion start
/// time, else the start plus the `gen_ai` time to first chunk, else plus the
/// Vercel AI SDK's.
fn first_token_time(attributes: &Attributes, start_time: Timestamp) -> Option<Timestamp> {
    if let Some(text) = attributes.str("langfuse.observation.completion_start_time") {
        // Langfuse sends it as JSON text (a quoted string).
        let text = match parse_text(text) {
            Json::String(inner) => inner,
            _ => text.to_owned(),
        };
        if let Ok(time) = Timestamp::parse(&text) {
            return Some(time);
        }
    }
    // Each source as (value, its unit in powers of ten of a microsecond, seconds).
    let ai_sdk = || {
        messages::ai_sdk_rules()
            .then(|| attributes.get("ai.response.msToFirstChunk"))
            .flatten()
            .and_then(Json::as_f64)
            .map(|milliseconds| (milliseconds, 3, milliseconds / 1e3))
    };
    let (value, exponent, seconds) = attributes
        .get("gen_ai.response.time_to_first_chunk")
        .and_then(Json::as_f64)
        .map(|seconds| (seconds, 6, seconds))
        .or_else(ai_sdk)
        .filter(|(_, _, s)| s.is_finite() && *s >= 0.0 && *s < 1e9)?;
    let micros = if decimal_delay_rules() {
        delay_micros(value, exponent)
    } else {
        // Rules 7 and earlier, kept for replay: binary64 arithmetic, truncated.
        #[allow(clippy::cast_possible_truncation)]
        let micros = (seconds * 1e6) as i64;
        micros
    };
    Some(start_time.saturating_add_micros(micros))
}

/// Whether the rules in force read a first-chunk delay in decimal.
pub(crate) fn decimal_delay_rules() -> bool {
    crate::json::mapping_rules() >= super::DECIMAL_DELAY_RULES
}

/// A delay of `value` units of 10^`exponent` microseconds (6 for seconds, 3
/// for milliseconds) in whole microseconds, read as the decimal number the
/// value spells (its shortest round-trip form) and truncated: 1001 ms and
/// 1.001 s are both 1,001,000 µs, where binary64 arithmetic lands a
/// microsecond short (data-model 4.1, mapping rules 8). `value` is finite and
/// nonnegative, and callers bound it so the result fits; a larger one
/// saturates.
pub(crate) fn delay_micros(value: f64, exponent: usize) -> i64 {
    // `Display` writes a finite binary64 as its shortest round-trip decimal,
    // without an exponent.
    let text = value.to_string();
    let (whole, fraction) = text.split_once('.').unwrap_or((&text, ""));
    let digits: String = whole
        .chars()
        .chain(
            fraction
                .chars()
                .chain(std::iter::repeat('0'))
                .take(exponent),
        )
        .collect();
    digits.parse().unwrap_or(i64::MAX)
}

/// `extra.invocation_params`.
fn invocation_params(attributes: &Attributes) -> Option<Json> {
    for name in INVOCATION_ATTRIBUTES {
        let value = match attributes.get(name) {
            Some(Json::String(text)) => parse_text(text),
            Some(other) => other.clone(),
            None => continue,
        };
        if let Json::Object(object) = value {
            return Some(Json::Object(object));
        }
    }
    let params: Map<String, Json> = attributes
        .with_prefix("gen_ai.request.")
        .filter(|(key, _)| *key != "model")
        .map(|(key, value)| (key.to_owned(), value.clone()))
        .collect();
    (!params.is_empty()).then_some(Json::Object(params))
}

fn payload(value: &Json) -> Payload {
    Payload::inline(canonical(value))
}

/// Adds what LangSmith readers look for in `extra.metadata`: the model
/// and provider of a model call (only then, so a chain does not get the
/// provider placeholder some exporters set on every span), and `ls_agent`
/// for agents. Values the span sent itself win.
fn add_langsmith_metadata(
    metadata: &mut Map<String, Json>,
    model: Option<&String>,
    provider: Option<&String>,
    is_agent: bool,
) {
    if model.is_some() {
        for (key, value) in [("ls_model_name", model), ("ls_provider", provider)] {
            if let Some(value) = value {
                metadata
                    .entry(key.to_owned())
                    .or_insert_with(|| Json::String(value.clone()));
            }
        }
    }
    if is_agent {
        metadata
            .entry("ls_agent".to_owned())
            .or_insert_with(|| Json::String("true".to_owned()));
    }
}

/// The span's run type, and whether it is a model or tool call of the Vercel
/// AI SDK, under the rules in force: the type the attribute rules name, else
/// a model call when the span matches a producer profile, else `chain`
/// (`docs/contracts/data-model.md` section 4.2); and whether it reached that
/// last default.
fn span_run_type(
    attributes: &Attributes,
    producer: Option<Producer>,
) -> (InferredRunType, bool, bool) {
    let ai_sdk = messages::ai_sdk_rules();
    let classified = classify_otlp_run_type(|name| {
        (ai_sdk || name != "ai.operationId")
            .then(|| attributes.str(name))
            .flatten()
    });
    let defaulted = classified.is_none() && producer.is_none();
    let inferred = classified.unwrap_or_else(|| InferredRunType {
        run_type: RunType::new(if producer.is_some() {
            RunType::LLM
        } else {
            RunType::CHAIN
        }),
        is_agent: false,
    });
    let call = ai_sdk
        && attributes.str("ai.operationId").is_some()
        && inferred.run_type != RunType::chain();
    (inferred, call, defaulted)
}

/// The span's model and provider.
fn model_and_provider(
    attributes: &Attributes,
    ai_sdk_call: bool,
) -> (Option<String>, Option<String>) {
    let first = |names, ai_sdk_names| {
        attributes
            .first_str(names)
            .or_else(|| {
                ai_sdk_call
                    .then(|| attributes.first_str(ai_sdk_names))
                    .flatten()
            })
            .map(str::to_owned)
    };
    (
        first(MODEL_ATTRIBUTES, AI_SDK_MODEL_ATTRIBUTES),
        first(PROVIDER_ATTRIBUTES, AI_SDK_PROVIDER_ATTRIBUTES),
    )
}

/// The span's usage. An embedding of the Vercel AI SDK reports its tokens,
/// all of them input, in an attribute of its own, which ranks after the other
/// input counts (data-model 9; mapping rules 9 on, the live oracle's P3: rules
/// 8 and earlier read it in place of `gen_ai.usage.input_tokens`, ahead of
/// `gen_ai.usage.prompt_tokens` and `llm.token_count.prompt`); a producer
/// profile's counts rank after every other source.
fn span_usage(
    attributes: &Attributes,
    ai_sdk_embedding: bool,
    profile: &ProfileCounts,
) -> ExtractedUsage {
    let ranked = crate::json::mapping_rules() >= super::RANKED_EMBEDDING_TOKENS_RULES;
    usage_from_otel_profiled(
        |name| match name {
            "gen_ai.usage.input_tokens" if ai_sdk_embedding && !ranked => attributes
                .get(name)
                .or_else(|| attributes.get("ai.usage.tokens")),
            // The last named input source: when it holds no count, the
            // embedding's own attribute stands in for it.
            "llm.token_count.prompt" if ai_sdk_embedding && ranked => {
                let own = attributes.get(name);
                if crate::json::count_policy().otel(own).is_some() {
                    own
                } else {
                    attributes.get("ai.usage.tokens")
                }
            }
            _ => attributes.get(name),
        },
        crate::json::count_policy(),
        crate::json::cost_policy(),
        profile,
    )
}

fn normalize_span(
    span: &Span,
    resource: &ResourceContext,
    scope: &ScopeContext,
    redacted: &SpanRedaction,
) -> Result<NormalizedSpan, RejectedSpan> {
    let (trace_id, run_id, parent_run_id) = ids(span)?;
    let attributes = Attributes::new(&span.attributes);
    let project = project(&attributes, resource, run_id)?;
    let start_time = Timestamp::from_unix_nanos(span.start_time_unix_nano);
    let end_time =
        (span.end_time_unix_nano != 0).then(|| Timestamp::from_unix_nanos(span.end_time_unix_nano));
    let is_root = parent_run_id.is_none();

    let events: Vec<(String, Attributes)> = span
        .events
        .iter()
        .map(|event| {
            (
                proto::text(&event.name).into_owned(),
                Attributes::new(&event.attributes),
            )
        })
        .collect();
    let views: Vec<EventView<'_>> = events
        .iter()
        .map(|(name, attributes)| EventView { name, attributes })
        .collect();

    let producer = profile::producer(&scope.name, &attributes);
    let (inferred, ai_sdk_call, defaulted) = span_run_type(&attributes, producer);
    let name = attributes
        .first_str(NAME_ATTRIBUTES)
        .or_else(|| {
            is_root
                .then(|| attributes.str("langfuse.trace.name"))
                .flatten()
        })
        .map_or_else(|| proto::text(&span.name).into_owned(), str::to_owned);
    let (model, provider) = model_and_provider(&attributes, ai_sdk_call);

    let mut metadata = metadata::metadata(&attributes);
    add_langsmith_metadata(
        &mut metadata,
        model.as_ref(),
        provider.as_ref(),
        inferred.is_agent,
    );
    let thread_id = thread_id_from_otel(|name| attributes.get(name))
        .or_else(|| thread_id_from_metadata(&metadata));
    let metadata_fields = metadata_index(&metadata);
    let mut extra = Map::new();
    if let Some(params) = invocation_params(&attributes) {
        extra.insert("invocation_params".to_owned(), params);
    }
    extra.insert("metadata".to_owned(), Json::Object(metadata));

    let usage = span_usage(
        &attributes,
        ai_sdk_call && inferred.run_type.as_str() == RunType::EMBEDDING,
        &profile::counts(producer, &attributes),
    );
    let unmapped_usage = defaulted && profile::producer_profile_rules() && !usage.tokens.is_empty();
    let fields = RunFields {
        name: Some(name),
        run_type: Some(RunType::new(inferred.run_type.as_str())),
        parent_run_id,
        dotted_order: None,
        end_time,
        first_token_time: first_token_time(&attributes, start_time)
            .or_else(|| profile::first_token_time(producer, &attributes, start_time)),
        reference_example_id: EXAMPLE_ATTRIBUTES
            .iter()
            .find_map(|name| attributes.str(name)?.trim().parse::<ExampleId>().ok()),
        thread_id,
        model,
        provider,
        tags: metadata::tags(&attributes),
        metadata: Some(metadata_fields),
        inputs: messages::inputs(&attributes, &views, is_root)
            .as_ref()
            .map(payload),
        outputs: messages::outputs(&attributes, &views, is_root)
            .as_ref()
            .map(payload),
        error: error(span, &events).map(|text| payload(&Json::String(text))),
        events: events_json(span, &events).as_ref().map(payload),
        extra: Some(payload(&Json::Object(extra))),
        serialized: None,
        tokens: usage.tokens,
        cost: usage.cost,
        usage_details: usage.details.as_ref().map(canonical),
        attributes: Some(raw_attributes(span, resource, scope, redacted)),
        links: links_json(span),
    };
    Ok(NormalizedSpan {
        trace_id,
        run_id,
        start_time,
        kind: if end_time.is_some() {
            EventKind::End
        } else {
            EventKind::Start
        },
        project,
        fields,
        unmapped_usage,
    })
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use serde_json::json;

    use super::*;
    use crate::otlp::proto::{
        AnyValue, ArrayValue, Event, KeyValue, KeyValueList, Link, ResourceSpans, ScopeSpans,
        Status, Value,
    };

    const TRACE: [u8; 16] = [0xa1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
    const SPAN: [u8; 8] = [0xb1, 2, 3, 4, 5, 6, 7, 8];
    const PARENT: [u8; 8] = [0xc1, 2, 3, 4, 5, 6, 7, 8];
    const START: u64 = 1_793_000_000_123_456_789;
    const END: u64 = 1_793_000_001_000_000_000;

    fn kv(key: &str, value: Json) -> KeyValue {
        let value = match value {
            Json::String(text) => Value::StringValue(Bytes::from(text)),
            Json::Bool(flag) => Value::BoolValue(flag),
            Json::Number(n) if n.is_i64() => Value::IntValue(n.as_i64().unwrap()),
            Json::Number(n) => Value::DoubleValue(n.as_f64().unwrap()),
            _ => panic!("test attributes are scalars"),
        };
        KeyValue {
            key: Bytes::from(key.to_owned()),
            value: Some(AnyValue { value: Some(value) }),
        }
    }

    fn attrs(pairs: &[(&str, Json)]) -> Vec<KeyValue> {
        pairs.iter().map(|(k, v)| kv(k, v.clone())).collect()
    }

    fn span(attributes: &[(&str, Json)]) -> Span {
        Span {
            trace_id: Bytes::from_static(&TRACE),
            span_id: Bytes::from_static(&SPAN),
            name: Bytes::from_static(b"span name"),
            kind: 3,
            start_time_unix_nano: START,
            end_time_unix_nano: END,
            attributes: attrs(attributes),
            ..Span::default()
        }
    }

    fn request(spans: Vec<Span>, resource: &[(&str, Json)]) -> ExportTraceServiceRequest {
        ExportTraceServiceRequest {
            resource_spans: vec![ResourceSpans {
                resource: Some(Resource {
                    attributes: attrs(resource),
                    dropped_attributes_count: 0,
                }),
                scope_spans: vec![ScopeSpans {
                    scope: Some(InstrumentationScope {
                        name: Bytes::from_static(b"lib"),
                        version: Bytes::from_static(b"1.2"),
                        attributes: vec![],
                        dropped_attributes_count: 0,
                    }),
                    spans,
                }],
            }],
        }
    }

    fn one(span: Span) -> Result<NormalizedSpan, RejectedSpan> {
        normalize(&request(vec![span], &[])).remove(0)
    }

    fn json_of(payload: Option<&Payload>) -> Json {
        serde_json::from_str(&payload.unwrap().text).unwrap()
    }

    #[test]
    fn ids_and_times_follow_the_otel_mapping() {
        let mut child = span(&[]);
        child.parent_span_id = Bytes::from_static(&PARENT);
        let normalized = one(child).unwrap();
        let trace = OtelTraceId::new(TRACE).unwrap();
        assert_eq!(normalized.trace_id, TraceId::from_otel(trace));
        let mut run = [0_u8; 16];
        run[..8].copy_from_slice(&SPAN);
        run[8..].copy_from_slice(&TRACE[8..]);
        assert_eq!(normalized.run_id, RunId::from_bytes(run));
        assert_eq!(
            normalized.fields.parent_run_id,
            Some(RunId::from_otel(OtelSpanId::new(PARENT).unwrap(), trace))
        );
        assert_eq!(normalized.start_time.as_micros(), 1_793_000_000_123_456);
        assert_eq!(normalized.kind, EventKind::End);
        assert_eq!(
            normalized.fields.end_time,
            Some(Timestamp::from_micros(1_793_000_001_000_000))
        );

        // An all-zero parent is a root; an open span is a start event.
        let mut root = span(&[]);
        root.parent_span_id = Bytes::from_static(&[0; 8]);
        root.end_time_unix_nano = 0;
        let normalized = one(root).unwrap();
        assert_eq!(normalized.fields.parent_run_id, None);
        assert_eq!(normalized.kind, EventKind::Start);
        assert_eq!(normalized.fields.end_time, None);
    }

    #[test]
    fn invalid_ids_reject_the_span() {
        for (trace, span_id, parent, detail) in [
            (&[0_u8; 16][..], &SPAN[..], &[][..], "invalid trace id"),
            (&TRACE[..15], &SPAN[..], &[][..], "invalid trace id"),
            (&TRACE[..], &[0; 8][..], &[][..], "invalid span id"),
            (
                &TRACE[..],
                &SPAN[..],
                &[1, 2, 3][..],
                "invalid parent span id",
            ),
        ] {
            let mut bad = span(&[]);
            bad.trace_id = Bytes::copy_from_slice(trace);
            bad.span_id = Bytes::copy_from_slice(span_id);
            bad.parent_span_id = Bytes::copy_from_slice(parent);
            let rejected = one(bad).unwrap_err();
            assert_eq!(
                (rejected.reason, rejected.detail),
                (RejectReason::InvalidId, detail)
            );
        }
    }

    #[test]
    fn projects_come_from_span_and_resource_attributes() {
        let id = "0190a6b8-1c3e-7d4f-8a2b-3c4d5e6f7a8b";
        let normalized = normalize(&request(
            vec![span(&[
                ("langsmith.trace.session_id", json!(id)),
                ("langsmith.trace.session_name", json!("named")),
            ])],
            &[("langsmith.project", json!("from-resource"))],
        ))
        .remove(0)
        .unwrap();
        assert_eq!(
            normalized.project,
            SpanProject {
                session_id: Some(id.parse().unwrap()),
                session_name: Some("named".into()),
                resource_project: Some("from-resource".into()),
            }
        );
        let normalized = normalize(&request(vec![span(&[])], &[("orrery.project", json!("o"))]))
            .remove(0)
            .unwrap();
        assert_eq!(normalized.project.resource_project.as_deref(), Some("o"));
        assert_eq!(
            one(span(&[("langsmith.trace.session_name", json!(""))]))
                .unwrap()
                .project,
            SpanProject::default()
        );

        for attributes in [
            vec![("langsmith.trace.session_id", json!("not a uuid"))],
            vec![("langsmith.trace.session_id", json!(5))],
            vec![("langsmith.trace.session_name", json!("x".repeat(1_025)))],
            vec![("langsmith.trace.session_name", json!("a\u{0}b"))],
        ] {
            let rejected = one(span(&attributes)).unwrap_err();
            assert_eq!(rejected.reason, RejectReason::InvalidField);
            assert!(rejected.run_id.is_some());
        }
        let rejected = normalize(&request(
            vec![span(&[])],
            &[("langsmith.project", json!(true))],
        ))
        .remove(0)
        .unwrap_err();
        assert_eq!(rejected.detail, "invalid resource project attribute");
    }

    #[test]
    fn names_models_and_providers_take_the_first_present_attribute() {
        let normalized = one(span(&[
            ("langfuse.trace.name", json!("trace name")),
            ("gen_ai.request.model", json!("requested")),
            ("gen_ai.response.model", json!("responded")),
            ("gen_ai.system", json!("openai")),
            ("gen_ai.operation.name", json!("chat")),
        ]))
        .unwrap();
        let fields = &normalized.fields;
        assert_eq!(fields.name.as_deref(), Some("trace name"));
        assert_eq!(fields.model.as_deref(), Some("responded"));
        assert_eq!(fields.provider.as_deref(), Some("openai"));
        assert_eq!(fields.run_type.as_ref().unwrap().as_str(), "llm");
        let metadata = fields.metadata.as_ref().unwrap();
        assert_eq!(metadata["ls_model_name"], "responded");
        assert_eq!(metadata["ls_provider"], "openai");
        assert_eq!(
            json_of(fields.extra.as_ref())["metadata"]["ls_provider"],
            "openai"
        );

        // A span without a model keeps its provider out of the metadata.
        let chain = one(span(&[("gen_ai.system", json!("langchain"))])).unwrap();
        assert_eq!(chain.fields.provider.as_deref(), Some("langchain"));
        assert_eq!(
            chain.fields.metadata.as_ref().unwrap().get("ls_provider"),
            None
        );

        // langfuse.trace.name names roots only; langsmith.trace.name wins.
        let mut child = span(&[("langfuse.trace.name", json!("trace name"))]);
        child.parent_span_id = Bytes::from_static(&PARENT);
        assert_eq!(
            one(child).unwrap().fields.name.as_deref(),
            Some("span name")
        );
        let normalized = one(span(&[
            ("langsmith.trace.name", json!("ls name")),
            ("traceloop.entity.name", json!("entity")),
            ("langsmith.metadata.ls_model_name", json!("ls model")),
            ("llm.model_name", json!("oi model")),
            ("openinference.span.kind", json!("AGENT")),
        ]))
        .unwrap();
        assert_eq!(normalized.fields.name.as_deref(), Some("ls name"));
        assert_eq!(normalized.fields.model.as_deref(), Some("ls model"));
        assert_eq!(
            normalized.fields.metadata.as_ref().unwrap()["ls_agent"],
            "true"
        );
        assert_eq!(normalized.fields.provider, None);
    }

    #[test]
    fn errors_come_from_the_status_and_exception_events() {
        let exception = |message: &str| Event {
            time_unix_nano: START,
            name: Bytes::from_static(b"exception"),
            attributes: attrs(&[
                ("exception.type", json!("ValueError")),
                ("exception.message", json!(message)),
            ]),
            dropped_attributes_count: 0,
        };
        let status = |code: i32, message: &'static str| {
            Some(Status {
                code,
                message: Bytes::from_static(message.as_bytes()),
            })
        };
        let mut failed = span(&[]);
        failed.events = vec![exception("first"), exception("last")];
        failed.status = status(2, "");
        let normalized = one(failed.clone()).unwrap();
        assert_eq!(
            json_of(normalized.fields.error.as_ref()),
            json!("ValueError: last")
        );
        let events = json_of(normalized.fields.events.as_ref());
        assert_eq!(events[1]["name"], "exception");
        assert_eq!(events[1]["kwargs"]["exception.message"], "last");
        assert_eq!(events[1]["time"], "2026-10-26T07:33:20.123456Z");

        failed.status = status(2, "status message");
        assert_eq!(
            json_of(one(failed.clone()).unwrap().fields.error.as_ref()),
            json!("status message")
        );
        failed.events.clear();
        failed.status = status(2, "");
        assert_eq!(
            json_of(one(failed.clone()).unwrap().fields.error.as_ref()),
            json!("error")
        );
        // An exception without an error status is handled, not an error.
        failed.events = vec![exception("handled")];
        failed.status = status(1, "");
        let normalized = one(failed).unwrap();
        assert_eq!(normalized.fields.error, None);
        assert!(normalized.fields.events.is_some());
        assert_eq!(one(span(&[])).unwrap().fields.events, None);
    }

    #[test]
    fn empty_resource_and_scope_maps_are_absent() {
        for present in [false, true] {
            let mut request = request(vec![span(&[])], &[]);
            request.resource_spans[0].resource = present.then(Resource::default);
            request.resource_spans[0].scope_spans[0].scope =
                present.then(InstrumentationScope::default);
            let normalized = normalize(&request).remove(0).unwrap();
            let raw: Json =
                serde_json::from_str(normalized.fields.attributes.as_ref().unwrap()).unwrap();
            assert!(raw.get("resource").is_none(), "{raw}");
            assert!(raw.get("scope").is_none(), "{raw}");
            assert!(raw.get("span").is_none(), "{raw}");
        }
    }

    #[test]
    fn raw_attributes_keep_everything_with_long_values_cut() {
        let long = "é".repeat(5_000);
        let mut traced = span(&[("big", json!(long)), ("n", json!(1))]);
        traced.trace_state = Bytes::from_static(b"k=v");
        traced.flags = 0x101;
        traced.dropped_attributes_count = 2;
        traced.status = Some(Status {
            code: 1,
            message: Bytes::new(),
        });
        traced.links = vec![
            Link {
                trace_id: Bytes::from_static(&TRACE),
                span_id: Bytes::from_static(&PARENT),
                trace_state: Bytes::new(),
                attributes: attrs(&[("why", json!("fan-in"))]),
                dropped_attributes_count: 0,
                flags: 0,
            },
            Link {
                trace_id: Bytes::from_static(&[0; 16]),
                span_id: Bytes::from_static(&PARENT),
                ..Link::default()
            },
        ];
        let normalized = normalize(&request(vec![traced], &[("service.name", json!("svc"))]))
            .remove(0)
            .unwrap();
        let raw: Json =
            serde_json::from_str(normalized.fields.attributes.as_ref().unwrap()).unwrap();
        assert_eq!(raw["span"]["n"], 1);
        let cut = raw["span"]["big"].as_str().unwrap();
        assert_eq!(cut.len(), MAX_RAW_TEXT_BYTES);
        assert!(long.starts_with(cut));
        assert_eq!(raw["truncated"], json!({"span": ["big"]}));
        assert_eq!(raw["resource"], json!({"service.name": "svc"}));
        assert_eq!(raw["scope"], json!({"name": "lib", "version": "1.2"}));
        assert_eq!(raw["kind"], "client");
        assert_eq!(raw["trace_state"], "k=v");
        assert_eq!(raw["flags"], 0x101);
        assert_eq!(raw["status"], json!({"code": "ok"}));
        assert_eq!(raw["dropped"], json!({"attributes": 2}));

        let links: Json = serde_json::from_str(normalized.fields.links.as_ref().unwrap()).unwrap();
        let trace = OtelTraceId::new(TRACE).unwrap();
        assert_eq!(
            links,
            json!([{
                "trace_id": TraceId::from_otel(trace).to_string(),
                "run_id": RunId::from_otel(OtelSpanId::new(PARENT).unwrap(), trace).to_string(),
                "attributes": {"why": "fan-in"},
            }])
        );
        let plain: Json =
            serde_json::from_str(one(span(&[])).unwrap().fields.attributes.as_ref().unwrap())
                .unwrap();
        assert_eq!(plain.get("truncated"), None);
        assert_eq!(plain.get("status"), None);
    }

    #[test]
    fn usage_threads_and_other_fields_are_extracted() {
        let normalized = one(span(&[
            ("gen_ai.usage.input_tokens", json!(20)),
            ("gen_ai.usage.output_tokens", json!(5)),
            ("session.id", json!("thread-1")),
            ("gen_ai.request.max_tokens", json!(5)),
            ("gen_ai.request.model", json!("m")),
            ("gen_ai.response.time_to_first_chunk", json!(0.25)),
            (
                "langsmith.reference_example_id",
                json!("0190a6b8-1c3e-7d4f-8a2b-3c4d5e6f7a8b"),
            ),
            ("langsmith.span.tags", json!("a, b")),
        ]))
        .unwrap();
        let fields = normalized.fields;
        assert_eq!(fields.tokens.total_tokens, Some(25));
        assert_eq!(
            serde_json::from_str::<Json>(fields.usage_details.as_ref().unwrap()).unwrap(),
            json!({"input_tokens": 20, "output_tokens": 5, "total_tokens": 25})
        );
        assert_eq!(fields.thread_id.as_deref(), Some("thread-1"));
        assert_eq!(fields.tags, Some(vec!["a".into(), "b".into()]));
        assert!(fields.reference_example_id.is_some());
        assert_eq!(
            fields.first_token_time,
            Some(normalized.start_time.saturating_add_micros(250_000))
        );
        assert_eq!(
            json_of(fields.extra.as_ref())["invocation_params"],
            json!({"max_tokens": 5})
        );

        let normalized = one(span(&[
            (
                "traceloop.association.properties.conversation_id",
                json!("conv-9"),
            ),
            (
                "langfuse.observation.completion_start_time",
                json!(r#""2026-10-27T10:00:00.5+00:00""#),
            ),
            ("llm.invocation_parameters", json!(r#"{"temperature": 0}"#)),
        ]))
        .unwrap();
        assert_eq!(normalized.fields.thread_id.as_deref(), Some("conv-9"));
        assert_eq!(
            normalized
                .fields
                .first_token_time
                .map(Timestamp::to_rfc3339)
                .as_deref(),
            Some("2026-10-27T10:00:00.500000Z")
        );
        assert_eq!(
            json_of(normalized.fields.extra.as_ref())["invocation_params"],
            json!({"temperature": 0})
        );
        assert_eq!(normalized.fields.tags, None);
        assert_eq!(normalized.fields.inputs, None);
    }

    #[test]
    fn nested_long_values_are_cut_and_named() {
        let long = || AnyValue {
            value: Some(Value::StringValue(Bytes::from(
                "x".repeat(MAX_RAW_TEXT_BYTES + 10),
            ))),
        };
        let mut traced = span(&[("exact", json!("y".repeat(MAX_RAW_TEXT_BYTES)))]);
        traced.attributes.push(KeyValue {
            key: Bytes::from_static(b"list"),
            value: Some(AnyValue {
                value: Some(Value::ArrayValue(ArrayValue {
                    values: vec![long(), long()],
                })),
            }),
        });
        traced.attributes.push(KeyValue {
            key: Bytes::from_static(b"map"),
            value: Some(AnyValue {
                value: Some(Value::KvlistValue(KeyValueList {
                    values: vec![
                        KeyValue {
                            key: Bytes::from_static(b"a"),
                            value: Some(long()),
                        },
                        KeyValue {
                            key: Bytes::from_static(b"b"),
                            value: Some(long()),
                        },
                    ],
                })),
            }),
        });
        let raw: Json =
            serde_json::from_str(one(traced).unwrap().fields.attributes.as_ref().unwrap()).unwrap();
        for cut in [
            &raw["span"]["list"][0],
            &raw["span"]["list"][1],
            &raw["span"]["map"]["a"],
            &raw["span"]["map"]["b"],
        ] {
            assert_eq!(cut.as_str().unwrap().len(), MAX_RAW_TEXT_BYTES);
        }
        // A value of exactly the limit is kept whole and not named.
        assert_eq!(
            raw["span"]["exact"].as_str().unwrap().len(),
            MAX_RAW_TEXT_BYTES
        );
        assert_eq!(raw["truncated"], json!({"span": ["list", "map"]}));
    }

    #[test]
    fn a_project_name_may_fill_its_limit_and_a_blank_session_id_is_none() {
        let name = "p".repeat(MAX_PROJECT_NAME_BYTES);
        let project = one(span(&[
            ("langsmith.trace.session_name", json!(name)),
            ("langsmith.trace.session_id", json!("  ")),
        ]))
        .unwrap()
        .project;
        assert_eq!(project.session_name, Some(name));
        assert_eq!(project.session_id, None);
    }

    #[test]
    fn a_first_chunk_delay_must_be_finite_nonnegative_and_short_enough() {
        let start = Timestamp::parse("2026-10-27T10:00:00Z").unwrap();
        let delay = |pairs: &[(&str, Json)]| {
            let traced = span(pairs);
            first_token_time(&Attributes::new(&traced.attributes), start)
        };
        assert_eq!(
            delay(&[("gen_ai.response.time_to_first_chunk", json!(1.5))]),
            Some(start.saturating_add_micros(1_500_000))
        );
        // The Vercel AI SDK reports milliseconds.
        assert_eq!(
            delay(&[("ai.response.msToFirstChunk", json!(1500))]),
            Some(start.saturating_add_micros(1_500_000))
        );
        for bad in [json!(-1.0), json!(1e9), json!(2e9)] {
            assert_eq!(
                delay(&[("gen_ai.response.time_to_first_chunk", bad.clone())]),
                None,
                "{bad}"
            );
        }
    }

    /// P4 of the live oracle: binary64 cannot hold 1001 ms or 1.001 s, so
    /// arithmetic in it truncates them a microsecond short. Mapping rules 8
    /// read the decimal each value spells; a record of rules 7 replays with
    /// the arithmetic it was stored with.
    #[test]
    fn a_first_chunk_delay_is_the_decimal_it_spells_from_rules_8() {
        let start = Timestamp::parse("2026-10-27T10:00:00Z").unwrap();
        let delay = |pairs: &[(&str, Json)]| {
            let traced = span(pairs);
            first_token_time(&Attributes::new(&traced.attributes), start)
                .map(|time| time.micros_since(start))
        };
        let cases = [
            (
                "ai.response.msToFirstChunk",
                json!(1001),
                1_001_000,
                1_000_999,
            ),
            ("ai.response.msToFirstChunk", json!(4.1), 4_100, 4_099),
            (
                "gen_ai.response.time_to_first_chunk",
                json!(1.001),
                1_001_000,
                1_000_999,
            ),
            (
                "gen_ai.response.time_to_first_chunk",
                json!(1.5),
                1_500_000,
                1_500_000,
            ),
            // Below a microsecond the delay is truncated, as before.
            (
                "gen_ai.response.time_to_first_chunk",
                json!(0.000_001_5),
                1,
                1,
            ),
            ("gen_ai.response.time_to_first_chunk", json!(0), 0, 0),
        ];
        for (name, value, decimal, binary) in cases {
            assert_eq!(super::super::DECIMAL_DELAY_RULES, 8);
            assert_eq!(
                delay(&[(name, value.clone())]),
                Some(decimal),
                "{name} {value}"
            );
            assert_eq!(
                crate::json::with_mapping_rules(7, || delay(&[(name, value.clone())])),
                Some(binary),
                "{name} {value} under rules 7"
            );
        }
        // Every whole millisecond below 5 s and every whole microsecond of
        // seconds below 0.1 s is exact.
        for milliseconds in 0..5000_u32 {
            assert_eq!(
                delay_micros(f64::from(milliseconds), 3),
                i64::from(milliseconds) * 1000
            );
        }
        for micros in 0..100_000_u32 {
            assert_eq!(delay_micros(f64::from(micros) / 1e6, 6), i64::from(micros));
        }
    }

    #[test]
    fn a_status_is_recorded_when_it_says_something() {
        let raw = |status: Status| {
            let mut traced = span(&[]);
            traced.status = Some(status);
            serde_json::from_str::<Json>(one(traced).unwrap().fields.attributes.as_ref().unwrap())
                .unwrap()
        };
        assert_eq!(
            raw(Status {
                code: 0,
                message: Bytes::from_static(b"still unset"),
            })["status"],
            json!({"code": "unset", "message": "still unset"})
        );
        assert_eq!(
            raw(Status {
                code: 0,
                message: Bytes::new(),
            })
            .get("status"),
            None
        );
    }

    #[test]
    fn only_an_ai_sdk_embedding_reads_its_tokens_as_input() {
        let tokens = |pairs: &[(&str, Json)]| one(span(pairs)).unwrap().fields.tokens.prompt_tokens;
        let total = ("ai.usage.tokens", json!(7));
        assert_eq!(
            tokens(&[("ai.operationId", json!("ai.embed.doEmbed")), total.clone()]),
            Some(7)
        );
        // A model call of the AI SDK is not an embedding.
        assert_eq!(
            tokens(&[
                ("ai.operationId", json!("ai.generateText.doGenerate")),
                total.clone()
            ]),
            None
        );
        // An embedding from anywhere else has no AI SDK attribute to read.
        assert_eq!(
            tokens(&[("gen_ai.operation.name", json!("embeddings")), total]),
            None
        );
    }

    /// P3 of the live oracle: data-model 9 lists `gen_ai.usage.input_tokens`,
    /// `gen_ai.usage.prompt_tokens`, `llm.token_count.prompt`, then an
    /// embedding's `ai.usage.tokens`. Rules 8 and earlier read the last one in
    /// place of the first; a record of those rules replays that way.
    #[test]
    fn an_ai_sdk_embeddings_own_tokens_rank_last_from_rules_9() {
        let tokens = |pairs: &[(&str, Json)]| one(span(pairs)).unwrap().fields.tokens.prompt_tokens;
        let embedding = ("ai.operationId", json!("ai.embed.doEmbed"));
        let own = ("ai.usage.tokens", json!(3.0));
        let cases = [
            ("gen_ai.usage.prompt_tokens", json!(12), Some(12), Some(3)),
            ("llm.token_count.prompt", json!(14), Some(14), Some(3)),
            ("gen_ai.usage.input_tokens", json!(9), Some(9), Some(9)),
            // A source without a count is passed over, to the embedding's own.
            ("llm.token_count.prompt", json!("many"), Some(3), Some(3)),
            ("gen_ai.usage.prompt_tokens", json!(-1), Some(3), Some(3)),
        ];
        assert_eq!(super::super::MAPPING_RULES, 9);
        for (name, value, current, recorded) in cases {
            let pairs = [embedding.clone(), own.clone(), (name, value.clone())];
            assert_eq!(tokens(&pairs), current, "{name} {value}");
            assert_eq!(
                crate::json::with_mapping_rules(8, || tokens(&pairs)),
                recorded,
                "{name} {value} under rules 8"
            );
        }
        assert_eq!(tokens(&[embedding, own]), Some(3));
    }
}
