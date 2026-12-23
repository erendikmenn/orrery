//! The archive scrub of OTLP records (`docs/contracts/data-model.md`
//! section 4.4, ADR 0034).
//!
//! A record's `redacted_keys` values, and the spans of tombstoned traces,
//! are removed from its archived bytes off the ack path. Protobuf bodies
//! are rewritten by a wire-level walk of the known attribute paths that
//! copies every other byte, so unknown fields survive; JSON bodies by
//! splicing byte ranges, so number tokens survive. A redacted attribute
//! keeps its key and loses its value, so an in-place replay still lists it
//! under `attributes.redacted` and writes the same row; a tombstoned span
//! keeps its position (its ids only), and `scrubbed_ops` tells replay to
//! skip it. A record wholly covered is removed. A new body is only ever
//! used after both versions were decoded, normalized and compared
//! ([`verify`]): a record that fails the comparison is left as it was and
//! counted.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;

use bytes::{BufMut as _, Bytes};
use orrery_blob::{ArchiveEnvelope, ArchiveProtocol, ArchiveRecord};
use orrery_core::ids::TraceId;
use prost::Message as _;
use serde::Deserialize;
use serde_json::value::RawValue;

use super::scrub_langsmith::{self, Tombstoned};
use crate::body::{self, BodyLimits, ContentEncoding};
use crate::budget::MemoryBudget;
use crate::error::IngestError;
use crate::otlp::proto::{ExportTraceServiceRequest, KeyValue, Span};
use crate::otlp::redact::redact;
use crate::otlp::{self, OtlpFormat, normalize::NormalizedSpan, normalize::normalize_redacted};

/// What the scrub decided for a record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scrubbed {
    /// Nothing to remove.
    Unchanged,
    /// Every span was tombstoned: the record goes.
    Removed,
    /// The record with the new body and envelope.
    Replaced(Box<ArchiveRecord>),
}

/// Why a record could not be scrubbed; it stays as it was.
#[derive(Debug, thiserror::Error)]
pub enum ScrubError {
    /// The body could not be decompressed or decoded.
    #[error("the record cannot be decoded")]
    Undecodable,
    /// The body is not what its protocol says.
    #[error("the record is not valid for its protocol")]
    Invalid,
    /// The scrubbed record does not decode to the original minus what
    /// was removed.
    #[error("the scrubbed record does not match the original")]
    Mismatch,
}

impl From<IngestError> for ScrubError {
    fn from(_: IngestError) -> Self {
        Self::Undecodable
    }
}

fn otlp_format(protocol: ArchiveProtocol) -> Option<OtlpFormat> {
    match protocol {
        ArchiveProtocol::OtlpHttpProtobuf | ArchiveProtocol::OtlpGrpc => Some(OtlpFormat::Protobuf),
        ArchiveProtocol::OtlpHttpJson => Some(OtlpFormat::Json),
        _ => None,
    }
}

/// `body` decoded into a request.
fn decode_body(
    body: &[u8],
    format: OtlpFormat,
    rules: u32,
) -> Result<ExportTraceServiceRequest, ScrubError> {
    crate::json::with_mapping_rules(rules, || match format {
        OtlpFormat::Protobuf => {
            ExportTraceServiceRequest::decode(body).map_err(|_| ScrubError::Invalid)
        }
        OtlpFormat::Json => otlp::json::decode(body)
            .map(|decoded| decoded.request)
            .map_err(|_| ScrubError::Invalid),
    })
}

fn normalized(
    mut request: ExportTraceServiceRequest,
    keys: &HashSet<String>,
    rules: u32,
) -> Vec<Result<NormalizedSpan, crate::otlp::normalize::RejectedSpan>> {
    crate::json::with_mapping_rules(rules, || {
        let redactions = redact(&mut request, keys);
        normalize_redacted(&request, &redactions)
    })
}

fn no_value_for(request: &ExportTraceServiceRequest, keys: &HashSet<String>) -> bool {
    let clean = |pairs: &[KeyValue]| {
        pairs.iter().all(|pair| {
            std::str::from_utf8(&pair.key).ok().is_none_or(|key| {
                !keys.contains(key)
                    || pair.value.is_none()
                    || pair.value.as_ref().is_some_and(|v| v.value.is_none())
            })
        })
    };
    request.resource_spans.iter().all(|group| {
        group
            .resource
            .as_ref()
            .is_none_or(|resource| clean(&resource.attributes))
            && group.scope_spans.iter().all(|scope_spans| {
                scope_spans
                    .scope
                    .as_ref()
                    .is_none_or(|s| clean(&s.attributes))
                    && scope_spans.spans.iter().all(|span| {
                        clean(&span.attributes)
                            && span.events.iter().all(|e| clean(&e.attributes))
                            && span.links.iter().all(|l| clean(&l.attributes))
                    })
            })
    })
}

/// Whether a tombstoned position holds its ids and nothing else.
fn ids_only(span: &Span) -> bool {
    *span
        == Span {
            trace_id: span.trace_id.clone(),
            span_id: span.span_id.clone(),
            ..Span::default()
        }
}

/// The gate: the scrubbed body decodes to the original minus the removed
/// values and spans, in the same positions, each removed span holding only
/// its ids, and holds no value of `keys`.
fn verify(
    original: &ExportTraceServiceRequest,
    scrubbed: &[u8],
    format: OtlpFormat,
    rules: u32,
    keys: &HashSet<String>,
    removed: &BTreeSet<u32>,
) -> Result<(), ScrubError> {
    let decoded = decode_body(scrubbed, format, rules)?;
    if !no_value_for(&decoded, keys) {
        return Err(ScrubError::Mismatch);
    }
    let positioned = decoded
        .resource_spans
        .iter()
        .flat_map(|group| &group.scope_spans)
        .flat_map(|scope_spans| &scope_spans.spans);
    if (0_u32..)
        .zip(positioned)
        .any(|(position, span)| removed.contains(&position) && !ids_only(span))
    {
        return Err(ScrubError::Mismatch);
    }
    let before = normalized(original.clone(), keys, rules);
    let after = normalized(decoded, keys, rules);
    if before.len() != after.len() {
        return Err(ScrubError::Mismatch);
    }
    for (position, (old, new)) in (0_u32..).zip(before.iter().zip(after.iter())) {
        if !removed.contains(&position) && old != new {
            return Err(ScrubError::Mismatch);
        }
    }
    Ok(())
}

/// Decompresses and scrubs archived records (`orrery_server`'s scrub
/// pass); outside the ingest pipeline, on the worker roles.
#[derive(Debug)]
pub struct Scrubber {
    budget: MemoryBudget,
    limits: BodyLimits,
}

impl Scrubber {
    /// A scrubber decoding within `limits` and at most `bytes` at once.
    pub fn new(limits: BodyLimits, bytes: usize) -> Self {
        Self {
            budget: MemoryBudget::new(bytes, std::time::Duration::from_secs(60)),
            limits,
        }
    }

    /// Scrubs one archived record: the values of its `redacted_keys`, when
    /// it is old enough for them (`scrub_keys`), and whatever of
    /// `tombstoned` traces it holds.
    pub async fn scrub_record(
        &self,
        record: &ArchiveRecord,
        scrub_keys: bool,
        tombstoned: &Tombstoned,
    ) -> Result<Scrubbed, ScrubError> {
        let body = self.decoded_body(record).await?;
        let Some(format) = otlp_format(record.envelope.protocol) else {
            if tombstoned.is_empty() {
                return Ok(Scrubbed::Unchanged);
            }
            let envelope = record.envelope.clone();
            let tombstoned = tombstoned.clone();
            return tokio::task::spawn_blocking(move || {
                crate::json::with_mapping_rules(envelope.mapping_rules, || {
                    scrub_langsmith::scrub_decoded(envelope, &body, &tombstoned)
                })
            })
            .await
            .map_err(|_| ScrubError::Undecodable)?;
        };
        let rules = record.envelope.mapping_rules;
        let keys: Arc<HashSet<String>> = if scrub_keys {
            Arc::new(record.envelope.redacted_keys.iter().cloned().collect())
        } else {
            Arc::new(HashSet::new())
        };
        let tombstoned = Arc::new(tombstoned.traces.clone());
        let envelope = record.envelope.clone();
        tokio::task::spawn_blocking(move || {
            scrub_decoded(&body, format, rules, &keys, &tombstoned, envelope)
        })
        .await
        .map_err(|_| ScrubError::Undecodable)?
    }

    /// The decompressed body of an archived record, within the limits.
    async fn decoded_body(&self, record: &ArchiveRecord) -> Result<Bytes, ScrubError> {
        let encoding = ContentEncoding::from_header(record.envelope.content_encoding.as_deref())
            .map_err(|_| ScrubError::Undecodable)?;
        let mut reservation = self.budget.reservation();
        let raw = record.body.clone();
        let held = raw.len();
        reservation
            .ensure(held)
            .await
            .map_err(|_| ScrubError::Undecodable)?;
        Ok(body::decode_to_bytes(raw, encoding, self.limits, &mut reservation, held).await?)
    }
}

/// Scrubs a decoded body.
fn scrub_decoded(
    body: &[u8],
    format: OtlpFormat,
    rules: u32,
    keys: &HashSet<String>,
    tombstoned: &HashSet<TraceId>,
    mut envelope: ArchiveEnvelope,
) -> Result<Scrubbed, ScrubError> {
    let original = decode_body(body, format, rules)?;
    let (removed, total) = tombstoned_positions(&original, tombstoned);
    // A JSON span the decoder rejected is in the body but not among the
    // decoded positions; its trace may still be tombstoned.
    let (accepted, rejected_hits) = match format {
        OtlpFormat::Protobuf => (None, BTreeSet::new()),
        OtlpFormat::Json => crate::json::with_mapping_rules(rules, || {
            let decoded = otlp::json::decode(body).map_err(|_| ScrubError::Invalid)?;
            let hits = rejected_tombstoned(body, &decoded.raw_positions, tombstoned)?;
            Ok::<_, ScrubError>((Some(decoded.raw_positions), hits))
        })?,
    };
    if keys.is_empty() && removed.is_empty() && rejected_hits.is_empty() {
        return Ok(Scrubbed::Unchanged);
    }
    // Everything of a request whose every span is tombstoned goes.
    if total > 0 && removed.len() == total && rejected_hits.is_empty() {
        return Ok(Scrubbed::Removed);
    }
    let scrubbed = match format {
        OtlpFormat::Protobuf => rewrite_proto(body, keys, &removed)?,
        OtlpFormat::Json => {
            rewrite_json(body, keys, &removed, accepted.as_deref(), &rejected_hits)?
        }
    };
    verify(&original, &scrubbed, format, rules, keys, &removed)?;
    envelope.content_encoding = None;
    // Set once its redacted values are gone: a rewrite that only strips a
    // tombstoned span inside the delay still leaves those to do.
    envelope.scrubbed |= !keys.is_empty() || envelope.redacted_keys.is_empty();
    envelope.scrubbed_ops = removed.iter().copied().collect();
    Ok(Scrubbed::Replaced(Box::new(ArchiveRecord {
        envelope,
        body: Bytes::from(scrubbed),
    })))
}

/// The positions of the spans of tombstoned traces, among the spans the
/// request decodes to, and how many it has.
fn tombstoned_positions(
    request: &ExportTraceServiceRequest,
    tombstoned: &HashSet<TraceId>,
) -> (BTreeSet<u32>, usize) {
    let mut removed = BTreeSet::new();
    let mut position: u32 = 0;
    for group in &request.resource_spans {
        for scope_spans in &group.scope_spans {
            for span in &scope_spans.spans {
                if tombstoned.is_empty() {
                    position += 1;
                    continue;
                }
                if let Ok(id) = <[u8; 16]>::try_from(span.trace_id.as_ref())
                    && tombstoned.contains(&TraceId::from_bytes(id))
                {
                    removed.insert(position);
                }
                position += 1;
            }
        }
    }
    (removed, usize::try_from(position).unwrap_or(usize::MAX))
}

// ---- Protobuf: a wire-level walk of the attribute paths.

/// Message kinds of the paths the walk descends.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Node {
    Root,
    ResourceSpans,
    Resource,
    ScopeSpans,
    Scope,
    Span,
    Event,
    Link,
    KeyValue,
}

/// The message kind of field `number` of `node`, on the descended paths.
fn child(node: Node, number: u32) -> Option<Node> {
    match (node, number) {
        (Node::Root, 1) => Some(Node::ResourceSpans),
        (Node::ResourceSpans, 1) => Some(Node::Resource),
        (Node::ResourceSpans, 2) => Some(Node::ScopeSpans),
        (Node::Resource, 1)
        | (Node::Scope | Node::Event, 3)
        | (Node::Span, 9)
        | (Node::Link, 4) => Some(Node::KeyValue),
        (Node::ScopeSpans, 1) => Some(Node::Scope),
        (Node::ScopeSpans, 2) => Some(Node::Span),
        (Node::Span, 11) => Some(Node::Event),
        (Node::Span, 13) => Some(Node::Link),
        _ => None,
    }
}

fn read_varint(input: &[u8], at: &mut usize) -> Option<u64> {
    let mut value = 0_u64;
    let mut shift = 0_u32;
    loop {
        let byte = *input.get(*at)?;
        *at += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
        shift += 7;
        if shift > 63 {
            return None;
        }
    }
}

fn write_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.put_u8(u8::try_from(value & 0x7f).unwrap_or(0) | 0x80);
        value >>= 7;
    }
    out.put_u8(u8::try_from(value).unwrap_or(0));
}

/// Bytes `[at..at+len)` of `input`, advancing `at`.
fn take<'a>(input: &'a [u8], at: &mut usize, len: usize) -> Option<&'a [u8]> {
    let end = at.checked_add(len)?;
    let slice = input.get(*at..end)?;
    *at = end;
    Some(slice)
}

/// Walks a protobuf message, rewriting `(key, value)` pairs and tombstoned
/// spans; copies every other byte.
struct Walker<'a> {
    keys: &'a HashSet<String>,
    removed: &'a BTreeSet<u32>,
    span: u32,
}

impl Walker<'_> {
    fn message(&mut self, node: Node, input: &[u8]) -> Result<Vec<u8>, ScrubError> {
        if node == Node::KeyValue {
            return self.key_value(input);
        }
        if node == Node::Span {
            let position = self.span;
            self.span = self.span.saturating_add(1);
            if self.removed.contains(&position) {
                return Self::stripped_span(input);
            }
        }
        let mut out = Vec::with_capacity(input.len());
        let mut at = 0;
        while at < input.len() {
            let start = at;
            let tag = read_varint(input, &mut at).ok_or(ScrubError::Invalid)?;
            let number = u32::try_from(tag >> 3).map_err(|_| ScrubError::Invalid)?;
            let wire = tag & 7;
            match wire {
                0 => {
                    read_varint(input, &mut at).ok_or(ScrubError::Invalid)?;
                }
                1 => {
                    take(input, &mut at, 8).ok_or(ScrubError::Invalid)?;
                }
                5 => {
                    take(input, &mut at, 4).ok_or(ScrubError::Invalid)?;
                }
                2 => {
                    let len =
                        usize::try_from(read_varint(input, &mut at).ok_or(ScrubError::Invalid)?)
                            .map_err(|_| ScrubError::Invalid)?;
                    let payload = take(input, &mut at, len).ok_or(ScrubError::Invalid)?;
                    if let Some(next) = child(node, number) {
                        let rewritten = self.message(next, payload)?;
                        write_varint(&mut out, tag);
                        write_varint(&mut out, rewritten.len() as u64);
                        out.extend_from_slice(&rewritten);
                        continue;
                    }
                }
                _ => return Err(ScrubError::Invalid),
            }
            out.extend_from_slice(input.get(start..at).ok_or(ScrubError::Invalid)?);
        }
        Ok(out)
    }

    /// A `KeyValue`: the value goes when its key is scrubbed; every other
    /// field is copied.
    fn key_value(&self, input: &[u8]) -> Result<Vec<u8>, ScrubError> {
        let mut at = 0;
        let mut key: Option<&[u8]> = None;
        let mut fields: Vec<(u32, u64, &[u8])> = Vec::new();
        while at < input.len() {
            let start = at;
            let tag = read_varint(input, &mut at).ok_or(ScrubError::Invalid)?;
            let number = u32::try_from(tag >> 3).map_err(|_| ScrubError::Invalid)?;
            match tag & 7 {
                0 => {
                    read_varint(input, &mut at).ok_or(ScrubError::Invalid)?;
                }
                1 => {
                    take(input, &mut at, 8).ok_or(ScrubError::Invalid)?;
                }
                5 => {
                    take(input, &mut at, 4).ok_or(ScrubError::Invalid)?;
                }
                2 => {
                    let len =
                        usize::try_from(read_varint(input, &mut at).ok_or(ScrubError::Invalid)?)
                            .map_err(|_| ScrubError::Invalid)?;
                    let payload = take(input, &mut at, len).ok_or(ScrubError::Invalid)?;
                    if number == 1 {
                        key = Some(payload);
                    }
                }
                _ => return Err(ScrubError::Invalid),
            }
            fields.push((
                number,
                tag,
                input.get(start..at).ok_or(ScrubError::Invalid)?,
            ));
        }
        let scrub = key
            .and_then(|k| std::str::from_utf8(k).ok())
            .is_some_and(|k| self.keys.contains(k));
        let mut out = Vec::with_capacity(input.len());
        for (number, _, bytes) in fields {
            if scrub && number == 2 {
                continue;
            }
            out.extend_from_slice(bytes);
        }
        Ok(out)
    }

    /// A tombstoned span: its trace and span id, nothing else.
    fn stripped_span(input: &[u8]) -> Result<Vec<u8>, ScrubError> {
        let mut out = Vec::new();
        let mut at = 0;
        while at < input.len() {
            let start = at;
            let tag = read_varint(input, &mut at).ok_or(ScrubError::Invalid)?;
            let number = u32::try_from(tag >> 3).map_err(|_| ScrubError::Invalid)?;
            match tag & 7 {
                0 => {
                    read_varint(input, &mut at).ok_or(ScrubError::Invalid)?;
                }
                1 => {
                    take(input, &mut at, 8).ok_or(ScrubError::Invalid)?;
                }
                5 => {
                    take(input, &mut at, 4).ok_or(ScrubError::Invalid)?;
                }
                2 => {
                    let len =
                        usize::try_from(read_varint(input, &mut at).ok_or(ScrubError::Invalid)?)
                            .map_err(|_| ScrubError::Invalid)?;
                    take(input, &mut at, len).ok_or(ScrubError::Invalid)?;
                }
                _ => return Err(ScrubError::Invalid),
            }
            if number == 1 || number == 2 {
                out.extend_from_slice(input.get(start..at).ok_or(ScrubError::Invalid)?);
            }
        }
        Ok(out)
    }
}

fn rewrite_proto(
    body: &[u8],
    keys: &HashSet<String>,
    removed: &BTreeSet<u32>,
) -> Result<Vec<u8>, ScrubError> {
    Walker {
        keys,
        removed,
        span: 0,
    }
    .message(Node::Root, body)
}

// ---- JSON: byte ranges of the raw text.

#[derive(Deserialize)]
struct JsonRoot<'a> {
    #[serde(borrow, default, alias = "resource_spans", rename = "resourceSpans")]
    resource_spans: Vec<&'a RawValue>,
}

#[derive(Deserialize)]
struct JsonGroup<'a> {
    #[serde(borrow, default)]
    resource: Option<&'a RawValue>,
    #[serde(borrow, default, alias = "scope_spans", rename = "scopeSpans")]
    scope_spans: Vec<&'a RawValue>,
}

#[derive(Deserialize)]
struct JsonAttributes<'a> {
    #[serde(borrow, default)]
    attributes: Vec<&'a RawValue>,
}

#[derive(Deserialize)]
struct JsonScopeSpans<'a> {
    #[serde(borrow, default)]
    scope: Option<&'a RawValue>,
    #[serde(borrow, default)]
    spans: Vec<&'a RawValue>,
}

#[derive(Deserialize)]
struct JsonSpan<'a> {
    #[serde(borrow, default, alias = "trace_id", rename = "traceId")]
    trace_id: Option<&'a RawValue>,
    #[serde(borrow, default, alias = "span_id", rename = "spanId")]
    span_id: Option<&'a RawValue>,
    #[serde(borrow, default)]
    attributes: Vec<&'a RawValue>,
    #[serde(borrow, default)]
    events: Vec<&'a RawValue>,
    #[serde(borrow, default)]
    links: Vec<&'a RawValue>,
}

#[derive(Deserialize)]
struct JsonKeyValue<'a> {
    #[serde(borrow)]
    key: Cow<'a, str>,
    #[serde(borrow, default)]
    value: Option<&'a RawValue>,
}

/// A substitution of a byte range of the text.
struct Splice {
    start: usize,
    end: usize,
    text: String,
}

fn range_of(base: &str, raw: &RawValue) -> Option<(usize, usize)> {
    let text = raw.get();
    let offset = (text.as_ptr() as usize).checked_sub(base.as_ptr() as usize)?;
    Some((offset, offset + text.len()))
}

fn invalid<E>(_: E) -> ScrubError {
    ScrubError::Invalid
}

fn parse_raw<'a, T: Deserialize<'a>>(raw: &'a RawValue) -> Result<T, ScrubError> {
    serde_json::from_str(raw.get()).map_err(invalid)
}

/// Splices that remove the value of each scrubbed key of `attributes`.
fn attribute_splices(
    base: &str,
    keys: &HashSet<String>,
    attributes: &[&RawValue],
    splices: &mut Vec<Splice>,
) -> Result<(), ScrubError> {
    for pair in attributes {
        let kv: JsonKeyValue<'_> = parse_raw(pair)?;
        if keys.contains(kv.key.as_ref())
            && let Some(value) = kv.value
        {
            let (start, end) = range_of(base, value).ok_or(ScrubError::Invalid)?;
            splices.push(Splice {
                start,
                end,
                text: "{}".to_owned(),
            });
        }
    }
    Ok(())
}

/// The raw positions of the spans the decoder rejected whose trace id is
/// tombstoned (`accepted` holds the raw positions of the decoded spans).
fn rejected_tombstoned(
    body: &[u8],
    accepted: &[u32],
    tombstoned: &HashSet<TraceId>,
) -> Result<BTreeSet<u32>, ScrubError> {
    let mut hits = BTreeSet::new();
    if tombstoned.is_empty() {
        return Ok(hits);
    }
    let accepted: HashSet<u32> = accepted.iter().copied().collect();
    let repaired = crate::json::repair(body);
    let located = crate::json::rename_raw_value_keys(&repaired);
    let root: JsonRoot<'_> = serde_json::from_str(&located).map_err(invalid)?;
    let mut position: u32 = 0;
    for raw_group in &root.resource_spans {
        let group: JsonGroup<'_> = parse_raw(raw_group)?;
        for raw_scope_spans in &group.scope_spans {
            let scope_spans: JsonScopeSpans<'_> = parse_raw(raw_scope_spans)?;
            for raw_span in &scope_spans.spans {
                let this = position;
                position += 1;
                if accepted.contains(&this) {
                    continue;
                }
                let span: JsonSpan<'_> = parse_raw(raw_span)?;
                let trace = span
                    .trace_id
                    .and_then(|raw| serde_json::from_str::<Cow<'_, str>>(raw.get()).ok())
                    .and_then(|text| otlp::json::trace_id_of(text.as_ref()))
                    .map(TraceId::from_bytes);
                if trace.is_some_and(|trace| tombstoned.contains(&trace)) {
                    hits.insert(this);
                }
            }
        }
    }
    Ok(hits)
}

fn rewrite_json(
    body: &[u8],
    keys: &HashSet<String>,
    removed: &BTreeSet<u32>,
    accepted: Option<&[u32]>,
    rejected_hits: &BTreeSet<u32>,
) -> Result<Vec<u8>, ScrubError> {
    // `removed` counts decoded spans; rewriting walks the body's raw spans.
    let removed: BTreeSet<u32> = match accepted {
        None => removed.clone(),
        Some(accepted) => removed
            .iter()
            .map(|&decoded| {
                usize::try_from(decoded)
                    .ok()
                    .and_then(|index| accepted.get(index).copied())
                    .ok_or(ScrubError::Mismatch)
            })
            .collect::<Result<_, _>>()?,
    };
    let repaired = crate::json::repair(body);
    // Byte ranges are found in `base` and applied to the text it stands for.
    let located = crate::json::rename_raw_value_keys(&repaired);
    let base: &str = &located;
    let root: JsonRoot<'_> = serde_json::from_str(base).map_err(invalid)?;
    let mut splices: Vec<Splice> = Vec::new();
    let mut position: u32 = 0;
    for raw_group in &root.resource_spans {
        let group: JsonGroup<'_> = parse_raw(raw_group)?;
        if let Some(resource) = group.resource {
            let attributes: JsonAttributes<'_> = parse_raw(resource)?;
            attribute_splices(base, keys, &attributes.attributes, &mut splices)?;
        }
        for raw_scope_spans in &group.scope_spans {
            let scope_spans: JsonScopeSpans<'_> = parse_raw(raw_scope_spans)?;
            if let Some(scope) = scope_spans.scope {
                let attributes: JsonAttributes<'_> = parse_raw(scope)?;
                attribute_splices(base, keys, &attributes.attributes, &mut splices)?;
            }
            for raw_span in &scope_spans.spans {
                let span: JsonSpan<'_> = parse_raw(raw_span)?;
                let this = position;
                position += 1;
                if rejected_hits.contains(&this) {
                    // A span the decoder rejected: its bytes go, and a stub
                    // that is rejected too keeps every other span's place.
                    let (start, end) = range_of(base, raw_span).ok_or(ScrubError::Invalid)?;
                    splices.push(Splice {
                        start,
                        end,
                        text: "{\"traceId\":0}".to_owned(),
                    });
                    continue;
                }
                if removed.contains(&this) {
                    // Its ids alone, so its position stays.
                    let (start, end) = range_of(base, raw_span).ok_or(ScrubError::Invalid)?;
                    let trace = span.trace_id.map_or("\"\"", RawValue::get);
                    let id = span.span_id.map_or("\"\"", RawValue::get);
                    splices.push(Splice {
                        start,
                        end,
                        text: format!("{{\"traceId\":{trace},\"spanId\":{id}}}"),
                    });
                    continue;
                }
                attribute_splices(base, keys, &span.attributes, &mut splices)?;
                for raw_nested in span.events.iter().chain(&span.links) {
                    let nested: JsonAttributes<'_> = parse_raw(raw_nested)?;
                    attribute_splices(base, keys, &nested.attributes, &mut splices)?;
                }
            }
        }
    }
    splices.sort_by_key(|s| s.start);
    let mut out = String::with_capacity(repaired.len());
    let mut at = 0_usize;
    for splice in splices {
        out.push_str(repaired.get(at..splice.start).ok_or(ScrubError::Invalid)?);
        out.push_str(&splice.text);
        at = splice.end;
    }
    out.push_str(repaired.get(at..).ok_or(ScrubError::Invalid)?);
    Ok(out.into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::otlp::proto::{
        AnyValue, Event, Link, Resource, ResourceSpans, ScopeSpans, Span, Value,
    };

    fn pair(key: &str, value: &str) -> KeyValue {
        KeyValue {
            key: Bytes::from(key.to_owned()),
            value: Some(AnyValue {
                value: Some(Value::StringValue(Bytes::from(value.to_owned()))),
            }),
        }
    }

    fn keys(list: &[&str]) -> HashSet<String> {
        list.iter().map(|k| (*k).to_owned()).collect()
    }

    fn request() -> ExportTraceServiceRequest {
        let span = |id: u8, attrs: Vec<KeyValue>| Span {
            trace_id: Bytes::copy_from_slice(&[id; 16]),
            span_id: Bytes::copy_from_slice(&[id; 8]),
            start_time_unix_nano: 1_793_000_000_000_000_000,
            attributes: attrs,
            events: vec![Event {
                name: Bytes::from_static(b"e"),
                attributes: vec![pair("user.email", "ev@example.invalid")],
                ..Event::default()
            }],
            links: vec![Link {
                trace_id: Bytes::copy_from_slice(&[9; 16]),
                span_id: Bytes::copy_from_slice(&[9; 8]),
                attributes: vec![
                    pair("user.email", "link@example.invalid"),
                    pair("kept", "k"),
                ],
                ..Link::default()
            }],
            ..Span::default()
        };
        ExportTraceServiceRequest {
            resource_spans: vec![ResourceSpans {
                resource: Some(Resource {
                    attributes: vec![pair("user.email", "res@example.invalid"), pair("svc", "s")],
                    dropped_attributes_count: 0,
                }),
                scope_spans: vec![ScopeSpans {
                    scope: None,
                    spans: vec![
                        span(
                            1,
                            vec![pair("user.email", "a@example.invalid"), pair("n", "v")],
                        ),
                        span(2, vec![pair("n", "w")]),
                    ],
                }],
            }],
        }
    }

    fn contains(body: &[u8], needle: &str) -> bool {
        memchr::memmem::find(body, needle.as_bytes()).is_some()
    }

    #[test]
    fn a_protobuf_body_loses_values_and_keeps_every_other_byte() {
        let original = request();
        let body = original.encode_to_vec();
        let scrub_keys = keys(&["user.email"]);
        let rewritten = rewrite_proto(&body, &scrub_keys, &BTreeSet::new()).unwrap();
        assert!(!contains(&rewritten, "example.invalid"));
        assert!(contains(&rewritten, "user.email"));
        let decoded = ExportTraceServiceRequest::decode(rewritten.as_slice()).unwrap();
        let span = &decoded.resource_spans[0].scope_spans[0].spans[0];
        assert_eq!(span.attributes[1], pair("n", "v"));
        assert_eq!(span.attributes[0].key, Bytes::from_static(b"user.email"));
        assert_eq!(span.attributes[0].value, None);
        assert_eq!(span.links[0].attributes[1], pair("kept", "k"));
        verify(
            &original,
            &rewritten,
            OtlpFormat::Protobuf,
            6,
            &scrub_keys,
            &BTreeSet::new(),
        )
        .unwrap();
    }

    #[test]
    fn protobuf_unknown_fields_survive_the_walk() {
        let body = {
            let mut bytes = request().encode_to_vec();
            // An unknown length-delimited field (99) at the top level.
            bytes.extend_from_slice(&[0x9a, 0x06, 0x03, b'x', b'y', b'z']);
            bytes
        };
        let rewritten = rewrite_proto(&body, &keys(&["user.email"]), &BTreeSet::new()).unwrap();
        assert!(rewritten.ends_with(&[0x9a, 0x06, 0x03, b'x', b'y', b'z']));
    }

    #[test]
    fn tombstoned_spans_keep_only_their_ids_and_position() {
        let original = request();
        let body = original.encode_to_vec();
        let removed: BTreeSet<u32> = [0].into();
        let rewritten = rewrite_proto(&body, &HashSet::new(), &removed).unwrap();
        let decoded = ExportTraceServiceRequest::decode(rewritten.as_slice()).unwrap();
        let spans = &decoded.resource_spans[0].scope_spans[0].spans;
        assert_eq!(spans.len(), 2);
        assert_eq!(
            spans[0].trace_id,
            original.resource_spans[0].scope_spans[0].spans[0].trace_id
        );
        assert_eq!(spans[0].attributes.len(), 0);
        assert_eq!(spans[1], original.resource_spans[0].scope_spans[0].spans[1]);
        assert!(!contains(&rewritten, "a@example.invalid"));
    }

    #[test]
    fn json_splicing_keeps_number_tokens_and_unknown_fields() {
        let text = br#"{"resourceSpans":[{"resource":{"attributes":[{"key":"user.email","value":{"stringValue":"a@example.invalid"}}]},"scopeSpans":[{"spans":[{"traceId":"0102030405060708090a0b0c0d0e0f10","spanId":"0102030405060708","name":"n","startTimeUnixNano":"1793000000000000000","attributes":[{"key":"user.email","value":{"stringValue":"b@example.invalid"}},{"key":"x","value":{"doubleValue":1.50e+02,"extraField":1}}]}]}],"future":[1E-3]}]}"#;
        let scrub_keys = keys(&["user.email"]);
        let rewritten =
            rewrite_json(text, &scrub_keys, &BTreeSet::new(), None, &BTreeSet::new()).unwrap();
        let out = std::str::from_utf8(&rewritten).unwrap();
        assert!(!out.contains("example.invalid"), "{out}");
        assert!(out.contains("1.50e+02"), "{out}");
        assert!(out.contains(r#""future":[1E-3]"#), "{out}");
        assert!(out.contains("\"extraField\":1"), "{out}");
        let decoded = decode_body(text, OtlpFormat::Json, 6).unwrap();
        verify(
            &decoded,
            &rewritten,
            OtlpFormat::Json,
            6,
            &scrub_keys,
            &BTreeSet::new(),
        )
        .unwrap();
    }

    #[test]
    fn a_tombstone_rewrite_leaves_the_keys_to_be_scrubbed_later() {
        let original = request();
        let body = original.encode_to_vec();
        let envelope = |redacted: Vec<String>| ArchiveEnvelope {
            request_id: orrery_core::ids::RequestId::new_v7(),
            received_at: orrery_core::time::Timestamp::now(),
            workspace_id: orrery_core::ids::WorkspaceId::new_v7(),
            protocol: ArchiveProtocol::OtlpHttpProtobuf,
            path: "/v1/traces".to_owned(),
            content_type: None,
            content_encoding: None,
            project_hint: None,
            seq_base: 1,
            seq_count: 2,
            mapping_rules: 6,
            rejected_feedback: Vec::new(),
            feedback_materialized: false,
            redacted_keys: redacted,
            scrubbed_ops: Vec::new(),
            scrubbed: false,
        };
        let doomed = HashSet::from([TraceId::from_bytes([1; 16])]);
        let inner = |outcome: Result<Scrubbed, ScrubError>| match outcome.unwrap() {
            Scrubbed::Replaced(record) => record,
            other => panic!("{other:?}"),
        };
        // A tombstone inside the delay: the span goes, the keys stay.
        let early = inner(scrub_decoded(
            &body,
            OtlpFormat::Protobuf,
            6,
            &HashSet::new(),
            &doomed,
            envelope(vec!["user.email".to_owned()]),
        ));
        assert_eq!(early.envelope.scrubbed_ops, vec![0]);
        assert!(!early.envelope.scrubbed);
        assert!(contains(&early.body, "res@example.invalid"));
        // Past the delay the keys go too, and the record is marked done.
        let late = inner(scrub_decoded(
            &early.body,
            OtlpFormat::Protobuf,
            6,
            &keys(&["user.email"]),
            &HashSet::new(),
            early.envelope.clone(),
        ));
        assert!(late.envelope.scrubbed);
        assert!(!contains(&late.body, "res@example.invalid"));
    }

    /// One group of spans in OTLP/JSON; a span of `bad` decodes as a
    /// rejected span (its name is a number).
    fn json_body(spans: &[(u8, &str, bool)]) -> Vec<u8> {
        let spans: Vec<String> = spans
            .iter()
            .map(|(id, content, bad)| {
                let name = if *bad { "1".to_owned() } else { format!("\"{content}\"") };
                format!(
                    "{{\"traceId\":\"{id:02x}{id:02x}{id:02x}{id:02x}{id:02x}{id:02x}{id:02x}{id:02x}\
                     {id:02x}{id:02x}{id:02x}{id:02x}{id:02x}{id:02x}{id:02x}{id:02x}\",\
                     \"spanId\":\"{id:02x}{id:02x}{id:02x}{id:02x}{id:02x}{id:02x}{id:02x}{id:02x}\",\
                     \"name\":{name},\"startTimeUnixNano\":\"1793000000000000000\",\
                     \"attributes\":[{{\"key\":\"secret\",\"value\":{{\"stringValue\":\"{content}\"}}}}]}}"
                )
            })
            .collect();
        format!(
            "{{\"resourceSpans\":[{{\"scopeSpans\":[{{\"spans\":[{}]}}]}}]}}",
            spans.join(",")
        )
        .into_bytes()
    }

    fn scrubbed_json(body: &[u8], doomed: u8) -> ArchiveRecord {
        let tombstoned = HashSet::from([TraceId::from_bytes([doomed; 16])]);
        let envelope = ArchiveEnvelope {
            request_id: orrery_core::ids::RequestId::new_v7(),
            received_at: orrery_core::time::Timestamp::now(),
            workspace_id: orrery_core::ids::WorkspaceId::new_v7(),
            protocol: ArchiveProtocol::OtlpHttpJson,
            path: "/v1/traces".to_owned(),
            content_type: None,
            content_encoding: None,
            project_hint: None,
            seq_base: 1,
            seq_count: 3,
            mapping_rules: 6,
            rejected_feedback: Vec::new(),
            feedback_materialized: false,
            redacted_keys: Vec::new(),
            scrubbed_ops: Vec::new(),
            scrubbed: false,
        };
        match scrub_decoded(
            body,
            OtlpFormat::Json,
            6,
            &HashSet::new(),
            &tombstoned,
            envelope,
        )
        .unwrap()
        {
            Scrubbed::Replaced(record) => *record,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_json_span_the_decoder_rejected_does_not_shift_the_positions() {
        // Rejected span, tombstoned span, kept span: the tombstoned one is
        // decoded position 0 but raw position 1.
        let body = json_body(&[
            (7, "keptrejected", true),
            (3, "SECRETVALUE", false),
            (9, "keptvalue", false),
        ]);
        let record = scrubbed_json(&body, 3);
        assert_eq!(record.envelope.scrubbed_ops, vec![0]);
        let text = String::from_utf8_lossy(&record.body);
        assert!(!text.contains("SECRETVALUE"), "{text}");
        assert!(text.contains("keptrejected"), "{text}");
        assert!(text.contains("keptvalue"), "{text}");
    }

    #[test]
    fn a_rejected_span_of_a_tombstoned_trace_loses_its_bytes() {
        // Two spans of the tombstoned trace, the first rejected, and a kept
        // span: the rejected span's content goes, and the others keep their
        // places (the tombstoned decoded span is at decoded position 0).
        let body = json_body(&[
            (3, "SECRETREJECTED", true),
            (3, "SECRETDECODED", false),
            (9, "keptvalue", false),
        ]);
        let record = scrubbed_json(&body, 3);
        assert_eq!(record.envelope.scrubbed_ops, vec![0]);
        let text = String::from_utf8_lossy(&record.body);
        assert!(!text.contains("SECRETREJECTED"), "{text}");
        assert!(!text.contains("SECRETDECODED"), "{text}");
        assert!(text.contains("keptvalue"), "{text}");
        // Replayed, it decodes to the two positions: the stub stays rejected.
        let decoded = otlp::json::decode(&record.body).unwrap();
        assert_eq!(decoded.raw_positions, vec![1, 2], "{text}");
        assert_eq!(decoded.rejected.len(), 1);
    }

    #[test]
    fn the_gate_refuses_a_removed_position_left_with_content() {
        let original = request();
        let body = original.encode_to_vec();
        // The rewrite skipped the position the gate was told is removed.
        let rewritten = rewrite_proto(&body, &HashSet::new(), &BTreeSet::new()).unwrap();
        assert!(matches!(
            verify(
                &original,
                &rewritten,
                OtlpFormat::Protobuf,
                6,
                &HashSet::new(),
                &[0_u32].into_iter().collect(),
            ),
            Err(ScrubError::Mismatch)
        ));
    }

    #[test]
    fn the_gate_refuses_a_value_left_under_a_key_it_was_told_to_remove() {
        let original = request();
        let body = original.encode_to_vec();
        // Nothing was removed; the normalized forms still match (the key is
        // redacted in both), so only the value check catches this.
        let unchanged = rewrite_proto(&body, &HashSet::new(), &BTreeSet::new()).unwrap();
        assert!(matches!(
            verify(
                &original,
                &unchanged,
                OtlpFormat::Protobuf,
                6,
                &keys(&["user.email"]),
                &BTreeSet::new(),
            ),
            Err(ScrubError::Mismatch)
        ));
    }

    #[test]
    fn a_mismatch_is_detected() {
        let original = request();
        let body = original.encode_to_vec();
        // Drop another attribute too: a bug the gate must catch.
        let wrong = rewrite_proto(&body, &keys(&["n"]), &BTreeSet::new()).unwrap();
        assert!(matches!(
            verify(
                &original,
                &wrong,
                OtlpFormat::Protobuf,
                6,
                &keys(&["user.email"]),
                &BTreeSet::new()
            ),
            Err(ScrubError::Mismatch)
        ));
    }

    #[test]
    fn scrubbing_every_captured_fixture_holds_the_gate() {
        for entry in
            std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/otlp")).unwrap()
        {
            let path = entry.unwrap().path();
            if path.extension().is_none_or(|e| e != "json") {
                continue;
            }
            let body = std::fs::read(&path).unwrap();
            let scrub_keys = keys(&["user.email", "user.account_id", "service.name"]);
            let original = decode_body(&body, OtlpFormat::Json, 6).unwrap();
            let rewritten =
                rewrite_json(&body, &scrub_keys, &BTreeSet::new(), None, &BTreeSet::new()).unwrap();
            verify(
                &original,
                &rewritten,
                OtlpFormat::Json,
                6,
                &scrub_keys,
                &BTreeSet::new(),
            )
            .unwrap_or_else(|err| panic!("{path:?}: {err}"));
            // And as protobuf.
            let proto = original.encode_to_vec();
            let rewritten = rewrite_proto(&proto, &scrub_keys, &BTreeSet::new()).unwrap();
            verify(
                &original,
                &rewritten,
                OtlpFormat::Protobuf,
                6,
                &scrub_keys,
                &BTreeSet::new(),
            )
            .unwrap_or_else(|err| panic!("{path:?}: {err}"));
        }
    }
}
