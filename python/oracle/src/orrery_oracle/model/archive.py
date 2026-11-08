"""Data-model 8.4 binary archive reader; no storage implementation dependencies."""

import base64
import binascii
import re
import struct
from collections.abc import Iterator
from dataclasses import dataclass
from datetime import timedelta
from uuid import UUID

import zstandard

from .canonical import Json, loads
from .events import Envelope, timestamp_us
from .ids import EPOCH, uuid7_milliseconds

PROTOCOLS = frozenset(
    {
        "langsmith-multipart",
        "langsmith-batch",
        "langsmith-run",
        "langsmith-patch",
        "otlp-http-protobuf",
        "otlp-http-json",
        "otlp-grpc",
        "langsmith-feedback",
        "langsmith-feedback-update",
        "langsmith-feedback-delete",
        "orrery-feedback",
        "orrery-delete",
    }
)
_REQUIRED = {
    "v",
    "request_id",
    "received_at",
    "workspace_id",
    "protocol",
    "path",
    "seq_base",
    "seq_count",
    "mapping_rules",
}
_OPTIONAL = {
    "content_type",
    "content_encoding",
    "project_hint",
    "rejected_feedback",
    "scrubbed_ops",
}
_FLAGS = {"feedback_materialized", "redacted_keys", "scrubbed"}
_KEY = re.compile(
    r"archive/v1/([^/]+)/([0-9]{4}/[0-9]{2}/[0-9]{2}/[0-9]{2})/"
    r"([a-z0-9-]{1,63})-([0-9a-f-]{36})\.seg\.zst\Z"
)


def _integer(value: Json, name: str) -> int:
    if not isinstance(value, int) or isinstance(value, bool):
        raise ValueError(f"archive {name} must be an integer")
    return value


def _text(value: Json, name: str) -> str:
    if not isinstance(value, str):
        raise ValueError(f"archive {name} must be text")
    return value


def rejected_positions(bitmap: str, feedback_count: int | None = None) -> frozenset[int]:
    """Spec: data-model.md#84-raw-event-archive"""
    if not re.fullmatch(r"[A-Za-z0-9_-]*", bitmap) or len(bitmap) % 4 == 1:
        raise ValueError("invalid unpadded base64url feedback bitmap")
    try:
        raw = base64.b64decode(bitmap + "=" * (-len(bitmap) % 4), altchars=b"-_", validate=True)
    except binascii.Error as exc:
        raise ValueError("invalid feedback bitmap") from exc
    if base64.urlsafe_b64encode(raw).decode().rstrip("=") != bitmap:
        raise ValueError("noncanonical feedback bitmap")
    positions = frozenset(
        i * 8 + bit for i, byte in enumerate(raw) for bit in range(8) if byte & (1 << bit)
    )
    if feedback_count is not None and (
        feedback_count < 0 or any(p >= feedback_count for p in positions)
    ):
        raise ValueError("feedback bitmap position exceeds decoded feedback count")
    return positions


@dataclass(frozen=True)
class ArchiveRecord:
    """Body stays byte-identical, including its original content encoding.

    Spec: data-model.md#84-raw-event-archive
    """

    envelope: Envelope
    protocol: str
    path: str
    body: bytes
    content_type: str | None = None
    content_encoding: str | None = None
    project_hint: str | None = None
    rejected_feedback: frozenset[int] = frozenset()
    feedback_materialized: bool = False
    redacted_keys: tuple[str, ...] = ()
    scrubbed_ops: frozenset[int] = frozenset()
    scrubbed: bool = False


def parse_envelope(value: Json, body: bytes) -> ArchiveRecord:
    """Reject unknown v1 envelope keys (including credential headers).

    Spec: data-model.md#84-raw-event-archive
    """
    if not isinstance(value, dict) or not value.keys() >= _REQUIRED:
        raise ValueError("incomplete archive envelope")
    if value.keys() - (_REQUIRED | _OPTIONAL | _FLAGS):
        raise ValueError("unknown archive envelope keys")
    if _integer(value["v"], "v") != 1:
        raise ValueError("unsupported archive version")
    protocol = _text(value["protocol"], "protocol")
    if protocol not in PROTOCOLS:
        raise ValueError("unknown archive protocol")
    stamp = _text(value["received_at"], "received_at")
    if not re.fullmatch(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{6}(?:Z|[+-]\d\d:\d\d)", stamp):
        raise ValueError("received_at must be RFC3339 with microseconds")
    envelope = Envelope(
        UUID(_text(value["request_id"], "request_id")),
        timestamp_us(stamp),
        UUID(_text(value["workspace_id"], "workspace_id")),
        _integer(value["seq_base"], "seq_base"),
        _integer(value["seq_count"], "seq_count"),
        _integer(value["mapping_rules"], "mapping_rules"),
    )
    optional = {key: _text(value[key], key) if key in value else None for key in _OPTIONAL}
    materialized = value.get("feedback_materialized", False)
    if not isinstance(materialized, bool):
        raise ValueError("archive feedback_materialized must be a boolean")
    redacted_keys = value.get("redacted_keys", [])
    if not isinstance(redacted_keys, list) or not all(
        isinstance(key, str) for key in redacted_keys
    ):
        raise ValueError("archive redacted_keys must be a list of strings")
    scrubbed = value.get("scrubbed", False)
    if not isinstance(scrubbed, bool):
        raise ValueError("archive scrubbed must be a boolean")
    return ArchiveRecord(
        envelope,
        protocol,
        _text(value["path"], "path"),
        body,
        optional["content_type"],
        optional["content_encoding"],
        optional["project_hint"],
        rejected_positions(optional["rejected_feedback"] or ""),
        materialized,
        tuple(key for key in redacted_keys if isinstance(key, str)),
        rejected_positions(optional["scrubbed_ops"] or ""),
        scrubbed,
    )


def read_segment(
    compressed: bytes,
    *,
    key: str | None = None,
    max_segment_bytes: int = 256 * 1024 * 1024,
    max_body_bytes: int = 256 * 1024 * 1024,
) -> Iterator[ArchiveRecord]:
    """Decode one checksummed frame and length-delimited records with bounded allocation.

    The size bounds are reader resource policy, not additional server limits.
    Spec: data-model.md#84-raw-event-archive
    Spec: data-model.md#83-blob-key-layout
    """
    if max_segment_bytes < 1 or max_body_bytes < 0:
        raise ValueError("invalid archive reader limits")
    try:
        parameters = zstandard.get_frame_parameters(compressed)
        if not parameters.has_checksum:
            raise ValueError("archive frame must have a content checksum")
        if (
            parameters.content_size
            not in (zstandard.CONTENTSIZE_UNKNOWN, zstandard.CONTENTSIZE_ERROR)
            and parameters.content_size > max_segment_bytes
        ):
            raise ValueError("archive exceeds segment limit")
        decoded = zstandard.ZstdDecompressor().decompress(
            compressed, max_output_size=max_segment_bytes, allow_extra_data=False
        )
    except zstandard.ZstdError as exc:
        raise ValueError("invalid or truncated archive zstd frame") from exc
    if len(decoded) > max_segment_bytes:
        raise ValueError("archive exceeds segment limit")
    match = _KEY.fullmatch(key) if key is not None else None
    if key is not None and match is None:
        raise ValueError("invalid archive key")
    if match is not None:
        uuid7_milliseconds(UUID(match[4]))
    offset = 0
    workspace: UUID | None = None
    hour: str | None = None
    while offset < len(decoded):
        if offset + 4 > len(decoded):
            raise ValueError("truncated envelope length")
        envelope_length = struct.unpack_from(">I", decoded, offset)[0]
        offset += 4
        if not 0 < envelope_length <= 65536:
            raise ValueError("archive envelope exceeds 64 KiB or is empty")
        if offset + envelope_length + 8 > len(decoded):
            raise ValueError("truncated archive envelope")
        # Envelope JSON is produced by the server, so malformed UTF-8 is a divergence.
        envelope = loads(decoded[offset : offset + envelope_length].decode("utf-8"))
        offset += envelope_length
        body_length = struct.unpack_from(">Q", decoded, offset)[0]
        offset += 8
        if body_length > max_body_bytes:
            raise ValueError("archive body exceeds reader limit")
        if offset + body_length > len(decoded):
            raise ValueError("truncated archive body")
        record = parse_envelope(envelope, decoded[offset : offset + body_length])
        offset += body_length
        record_hour = (EPOCH + timedelta(microseconds=record.envelope.received_us)).strftime(
            "%Y/%m/%d/%H"
        )
        workspace = workspace or record.envelope.workspace_id
        hour = hour or record_hour
        if workspace != record.envelope.workspace_id or hour != record_hour:
            raise ValueError("archive segment mixes workspaces or receive hours")
        if match is not None and (UUID(match[1]) != workspace or match[2] != hour):
            raise ValueError("archive key disagrees with record workspace or hour")
        yield record
