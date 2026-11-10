//! The archive segment format (`docs/contracts/data-model.md` section 8.4).
//!
//! A segment is one zstd frame (with a content checksum) holding a
//! sequence of records. A record is a big-endian `u32` envelope length,
//! the envelope as JSON, a big-endian `u64` body length and the body bytes
//! exactly as received (still compressed if they arrived compressed).

use std::io::{Read, Write as _};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bytes::Bytes;
use orrery_core::ids::{RequestId, WorkspaceId};
use orrery_core::time::Timestamp;
use serde::{Deserialize, Serialize};

use crate::error::BlobError;

/// The envelope format version written by this build.
pub const ENVELOPE_VERSION: u32 = 1;
/// The longest envelope a reader accepts.
pub const MAX_ENVELOPE_BYTES: usize = 64 * 1024;
/// The longest record body a reader accepts.
pub const MAX_RECORD_BODY_BYTES: u64 = 1024 * 1024 * 1024;

/// What kind of write a record holds, which says how to decode its body.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ArchiveProtocol {
    /// `POST /runs/multipart`: the multipart body as received.
    #[serde(rename = "langsmith-multipart")]
    LangsmithMultipart,
    /// `POST /runs/batch`.
    #[serde(rename = "langsmith-batch")]
    LangsmithBatch,
    /// `POST /runs`.
    #[serde(rename = "langsmith-run")]
    LangsmithRun,
    /// `PATCH /runs/{id}`.
    #[serde(rename = "langsmith-patch")]
    LangsmithPatch,
    /// OTLP/HTTP with a protobuf body.
    #[serde(rename = "otlp-http-protobuf")]
    OtlpHttpProtobuf,
    /// OTLP/HTTP with a JSON body.
    #[serde(rename = "otlp-http-json")]
    OtlpHttpJson,
    /// OTLP/gRPC (the protobuf message).
    #[serde(rename = "otlp-grpc")]
    OtlpGrpc,
    /// `POST /feedback`.
    #[serde(rename = "langsmith-feedback")]
    LangsmithFeedback,
    /// `PATCH /feedback/{id}` (the feedback id is in `path`).
    #[serde(rename = "langsmith-feedback-update")]
    LangsmithFeedbackUpdate,
    /// `DELETE /feedback/{id}` (empty body).
    #[serde(rename = "langsmith-feedback-delete")]
    LangsmithFeedbackDelete,
    /// A normalized feedback write of orrery's own API, annotation queues
    /// or evaluator jobs.
    #[serde(rename = "orrery-feedback")]
    OrreryFeedback,
    /// A tombstone of deleted runs or a deleted project.
    #[serde(rename = "orrery-delete")]
    OrreryDelete,
}

impl ArchiveProtocol {
    /// The name in the envelope (and in metrics).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LangsmithMultipart => "langsmith-multipart",
            Self::LangsmithBatch => "langsmith-batch",
            Self::LangsmithRun => "langsmith-run",
            Self::LangsmithPatch => "langsmith-patch",
            Self::OtlpHttpProtobuf => "otlp-http-protobuf",
            Self::OtlpHttpJson => "otlp-http-json",
            Self::OtlpGrpc => "otlp-grpc",
            Self::LangsmithFeedback => "langsmith-feedback",
            Self::LangsmithFeedbackUpdate => "langsmith-feedback-update",
            Self::LangsmithFeedbackDelete => "langsmith-feedback-delete",
            Self::OrreryFeedback => "orrery-feedback",
            Self::OrreryDelete => "orrery-delete",
        }
    }
}

/// The envelope of one archived request. It never holds credentials: the
/// only request headers it records are the content type and encoding and
/// the project hint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchiveEnvelope {
    /// The request.
    pub request_id: RequestId,
    /// When it was received.
    pub received_at: Timestamp,
    /// Its workspace.
    pub workspace_id: WorkspaceId,
    /// What it is.
    pub protocol: ArchiveProtocol,
    /// The request path.
    pub path: String,
    /// The `Content-Type` header.
    pub content_type: Option<String>,
    /// The `Content-Encoding` header.
    pub content_encoding: Option<String>,
    /// The `Langsmith-Project` header.
    pub project_hint: Option<String>,
    /// The first `seq` of the request's block.
    pub seq_base: u64,
    /// The size of the request's `seq` block.
    pub seq_count: u32,
    /// The version of the attribute mapping rules applied at ingest.
    pub mapping_rules: u32,
    /// The positions, among the feedback entries the body decodes to, of
    /// the entries ingest refused for a reason the body alone does not
    /// tell (a key's feedback config at the time), sorted: replay refuses
    /// the same ones.
    pub rejected_feedback: Vec<u32>,
    /// Feedback is archived as resolved companion rows; raw replay skips it.
    pub feedback_materialized: bool,
    /// The attribute keys removed from the request before mapping, sorted
    /// (`docs/contracts/data-model.md` section 4.4): a replay removes
    /// exactly these.
    pub redacted_keys: Vec<String>,
    /// The positions, among the operations the body decodes to, that the
    /// scrub removed: a replay skips them, keeping the others' `seq`.
    pub scrubbed_ops: Vec<u32>,
    /// The scrub is done with this record's redacted values; a tombstone
    /// rewrite inside the delay leaves it unset.
    pub scrubbed: bool,
}

/// `positions` as a bitmap (bit `i % 8` of byte `i / 8` set for position
/// `i`), base64url without padding.
fn encode_positions(positions: &[u32]) -> Option<String> {
    let last = *positions.iter().max()?;
    let mut bitmap = vec![0_u8; usize::try_from(last / 8).unwrap_or(0) + 1];
    for &position in positions {
        let byte = usize::try_from(position / 8).unwrap_or(usize::MAX);
        if let Some(slot) = bitmap.get_mut(byte) {
            *slot |= 1 << (position % 8);
        }
    }
    Some(URL_SAFE_NO_PAD.encode(bitmap))
}

/// The positions of an [`encode_positions`] bitmap.
fn decode_positions(text: &str) -> Result<Vec<u32>, BlobError> {
    let bitmap = URL_SAFE_NO_PAD
        .decode(text)
        .map_err(|_| BlobError::Corrupt("invalid rejected_feedback"))?;
    let mut positions = Vec::new();
    for (index, byte) in (0_u32..).zip(&bitmap) {
        for bit in 0..8 {
            if byte & (1 << bit) != 0 {
                positions.push(index.saturating_mul(8).saturating_add(bit));
            }
        }
    }
    Ok(positions)
}

/// The JSON form of an envelope.
#[derive(Serialize, Deserialize)]
struct WireEnvelope {
    v: u32,
    request_id: RequestId,
    received_at: Timestamp,
    workspace_id: WorkspaceId,
    protocol: ArchiveProtocol,
    path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    content_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    content_encoding: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    project_hint: Option<String>,
    seq_base: u64,
    seq_count: u32,
    mapping_rules: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rejected_feedback: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    feedback_materialized: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    redacted_keys: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    scrubbed_ops: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    scrubbed: bool,
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde skip predicate takes a reference.
fn is_false(value: &bool) -> bool {
    !value
}

impl ArchiveEnvelope {
    /// The envelope as JSON. Fails when it would exceed
    /// [`MAX_ENVELOPE_BYTES`] (an absurd path or header).
    pub fn to_json(&self) -> Result<Vec<u8>, BlobError> {
        let wire = WireEnvelope {
            v: ENVELOPE_VERSION,
            request_id: self.request_id,
            received_at: self.received_at,
            workspace_id: self.workspace_id,
            protocol: self.protocol,
            path: self.path.clone(),
            content_type: self.content_type.clone(),
            content_encoding: self.content_encoding.clone(),
            project_hint: self.project_hint.clone(),
            seq_base: self.seq_base,
            seq_count: self.seq_count,
            mapping_rules: self.mapping_rules,
            rejected_feedback: encode_positions(&self.rejected_feedback),
            feedback_materialized: self.feedback_materialized,
            redacted_keys: self.redacted_keys.clone(),
            scrubbed_ops: encode_positions(&self.scrubbed_ops),
            scrubbed: self.scrubbed,
        };
        let json =
            serde_json::to_vec(&wire).map_err(|_| BlobError::Internal("envelope encoding"))?;
        if json.len() > MAX_ENVELOPE_BYTES {
            return Err(BlobError::TooLarge {
                limit: MAX_ENVELOPE_BYTES as u64,
            });
        }
        Ok(json)
    }

    fn from_json(json: &[u8]) -> Result<Self, BlobError> {
        let wire: WireEnvelope =
            serde_json::from_slice(json).map_err(|_| BlobError::Corrupt("invalid envelope"))?;
        if wire.v != ENVELOPE_VERSION {
            return Err(BlobError::Corrupt("unknown envelope version"));
        }
        let rejected_feedback = wire
            .rejected_feedback
            .as_deref()
            .map(decode_positions)
            .transpose()?
            .unwrap_or_default();
        Ok(Self {
            request_id: wire.request_id,
            received_at: wire.received_at,
            workspace_id: wire.workspace_id,
            protocol: wire.protocol,
            path: wire.path,
            content_type: wire.content_type,
            content_encoding: wire.content_encoding,
            project_hint: wire.project_hint,
            seq_base: wire.seq_base,
            seq_count: wire.seq_count,
            mapping_rules: wire.mapping_rules,
            rejected_feedback,
            feedback_materialized: wire.feedback_materialized,
            redacted_keys: wire.redacted_keys,
            scrubbed_ops: wire
                .scrubbed_ops
                .as_deref()
                .map(decode_positions)
                .transpose()?
                .unwrap_or_default(),
            scrubbed: wire.scrubbed,
        })
    }
}

/// One archived request: its envelope and its body as received.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchiveRecord {
    /// The envelope.
    pub envelope: ArchiveEnvelope,
    /// The body bytes exactly as received.
    pub body: Bytes,
}

/// Encodes records (envelope JSON and body) as one segment.
pub(crate) fn encode(records: &[(Vec<u8>, Bytes)], level: i32) -> Result<Vec<u8>, BlobError> {
    let failed = |_| BlobError::Internal("segment compression failed");
    let raw: usize = records.iter().map(|(e, b)| 12 + e.len() + b.len()).sum();
    let mut encoder =
        zstd::stream::Encoder::new(Vec::with_capacity(raw / 4 + 64), level).map_err(failed)?;
    encoder.include_checksum(true).map_err(failed)?;
    for (envelope, body) in records {
        let envelope_len =
            u32::try_from(envelope.len()).map_err(|_| BlobError::Internal("envelope too long"))?;
        let body_len =
            u64::try_from(body.len()).map_err(|_| BlobError::Internal("body too long"))?;
        encoder
            .write_all(&envelope_len.to_be_bytes())
            .map_err(failed)?;
        encoder.write_all(envelope).map_err(failed)?;
        encoder.write_all(&body_len.to_be_bytes()).map_err(failed)?;
        encoder.write_all(body).map_err(failed)?;
    }
    encoder.finish().map_err(failed)
}

/// Decodes a segment of the workspace `workspace`, checking every record's
/// envelope against it.
pub(crate) fn decode(
    compressed: &[u8],
    workspace: WorkspaceId,
) -> Result<Vec<ArchiveRecord>, BlobError> {
    let mut reader =
        zstd::stream::Decoder::new(compressed).map_err(|_| BlobError::Corrupt("not zstd"))?;
    let mut records = Vec::new();
    loop {
        let mut len = [0_u8; 4];
        match read_exact_or_end(&mut reader, &mut len)? {
            Read4::End => break,
            Read4::Full => {}
        }
        let envelope_len = usize::try_from(u32::from_be_bytes(len))
            .map_err(|_| BlobError::Corrupt("envelope too long"))?;
        if envelope_len > MAX_ENVELOPE_BYTES {
            return Err(BlobError::Corrupt("envelope too long"));
        }
        let envelope = read_bytes(&mut reader, envelope_len as u64)?;
        let envelope = ArchiveEnvelope::from_json(&envelope)?;
        if envelope.workspace_id != workspace {
            return Err(BlobError::Corrupt("a record of another workspace"));
        }
        let mut len = [0_u8; 8];
        reader
            .read_exact(&mut len)
            .map_err(|_| BlobError::Corrupt("truncated record"))?;
        let body_len = u64::from_be_bytes(len);
        if body_len > MAX_RECORD_BODY_BYTES {
            return Err(BlobError::Corrupt("record body too long"));
        }
        let body = read_bytes(&mut reader, body_len)?;
        records.push(ArchiveRecord {
            envelope,
            body: Bytes::from(body),
        });
    }
    Ok(records)
}

enum Read4 {
    Full,
    End,
}

/// Reads `buf` fully, or reports a clean end of stream before its first
/// byte.
fn read_exact_or_end(reader: &mut impl Read, buf: &mut [u8]) -> Result<Read4, BlobError> {
    let mut filled = 0;
    while filled < buf.len() {
        let rest = buf.get_mut(filled..).unwrap_or_default();
        match reader.read(rest) {
            Ok(0) if filled == 0 => return Ok(Read4::End),
            Ok(0) => return Err(BlobError::Corrupt("truncated record")),
            Ok(n) => filled += n,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return Err(BlobError::Corrupt("invalid zstd stream")),
        }
    }
    Ok(Read4::Full)
}

/// Reads exactly `len` bytes without trusting `len` for the allocation.
fn read_bytes(reader: &mut impl Read, len: u64) -> Result<Vec<u8>, BlobError> {
    let mut bytes = Vec::with_capacity(usize::try_from(len.min(1 << 20)).unwrap_or(0));
    reader
        .take(len)
        .read_to_end(&mut bytes)
        .map_err(|_| BlobError::Corrupt("invalid zstd stream"))?;
    if u64::try_from(bytes.len()).ok() != Some(len) {
        return Err(BlobError::Corrupt("truncated record"));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn envelope(workspace: WorkspaceId, protocol: ArchiveProtocol) -> ArchiveEnvelope {
        ArchiveEnvelope {
            request_id: RequestId::new_v7(),
            received_at: Timestamp::parse("2026-10-27T17:44:24.932410Z").unwrap(),
            workspace_id: workspace,
            protocol,
            path: "/langsmith/runs/multipart".to_owned(),
            content_type: Some("multipart/form-data; boundary=x".to_owned()),
            content_encoding: Some("zstd".to_owned()),
            project_hint: None,
            seq_base: 1_798_000_000_000_000,
            seq_count: 42,
            mapping_rules: 1,
            rejected_feedback: Vec::new(),
            feedback_materialized: false,
            redacted_keys: Vec::new(),
            scrubbed_ops: Vec::new(),
            scrubbed: false,
        }
    }

    #[test]
    fn envelopes_serialize_as_the_contract_shows() {
        let workspace = WorkspaceId::new_v7();
        let envelope = envelope(workspace, ArchiveProtocol::LangsmithMultipart);
        let json: serde_json::Value = serde_json::from_slice(&envelope.to_json().unwrap()).unwrap();
        assert_eq!(json["v"], 1);
        assert_eq!(json["protocol"], "langsmith-multipart");
        assert_eq!(json["received_at"], "2026-10-27T17:44:24.932410Z");
        assert_eq!(json["workspace_id"], workspace.to_string());
        assert_eq!(json["seq_base"], 1_798_000_000_000_000_u64);
        assert_eq!(json["seq_count"], 42);
        assert_eq!(json["mapping_rules"], 1);
        assert_eq!(json["content_encoding"], "zstd");
        assert!(json.get("project_hint").is_none());
        assert!(json.get("rejected_feedback").is_none());
        for (protocol, name) in [
            (ArchiveProtocol::OtlpGrpc, "otlp-grpc"),
            (
                ArchiveProtocol::LangsmithFeedbackDelete,
                "langsmith-feedback-delete",
            ),
            (ArchiveProtocol::OrreryDelete, "orrery-delete"),
        ] {
            assert_eq!(serde_json::to_value(protocol).unwrap(), name);
        }
    }

    #[test]
    fn rejected_feedback_is_a_compact_bitmap() {
        assert_eq!(encode_positions(&[]), None);
        let positions = vec![0, 3, 9, 15, 16];
        let text = encode_positions(&positions).unwrap();
        assert_eq!(decode_positions(&text).unwrap(), positions);
        // Every entry of the largest request fits the envelope.
        let all: Vec<u32> = (0..100_000).collect();
        let envelope = ArchiveEnvelope {
            rejected_feedback: all.clone(),
            feedback_materialized: false,
            redacted_keys: Vec::new(),
            scrubbed_ops: Vec::new(),
            scrubbed: false,
            ..envelope(WorkspaceId::new_v7(), ArchiveProtocol::LangsmithMultipart)
        };
        let json = envelope.to_json().unwrap();
        assert!(json.len() < MAX_ENVELOPE_BYTES);
        assert_eq!(
            ArchiveEnvelope::from_json(&json).unwrap().rejected_feedback,
            all
        );
        assert!(decode_positions("!").is_err());
    }

    #[test]
    fn segments_round_trip() {
        let workspace = WorkspaceId::new_v7();
        let records = [
            ArchiveRecord {
                envelope: envelope(workspace, ArchiveProtocol::LangsmithBatch),
                body: Bytes::from_static(br#"{"post": []}"#),
            },
            ArchiveRecord {
                envelope: ArchiveEnvelope {
                    project_hint: Some("p".to_owned()),
                    ..envelope(workspace, ArchiveProtocol::LangsmithFeedbackDelete)
                },
                body: Bytes::new(),
            },
            ArchiveRecord {
                envelope: ArchiveEnvelope {
                    rejected_feedback: vec![0, 7, 8, 99_999],
                    feedback_materialized: false,
                    redacted_keys: Vec::new(),
                    scrubbed_ops: Vec::new(),
                    scrubbed: false,
                    ..envelope(workspace, ArchiveProtocol::LangsmithMultipart)
                },
                body: Bytes::new(),
            },
            ArchiveRecord {
                envelope: envelope(workspace, ArchiveProtocol::OtlpHttpProtobuf),
                body: Bytes::from((0..=255_u8).cycle().take(100_000).collect::<Vec<_>>()),
            },
        ];
        let parts: Vec<_> = records
            .iter()
            .map(|r| (r.envelope.to_json().unwrap(), r.body.clone()))
            .collect();
        let segment = encode(&parts, 3).unwrap();
        assert_eq!(decode(&segment, workspace).unwrap(), records);
        assert!(
            decode(&encode(&[], 3).unwrap(), workspace)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn materialized_feedback_marker_is_optional_and_round_trips() {
        let workspace = WorkspaceId::new_v7();
        let mut original = envelope(workspace, ArchiveProtocol::LangsmithFeedback);
        let legacy = original.to_json().unwrap();
        assert!(!String::from_utf8_lossy(&legacy).contains("feedback_materialized"));
        assert_eq!(ArchiveEnvelope::from_json(&legacy).unwrap(), original);
        original.feedback_materialized = true;
        assert_eq!(
            ArchiveEnvelope::from_json(&original.to_json().unwrap()).unwrap(),
            original
        );
    }

    #[test]
    fn damaged_segments_are_rejected() {
        let workspace = WorkspaceId::new_v7();
        let record = (
            envelope(workspace, ArchiveProtocol::LangsmithRun)
                .to_json()
                .unwrap(),
            Bytes::from_static(b"body"),
        );
        let segment = encode(std::slice::from_ref(&record), 3).unwrap();

        // Another workspace's segment.
        assert!(matches!(
            decode(&segment, WorkspaceId::new_v7()),
            Err(BlobError::Corrupt(_))
        ));
        // Truncated frames and flipped bytes fail the checksum or parse.
        assert!(decode(&segment[..segment.len() - 1], workspace).is_err());
        let mut flipped = segment.clone();
        let middle = flipped.len() / 2;
        flipped[middle] ^= 0xff;
        assert!(decode(&flipped, workspace).is_err());
        assert!(decode(b"not zstd", workspace).is_err());

        // A record cut inside its body.
        let mut raw = Vec::new();
        raw.extend_from_slice(&u32::try_from(record.0.len()).unwrap().to_be_bytes());
        raw.extend_from_slice(&record.0);
        raw.extend_from_slice(&100_u64.to_be_bytes());
        raw.extend_from_slice(b"short");
        let cut = zstd::bulk::compress(&raw, 3).unwrap();
        assert!(matches!(
            decode(&cut, workspace),
            Err(BlobError::Corrupt("truncated record"))
        ));
        // Lengths beyond the limits are refused before reading.
        let mut raw = Vec::new();
        raw.extend_from_slice(&u32::MAX.to_be_bytes());
        assert!(matches!(
            decode(&zstd::bulk::compress(&raw, 3).unwrap(), workspace),
            Err(BlobError::Corrupt("envelope too long"))
        ));
        // An unknown envelope version.
        let mut json: serde_json::Value = serde_json::from_slice(&record.0).unwrap();
        json["v"] = 2.into();
        let future = serde_json::to_vec(&json).unwrap();
        let segment = encode(&[(future, Bytes::new())], 3).unwrap();
        assert!(matches!(
            decode(&segment, workspace),
            Err(BlobError::Corrupt("unknown envelope version"))
        ));
    }

    #[test]
    fn oversized_envelopes_are_refused_at_write() {
        let mut envelope = envelope(WorkspaceId::new_v7(), ArchiveProtocol::LangsmithRun);
        envelope.path = "x".repeat(MAX_ENVELOPE_BYTES);
        assert!(matches!(
            envelope.to_json(),
            Err(BlobError::TooLarge { .. })
        ));
    }

    /// What the `archive_segment` fuzz target found: JSON writes a control
    /// byte as six, so text far under the limit can still be refused.
    #[test]
    fn an_envelope_is_measured_as_written() {
        let mut envelope = envelope(WorkspaceId::new_v7(), ArchiveProtocol::LangsmithRun);
        envelope.path = "\u{1}".repeat(MAX_ENVELOPE_BYTES / 6 + 1);
        assert!(envelope.path.len() < MAX_ENVELOPE_BYTES / 5);
        assert!(matches!(
            envelope.to_json(),
            Err(BlobError::TooLarge { .. })
        ));
    }

    /// An envelope whose JSON is exactly `size` bytes long.
    fn envelope_of(workspace: WorkspaceId, size: usize) -> ArchiveEnvelope {
        let mut envelope = envelope(workspace, ArchiveProtocol::LangsmithRun);
        envelope.path = String::new();
        let empty = envelope.to_json().unwrap().len();
        envelope.path = "p".repeat(size - empty);
        envelope
    }

    #[test]
    fn an_envelope_may_fill_its_limit_exactly() {
        let workspace = WorkspaceId::new_v7();
        let largest = envelope_of(workspace, MAX_ENVELOPE_BYTES);
        let json = largest.to_json().unwrap();
        assert_eq!(json.len(), 64 * 1024);
        let segment = encode(&[(json, Bytes::from_static(b"b"))], 3).unwrap();
        assert_eq!(
            decode(&segment, workspace).unwrap(),
            [ArchiveRecord {
                envelope: largest,
                body: Bytes::from_static(b"b"),
            }]
        );
        assert!(matches!(
            envelope_of(workspace, MAX_ENVELOPE_BYTES + 1).to_json(),
            Err(BlobError::TooLarge { limit }) if limit == 64 * 1024
        ));
        // A reader refuses one byte more before reading the envelope.
        let mut raw = Vec::new();
        raw.extend_from_slice(&(64 * 1024 + 1_u32).to_be_bytes());
        raw.extend(vec![b' '; 64 * 1024 + 1]);
        assert!(matches!(
            decode(&zstd::bulk::compress(&raw, 3).unwrap(), workspace),
            Err(BlobError::Corrupt("envelope too long"))
        ));
    }

    #[test]
    fn a_record_body_is_at_most_one_gib() {
        assert_eq!(MAX_RECORD_BODY_BYTES, 1 << 30);
        let workspace = WorkspaceId::new_v7();
        let envelope = envelope(workspace, ArchiveProtocol::LangsmithRun)
            .to_json()
            .unwrap();
        let declared = |body_len: u64| {
            let mut raw = Vec::new();
            raw.extend_from_slice(&u32::try_from(envelope.len()).unwrap().to_be_bytes());
            raw.extend_from_slice(&envelope);
            raw.extend_from_slice(&body_len.to_be_bytes());
            raw.extend_from_slice(b"short");
            decode(&zstd::bulk::compress(&raw, 3).unwrap(), workspace)
        };
        // The largest length is read (and found short), one more is refused.
        assert!(matches!(
            declared(1 << 30),
            Err(BlobError::Corrupt("truncated record"))
        ));
        assert!(matches!(
            declared((1 << 30) + 1),
            Err(BlobError::Corrupt("record body too long"))
        ));
    }

    #[test]
    fn a_segment_cut_inside_a_length_is_truncated() {
        let workspace = WorkspaceId::new_v7();
        let record = (
            envelope(workspace, ArchiveProtocol::LangsmithRun)
                .to_json()
                .unwrap(),
            Bytes::from_static(b"body"),
        );
        let whole =
            zstd::bulk::decompress(&encode(std::slice::from_ref(&record), 3).unwrap(), 1 << 20)
                .unwrap();
        for extra in 1..4 {
            let mut raw = whole.clone();
            raw.extend(vec![0_u8; extra]);
            assert!(
                matches!(
                    decode(&zstd::bulk::compress(&raw, 3).unwrap(), workspace),
                    Err(BlobError::Corrupt("truncated record"))
                ),
                "{extra} bytes of a length"
            );
        }
    }

    /// Answers its steps in turn, then the end of the stream.
    struct Steps(Vec<std::io::Result<Vec<u8>>>);

    impl Read for Steps {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.0.is_empty() {
                return Ok(0);
            }
            let bytes = self.0.remove(0)?;
            buf[..bytes.len()].copy_from_slice(&bytes);
            Ok(bytes.len())
        }
    }

    #[test]
    fn a_length_read_retries_an_interruption_and_fails_on_other_errors() {
        let interrupted = || Err(std::io::Error::from(std::io::ErrorKind::Interrupted));
        let mut buf = [0_u8; 4];
        let mut reader = Steps(vec![Ok(vec![1, 2]), interrupted(), Ok(vec![3, 4])]);
        assert!(matches!(
            read_exact_or_end(&mut reader, &mut buf),
            Ok(Read4::Full)
        ));
        assert_eq!(buf, [1, 2, 3, 4]);
        let mut reader = Steps(vec![
            Err(std::io::Error::other("corrupt")),
            Ok(vec![1, 2, 3, 4]),
        ]);
        assert!(matches!(
            read_exact_or_end(&mut reader, &mut buf),
            Err(BlobError::Corrupt("invalid zstd stream"))
        ));
        assert!(matches!(
            read_exact_or_end(&mut Steps(Vec::new()), &mut buf),
            Ok(Read4::End)
        ));
    }

    #[test]
    fn protocols_name_themselves_as_they_serialize() {
        for protocol in [
            ArchiveProtocol::LangsmithMultipart,
            ArchiveProtocol::LangsmithBatch,
            ArchiveProtocol::LangsmithRun,
            ArchiveProtocol::LangsmithPatch,
            ArchiveProtocol::OtlpHttpProtobuf,
            ArchiveProtocol::OtlpHttpJson,
            ArchiveProtocol::OtlpGrpc,
            ArchiveProtocol::LangsmithFeedback,
            ArchiveProtocol::LangsmithFeedbackUpdate,
            ArchiveProtocol::LangsmithFeedbackDelete,
            ArchiveProtocol::OrreryFeedback,
            ArchiveProtocol::OrreryDelete,
        ] {
            assert_eq!(
                serde_json::to_value(protocol).unwrap(),
                protocol.as_str(),
                "{protocol:?}"
            );
        }
    }
}
