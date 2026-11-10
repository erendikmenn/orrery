//! The OTLP endpoint of [`Ingest`] (`docs/architecture.md` sections 5.2
//! and 11.3): OTLP/HTTP with protobuf or JSON bodies, and the message of
//! an OTLP/gRPC `Export` call.
//!
//! A request goes through the shared steps: its raw body is read within
//! the limits and the memory budget, decoded and normalized on the
//! blocking pool ([`crate::otlp`]), placed (projects resolved, the start
//! window checked, each span given its event id and `seq`), then archived
//! and written through both group commits. Spans that cannot be stored are
//! rejected one by one and reported in the response (OTLP partial
//! success); the request fails as a whole only when its body cannot be
//! read or a store fails.

use std::collections::{BTreeMap, HashMap};

use bytes::{Buf as _, Bytes};
use futures_util::Stream;
use orrery_blob::ArchiveProtocol;
use orrery_core::ids::{EventId, ProjectId};
use orrery_core::redaction::KeySet;
use orrery_core::run::{EventSource, RunEvent, RunIdentity, event_time};
use orrery_core::seq::SeqBlock;
use prost::Message as _;

use super::decode::Dropped;
use super::drops::DropSummary;
use super::place::Placed;
use super::{InFlight, Ingest, Inner, RequestInfo, blocking, observed};
use crate::body::{self, ContentEncoding};
use crate::error::{IngestError, RejectReason};
use crate::langsmith::op::OpError;
use crate::otlp::json::{self, RejectedSpans};
use crate::otlp::normalize::{NormalizedSpan, RejectedSpan, SpanProject, normalize_redacted};
use crate::otlp::proto::ExportTraceServiceRequest;
use crate::otlp::redact::redact;
use crate::otlp::shape::proto_shape;
use crate::otlp::{self, OtlpFormat};
use crate::shape::{
    OTLP_JSON_VALUE_BYTES, OTLP_MESSAGE_BYTES, Shape, json_array_elements, json_values,
};

/// How an OTLP request arrived.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OtlpTransport {
    /// OTLP/HTTP with a body in this format.
    Http(OtlpFormat),
    /// OTLP/gRPC: the body is the gRPC-framed request message, and
    /// `content_encoding` is its `grpc-encoding`.
    Grpc,
}

/// One OTLP request, as the transport saw it.
#[derive(Clone, Copy, Debug)]
pub struct OtlpRequest<'a> {
    /// The request as every protocol has it. For gRPC, `content_encoding`
    /// is the `grpc-encoding` header and `content_length` is `None`.
    pub info: RequestInfo<'a>,
    /// How it arrived.
    pub transport: OtlpTransport,
    /// The `Langsmith-Project` header, as sent: a project name in UTF-8
    /// (OpenTelemetry exporters send the bytes of `OTEL_EXPORTER_OTLP_HEADERS`
    /// as they are).
    pub project: Option<&'a [u8]>,
}

/// What happened to the spans of an acknowledged OTLP request.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OtlpOutcome {
    /// Spans written.
    pub accepted: usize,
    /// Spans that were not.
    pub rejected: usize,
    /// Why they were not, without request contents (OTLP partial
    /// success `error_message`); `None` when every span was written.
    pub message: Option<String>,
}

/// The largest gRPC message frame header: the compressed flag and the
/// length.
const GRPC_FRAME_HEADER: usize = 5;

/// The message of a unary gRPC request body: exactly one length-prefixed
/// message, and whether it is compressed.
fn grpc_message(mut frame: Bytes) -> Result<(Bytes, bool), IngestError> {
    if frame.len() < GRPC_FRAME_HEADER {
        return Err(IngestError::Unreadable(
            "the gRPC message frame is incomplete",
        ));
    }
    let compressed = match frame.get_u8() {
        0 => false,
        1 => true,
        _ => return Err(IngestError::Unreadable("the gRPC message frame is invalid")),
    };
    let length = usize::try_from(frame.get_u32())
        .map_err(|_| IngestError::Unreadable("the gRPC message frame is invalid"))?;
    if frame.len() != length {
        return Err(IngestError::Unreadable(
            "the gRPC request must hold exactly one message",
        ));
    }
    Ok((frame, compressed))
}

/// Bytes a decoded body of `decoded` bytes takes while it is decoded and
/// normalized, on top of the raw body: the decoded text, the decoded
/// messages (protobuf slices the text; a JSON tree takes several times
/// it) and the normalized events (about twice the text: payloads and raw
/// attributes). Capped at twice the decoded limit, which the memory
/// budget always holds on top of the largest body (configuration
/// invariant), so a request within the limits is never refused for its
/// estimate; at least the two copies already reserved while decoding.
fn decoding_bytes(decoded: usize, format: OtlpFormat, max_decoded: usize) -> usize {
    let factor = match format {
        OtlpFormat::Protobuf => 4,
        OtlpFormat::Json => 6,
    };
    decoded
        .saturating_mul(factor)
        .min(max_decoded.saturating_mul(2))
        .max(decoded.saturating_mul(2))
}

/// The OTLP/JSON path to spans: resource spans, scope spans, spans
/// (OTLP/JSON accepts the protobuf field names too).
const JSON_SPANS: &[&[&str]] = &[
    &["resourceSpans", "resource_spans"],
    &["scopeSpans", "scope_spans"],
    &["spans"],
];

/// What a decoded body decodes into, and the memory of each of its
/// values ([`crate::shape`]).
fn otlp_shape(body: &[u8], format: OtlpFormat) -> (Shape, usize) {
    match format {
        OtlpFormat::Protobuf => (proto_shape(body), OTLP_MESSAGE_BYTES),
        OtlpFormat::Json => {
            let text = crate::json::repair(body);
            let shape = Shape {
                operations: json_array_elements(&text, JSON_SPANS),
                values: json_values(text.as_bytes()),
            };
            (shape, OTLP_JSON_VALUE_BYTES)
        }
    }
}

/// A decoded request: its spans, normalized, in order, and the spans its
/// JSON body could not express.
struct Decoded {
    spans: Vec<Result<NormalizedSpan, RejectedSpan>>,
    json_rejected: Vec<RejectedSpans>,
    /// The attribute keys removed, sorted.
    removed: Vec<String>,
}

fn decode(body: &Bytes, format: OtlpFormat, keys: &KeySet) -> Result<Decoded, IngestError> {
    let (mut request, json_rejected) = match format {
        OtlpFormat::Protobuf => (
            ExportTraceServiceRequest::decode(body.clone())
                .map_err(|_| IngestError::Unreadable("the body is not an OTLP protobuf request"))?,
            Vec::new(),
        ),
        OtlpFormat::Json => {
            let decoded = json::decode(body)?;
            (decoded.request, decoded.rejected)
        }
    };
    let redactions = redact(&mut request, keys);
    Ok(Decoded {
        spans: normalize_redacted(&request, &redactions),
        json_rejected,
        removed: redactions.keys.into_iter().collect(),
    })
}

/// The partial-success message: how many spans were rejected, and why.
fn rejection_message(total: usize, rejected: &[(RejectReason, &'static str, usize)]) -> String {
    let count: usize = rejected.iter().map(|(_, _, n)| n).sum();
    let mut reasons: BTreeMap<&'static str, usize> = BTreeMap::new();
    for (_, detail, n) in rejected {
        *reasons.entry(detail).or_default() += n;
    }
    let mut reasons: Vec<(&'static str, usize)> = reasons.into_iter().collect();
    reasons.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    let reasons: Vec<String> = reasons
        .into_iter()
        .map(|(detail, n)| format!("{detail} ({n})"))
        .collect();
    format!("{count} of {total} spans rejected: {}", reasons.join("; "))
}

impl Ingest {
    /// Ingests an OTLP trace export: `POST /v1/traces`,
    /// `POST /langsmith/otel/v1/traces`, or the gRPC `TraceService/Export`.
    pub async fn otlp<S, E>(
        &self,
        request: OtlpRequest<'_>,
        body: S,
    ) -> Result<OtlpOutcome, IngestError>
    where
        S: Stream<Item = Result<Bytes, E>> + Unpin,
    {
        let protocol = match request.transport {
            OtlpTransport::Http(OtlpFormat::Protobuf) => ArchiveProtocol::OtlpHttpProtobuf,
            OtlpTransport::Http(OtlpFormat::Json) => ArchiveProtocol::OtlpHttpJson,
            OtlpTransport::Grpc => ArchiveProtocol::OtlpGrpc,
        };
        observed(
            protocol,
            self.otlp_unobserved(request, protocol, body).await,
        )
    }

    async fn otlp_unobserved<S, E>(
        &self,
        request: OtlpRequest<'_>,
        protocol: ArchiveProtocol,
        body: S,
    ) -> Result<OtlpOutcome, IngestError>
    where
        S: Stream<Item = Result<Bytes, E>> + Unpin,
    {
        let not_a_name =
            || IngestError::Invalid("the Langsmith-Project header is not a project name");
        let project = request
            .project
            .map(|bytes| std::str::from_utf8(bytes).map_err(|_| not_a_name()))
            .transpose()?
            .map(str::trim)
            .filter(|p| !p.is_empty());
        if project.is_some_and(|p| {
            p.len() > crate::langsmith::op::MAX_PROJECT_NAME_BYTES || p.contains('\0')
        }) {
            return Err(not_a_name());
        }
        let mut info = request.info;
        if request.transport == OtlpTransport::Grpc {
            // The archive keeps the message; its encoding is the frame's.
            info.content_encoding = None;
        }
        let mut in_flight = self.inner.receive(info, body, protocol).await?;
        in_flight.mapping_rules = otlp::MAPPING_RULES;
        in_flight.project_hint = project.map(str::to_owned);
        let format = match request.transport {
            OtlpTransport::Http(format) => format,
            OtlpTransport::Grpc => {
                let (message, compressed) = grpc_message(in_flight.raw.clone())?;
                let grpc_encoding = request.info.content_encoding;
                in_flight.encoding = if compressed {
                    match ContentEncoding::from_header(grpc_encoding)? {
                        ContentEncoding::Identity => {
                            return Err(IngestError::Unreadable(
                                "a compressed gRPC message needs a grpc-encoding",
                            ));
                        }
                        encoding => encoding,
                    }
                } else {
                    ContentEncoding::Identity
                };
                in_flight.content_encoding = compressed
                    .then(|| grpc_encoding.map(str::to_owned))
                    .flatten();
                in_flight.content_type = Some("application/grpc".to_owned());
                in_flight.raw = message;
                OtlpFormat::Protobuf
            }
        };
        let span = in_flight.span.clone();
        tracing::Instrument::instrument(self.inner.ingest_otlp(in_flight, format), span).await
    }
}

impl Inner {
    /// Decodes and ingests an OTLP request whose body (for gRPC, the
    /// message) was read.
    pub(super) async fn ingest_otlp(
        &self,
        mut request: InFlight,
        format: OtlpFormat,
    ) -> Result<OtlpOutcome, IngestError> {
        let held = request.raw.len();
        let body = body::decode_to_bytes(
            request.raw.clone(),
            request.encoding,
            self.config.body,
            &mut request.reservation,
            held,
        )
        .await?;
        request
            .reservation
            .ensure(held.saturating_add(decoding_bytes(
                body.len(),
                format,
                self.config.body.max_decoded_bytes,
            )))
            .await?;
        let (shape, value_bytes) = {
            let body = body.clone();
            blocking(move || Ok(otlp_shape(&body, format))).await?
        };
        self.admit(&mut request, shape, value_bytes).await?;
        let keys = match &request.redaction {
            Some(keys) => keys.clone(),
            None => self.redaction.effective(&request.scope).await?,
        };
        let rules = request.mapping_rules;
        let decoded = blocking(move || {
            crate::json::with_mapping_rules(rules, || decode(&body, format, &keys))
        })
        .await?;
        request.removed_keys = decoded.removed.clone();
        let json_rejected: usize = decoded.json_rejected.iter().map(|r| r.count).sum();
        let total = decoded.spans.len() + json_rejected;
        if total == 0 {
            return Ok(OtlpOutcome::default());
        }
        let operations = u32::try_from(decoded.spans.len())
            .map_err(|_| IngestError::Invalid("the request holds too many spans"))?;
        let seq = self.seq_for(&request, operations)?;
        request.urgent |= total == 1;

        let mut placed = self.place_spans(&request, seq, decoded.spans).await?;
        self.fence_placed(&request, &mut placed).await?;
        let mut rejected: Vec<(RejectReason, &'static str, usize)> = placed
            .iter()
            .filter_map(|placed| match placed {
                Placed::Dropped(dropped) => Some((
                    dropped.reason,
                    dropped.detail.map_or("rejected", |d| d.problem),
                    1,
                )),
                _ => None,
            })
            .collect();
        let mut drops = DropSummary::default();
        for json_rejection in &decoded.json_rejected {
            rejected.push((
                RejectReason::InvalidField,
                "a field has the wrong type",
                json_rejection.count,
            ));
            let dropped = Dropped {
                reason: RejectReason::InvalidField,
                run_id: None,
                detail: Some(OpError::new(
                    json_rejection.error.field,
                    json_rejection.error.problem,
                )),
            };
            drops.add_many(&dropped, json_rejection.count);
        }
        let outcome = self.commit(request, seq, placed, Vec::new(), drops).await?;
        tracing::debug!(
            accepted = outcome.accepted,
            rejected = outcome.rejected,
            "OTLP export ingested"
        );
        Ok(OtlpOutcome {
            accepted: outcome.accepted,
            rejected: outcome.rejected,
            message: (outcome.rejected > 0).then(|| rejection_message(total, &rejected)),
        })
    }

    /// Resolves each project a request's spans name once.
    async fn span_projects(
        &self,
        request: &InFlight,
        spans: &[Result<NormalizedSpan, RejectedSpan>],
    ) -> Result<Vec<Result<ProjectId, RejectReason>>, IngestError> {
        let scope = &request.scope;
        let header = request.project_hint.as_deref();
        let mut by_id: HashMap<ProjectId, bool> = HashMap::new();
        let mut by_name: HashMap<String, Result<ProjectId, RejectReason>> = HashMap::new();
        let mut resolved = Vec::with_capacity(spans.len());
        for span in spans {
            let Ok(span) = span else {
                resolved.push(Err(RejectReason::InvalidField));
                continue;
            };
            let SpanProject {
                session_id,
                session_name,
                resource_project,
            } = &span.project;
            if let Some(id) = session_id {
                let exists = if let Some(exists) = by_id.get(id) {
                    *exists
                } else {
                    let exists = self.projects.exists(scope, *id).await?;
                    by_id.insert(*id, exists);
                    exists
                };
                resolved.push(if exists {
                    Ok(*id)
                } else {
                    Err(RejectReason::UnknownProject)
                });
                continue;
            }
            let name = session_name
                .as_deref()
                .or(header)
                .or(resource_project.as_deref())
                .unwrap_or(orrery_meta::DEFAULT_PROJECT_NAME);
            let id = if let Some(id) = by_name.get(name) {
                *id
            } else {
                let id = self.named_project(request, name).await?;
                by_name.insert(name.to_owned(), id);
                id
            };
            resolved.push(id);
        }
        Ok(resolved)
    }

    /// Turns normalized spans into events, or drops.
    async fn place_spans(
        &self,
        request: &InFlight,
        seq: SeqBlock,
        spans: Vec<Result<NormalizedSpan, RejectedSpan>>,
    ) -> Result<Vec<Placed>, IngestError> {
        let projects = self.span_projects(request, &spans).await?;
        let earliest = request
            .received_at
            .saturating_sub(self.config.max_start_age);
        let latest = request
            .received_at
            .saturating_add(self.config.max_start_ahead);
        let dropped = |reason, run_id, detail| {
            Placed::Dropped(Dropped {
                reason,
                run_id,
                detail: Some(OpError::new("span", detail)),
            })
        };
        Ok((0_u32..)
            .zip(spans.into_iter().zip(projects))
            .map(|(index, (span, project))| {
                if request.scrubbed_ops.contains(&index) {
                    return Placed::Dropped(Dropped::new(RejectReason::TraceDeleted, None));
                }
                let span = match span {
                    Ok(span) => span,
                    Err(rejected) => {
                        return dropped(rejected.reason, rejected.run_id, rejected.detail);
                    }
                };
                let Ok(project) = project else {
                    return dropped(
                        RejectReason::UnknownProject,
                        Some(span.run_id),
                        "unknown langsmith.trace.session_id",
                    );
                };
                if span.start_time < earliest || span.start_time > latest {
                    return dropped(
                        RejectReason::OutOfWindow,
                        Some(span.run_id),
                        "start time outside the accepted window",
                    );
                }
                let identity = RunIdentity {
                    workspace_id: request.scope.workspace_id(),
                    project_id: project,
                    trace_id: span.trace_id,
                    run_id: span.run_id,
                    start_time: span.start_time,
                };
                let event = RunEvent {
                    identity,
                    event_id: EventId::derive(request.request_id, index),
                    seq: seq.base + u64::from(index),
                    kind: span.kind,
                    event_time: event_time(
                        span.kind,
                        span.start_time,
                        span.fields.end_time,
                        None,
                        request.received_at,
                    ),
                    received_at: request.received_at,
                    source: EventSource::Otlp,
                    request_id: request.request_id,
                    fields: span.fields,
                };
                Placed::Event(event, Vec::new())
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grpc_frames_hold_exactly_one_message() {
        let frame = |flag: u8, length: u32, body: &[u8]| {
            let mut bytes = vec![flag];
            bytes.extend_from_slice(&length.to_be_bytes());
            bytes.extend_from_slice(body);
            Bytes::from(bytes)
        };
        assert_eq!(
            grpc_message(frame(0, 3, b"abc")).unwrap(),
            (Bytes::from_static(b"abc"), false)
        );
        assert_eq!(
            grpc_message(frame(1, 0, b"")).unwrap(),
            (Bytes::new(), true)
        );
        for bad in [
            Bytes::from_static(b"\x00\x00"),
            frame(2, 3, b"abc"),
            frame(0, 4, b"abc"),
            frame(0, 2, b"abc"),
        ] {
            assert!(matches!(grpc_message(bad), Err(IngestError::Unreadable(_))));
        }
    }

    #[test]
    fn decoding_reservations_stay_within_the_configured_bound() {
        const MIB: usize = 1024 * 1024;
        assert_eq!(
            decoding_bytes(MIB, OtlpFormat::Protobuf, 256 * MIB),
            4 * MIB
        );
        assert_eq!(decoding_bytes(MIB, OtlpFormat::Json, 256 * MIB), 6 * MIB);
        // A body near the decoded limit reserves at most twice the limit.
        assert_eq!(
            decoding_bytes(200 * MIB, OtlpFormat::Json, 256 * MIB),
            512 * MIB
        );
        assert_eq!(
            decoding_bytes(256 * MIB, OtlpFormat::Protobuf, 256 * MIB),
            512 * MIB
        );
    }

    #[test]
    fn the_operation_charge_covers_what_a_span_occupies() {
        use std::mem::size_of;

        use crate::shape::OPERATION_BYTES;
        type Normalized = Result<NormalizedSpan, RejectedSpan>;
        // Decoding: the protobuf span and its normalized form; placing:
        // the normalized span and what it became; committing: that and
        // its event in the write batch.
        let phases = [
            size_of::<crate::otlp::proto::Span>() + size_of::<Normalized>(),
            size_of::<Normalized>() + size_of::<Placed>(),
            size_of::<Placed>() + size_of::<RunEvent>(),
        ];
        for bytes in phases {
            assert!(bytes <= OPERATION_BYTES, "{bytes} bytes per span");
        }
    }

    #[test]
    fn shapes_count_spans_in_both_formats() {
        let json = br#"{"resourceSpans": [{"scopeSpans": [{"spans": [{}, {}, {}]}]}]}"#;
        let (shape, value_bytes) = otlp_shape(json, OtlpFormat::Json);
        assert_eq!(shape.operations, 3);
        assert!(shape.values >= 6);
        assert_eq!(value_bytes, OTLP_JSON_VALUE_BYTES);
        let (shape, value_bytes) = otlp_shape(b"", OtlpFormat::Protobuf);
        assert_eq!(shape, Shape::default());
        assert_eq!(value_bytes, OTLP_MESSAGE_BYTES);
    }

    #[test]
    fn rejection_messages_count_reasons_without_values() {
        let message = rejection_message(
            10,
            &[
                (RejectReason::InvalidId, "invalid trace id", 1),
                (
                    RejectReason::OutOfWindow,
                    "start time outside the accepted window",
                    1,
                ),
                (RejectReason::InvalidId, "invalid trace id", 1),
                (RejectReason::InvalidField, "a field has the wrong type", 3),
            ],
        );
        assert_eq!(
            message,
            "6 of 10 spans rejected: a field has the wrong type (3); invalid trace id (2); \
             start time outside the accepted window (1)"
        );
    }
}
