"""Identity rules, independent of SDK and production helpers."""

import hashlib
import re
from dataclasses import dataclass
from datetime import UTC, datetime, timedelta
from uuid import UUID

EVENT_NAMESPACE = UUID("6b1d3c6e-6f72-7265-7279-2d6576656e74")
FEEDBACK_NAMESPACE = UUID("6b1d3c6e-6f72-7265-7279-2d6665656462")
EPOCH = datetime(1970, 1, 1, tzinfo=UTC)
_SEGMENT = re.compile(r"[0-9]{8}T[0-9]{12}Z[0-9a-fA-F-]{36}\Z")


def _uuid5(namespace: UUID, name: bytes) -> UUID:
    return UUID(bytes=hashlib.sha1(namespace.bytes + name).digest()[:16], version=5)


def event_id(request_id: UUID, index: int) -> UUID:
    """Spec: data-model.md#32-other-identifiers"""
    if isinstance(index, bool) or not 0 <= index < 2**32:
        raise ValueError("operation index must be u32")
    return _uuid5(EVENT_NAMESPACE, request_id.bytes + index.to_bytes(4, "big"))


def feedback_id(job_key: str, key: str) -> UUID:
    """Spec: data-model.md#32-other-identifiers"""
    return _uuid5(FEEDBACK_NAMESPACE, f"{job_key}/{key}".encode())


def evaluator_run_id(job_key: str) -> UUID:
    """Spec: data-model.md#32-other-identifiers"""
    return feedback_id(job_key, "run")


def uuid7(unix_ms: int, random_bits: int) -> UUID:
    """Build a deterministic fixture UUID; randomness is supplied by the caller.

    Spec: data-model.md#32-other-identifiers
    """
    if not 0 <= unix_ms < 2**48 or not 0 <= random_bits < 2**74:
        raise ValueError("UUIDv7 timestamp or random bits out of range")
    return UUID(
        int=(unix_ms << 80)
        | (7 << 76)
        | ((random_bits >> 62) << 64)
        | (2 << 62)
        | (random_bits & ((1 << 62) - 1))
    )


def uuid7_milliseconds(value: UUID) -> int:
    """Spec: data-model.md#32-other-identifiers"""
    if value.version != 7:
        raise ValueError("expected an RFC UUIDv7")
    return value.int >> 80


def otel_ids(trace: bytes, span: bytes, parent: bytes = b"") -> tuple[UUID, UUID, UUID | None]:
    """Spec: data-model.md#33-otel-ids-and-langsmith-ids"""
    if len(trace) != 16 or not any(trace) or len(span) != 8 or not any(span):
        raise ValueError("invalid OTel trace or span id")
    if len(parent) not in (0, 8):
        raise ValueError("invalid OTel parent id length")
    return (
        UUID(bytes=trace),
        UUID(bytes=span + trace[8:]),
        UUID(bytes=parent + trace[8:]) if any(parent) else None,
    )


def export_otel_ids(trace: UUID, run: UUID) -> tuple[str, str]:
    """Spec: data-model.md#33-otel-ids-and-langsmith-ids"""
    return trace.hex, run.bytes[:8].hex()


@dataclass(frozen=True)
class Segment:
    """Spec: langsmith-compat.md#43-dotted_order-and-trace_id"""

    start_us: int
    run_id: UUID


def build_dotted_order(segments: tuple[Segment, ...]) -> str:
    """Spec: langsmith-compat.md#43-dotted_order-and-trace_id"""
    if not segments:
        raise ValueError("dotted_order must contain a segment")
    parts = []
    for segment in segments:
        stamp = EPOCH + timedelta(microseconds=segment.start_us)
        parts.append(f"{stamp.year:04d}{stamp:%m%dT%H%M%S%f}Z{segment.run_id}")
    return ".".join(parts)


def parse_dotted_order(value: str) -> tuple[Segment, ...]:
    """Spec: langsmith-compat.md#43-dotted_order-and-trace_id"""
    result = []
    for part in value.split("."):
        if not _SEGMENT.fullmatch(part):
            raise ValueError("invalid dotted_order segment")
        stamp = datetime.strptime(part[:22], "%Y%m%dT%H%M%S%fZ").replace(tzinfo=UTC)
        delta = stamp - EPOCH
        result.append(
            Segment(
                (delta.days * 86400 + delta.seconds) * 1_000_000 + delta.microseconds,
                UUID(part[22:]),
            )
        )
    return tuple(result)


def validate_dotted_order(
    value: str, run: UUID, trace: UUID, parent: UUID | None = None
) -> tuple[Segment, ...]:
    """Spec: langsmith-compat.md#43-dotted_order-and-trace_id"""
    parts = parse_dotted_order(value)
    if parts[-1].run_id != run or parts[0].run_id != trace:
        raise ValueError("dotted_order contradicts run or trace id")
    if len(parts) > 1 and parent is not None and parts[-2].run_id != parent:
        raise ValueError("dotted_order contradicts parent id")
    return parts
