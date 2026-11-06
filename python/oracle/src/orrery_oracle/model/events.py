"""Normalized event snapshots, using only server choices from archive envelopes."""

from collections.abc import Mapping
from dataclasses import dataclass, field
from datetime import UTC, datetime
from decimal import ROUND_FLOOR, Decimal
from typing import Literal
from uuid import UUID

from .canonical import Json
from .ids import EPOCH, event_id, uuid7_milliseconds

Kind = Literal["start", "update", "end", "heartbeat"]
Source = Literal["langsmith", "otlp", "heartbeat"]
MergeKey = tuple[int, int, int, int, bytes]
PHASE = {"start": 1, "update": 2, "end": 3, "heartbeat": 4}


def timestamp_us(value: str | int | float | Decimal) -> int:
    """Accept RFC3339 or epoch milliseconds without float timestamp arithmetic.

    Spec: langsmith-compat.md#42-the-run-operation-wire-fields
    """
    if isinstance(value, bool):
        raise ValueError("boolean is not a timestamp")
    if isinstance(value, str):
        stamp = datetime.fromisoformat(value.replace("Z", "+00:00"))
        if stamp.tzinfo is None:
            stamp = stamp.replace(tzinfo=UTC)
        delta = stamp.astimezone(UTC) - EPOCH
        return (delta.days * 86400 + delta.seconds) * 1_000_000 + delta.microseconds
    numeric = Decimal(str(value))
    if not numeric.is_finite():
        raise ValueError("timestamp must be finite")
    return int((numeric * 1000).to_integral_value(rounding=ROUND_FLOOR))


def event_kind(source: Source, *, create: bool = False, has_end: bool = False) -> Kind:
    """Spec: data-model.md#51-event-kinds"""
    if source == "heartbeat":
        return "heartbeat"
    if source == "langsmith" and create:
        return "start"
    return "end" if has_end else "start" if source == "otlp" else "update"


def event_time(
    kind: Kind,
    start_us: int,
    received_us: int,
    *,
    end_us: int | None = None,
    heartbeat_us: int | None = None,
    skew_us: int = 300_000_000,
) -> int:
    """Spec: data-model.md#52-event-time"""
    if skew_us < 0:
        raise ValueError("negative skew allowance")
    ceiling = received_us + skew_us
    if kind == "heartbeat":
        if heartbeat_us is None:
            raise ValueError("heartbeat needs its producer timestamp")
        candidate = heartbeat_us
    elif end_us is not None:
        candidate = end_us
    elif kind == "start":
        candidate = start_us
    else:
        candidate = received_us
    candidate = min(candidate, ceiling)
    return candidate if kind == "start" else max(candidate, min(start_us, ceiling))


@dataclass(frozen=True)
class Identity:
    """Spec: data-model.md#31-run-identity"""

    workspace_id: UUID
    project_id: UUID
    trace_id: UUID
    run_id: UUID
    start_us: int


@dataclass(frozen=True)
class Envelope:
    """Server-assigned data; archive framing and protocols are validated separately.

    Spec: data-model.md#84-raw-event-archive
    """

    request_id: UUID
    received_us: int
    workspace_id: UUID
    seq_base: int
    seq_count: int
    mapping_rules: int = 1

    def __post_init__(self) -> None:
        uuid7_milliseconds(self.request_id)
        if not 0 <= self.seq_base < 2**64 or not 0 <= self.seq_count <= 2**32:
            raise ValueError("invalid sequence block")
        if self.seq_base + self.seq_count > 2**64 or self.mapping_rules < 1:
            raise ValueError("invalid sequence block or mapping rules")

    def validate_observation(
        self, sent_us: int, acked_us: int, *, skew_us: int = 0, previous_seq_end: int | None = None
    ) -> None:
        """Validate before adopting observed values (campaign O9).

        Spec: data-model.md#32-other-identifiers
        """
        if acked_us < sent_us or skew_us < 0:
            raise ValueError("invalid observation interval")
        if not sent_us - skew_us <= self.received_us <= acked_us + skew_us:
            raise ValueError("received_at outside request interval")
        request_us = uuid7_milliseconds(self.request_id) * 1000
        if not sent_us - skew_us - 999 <= request_us <= acked_us + skew_us:
            raise ValueError("request_id timestamp outside request interval")
        if previous_seq_end is not None and self.seq_base <= previous_seq_end:
            raise ValueError("sequence block did not increase on this node")


@dataclass(frozen=True)
class Event:
    """Values are normalized fields (timestamps in microseconds), never product rows.

    Spec: data-model.md#53-the-rule
    """

    identity: Identity
    event_id: UUID
    request_id: UUID
    seq: int
    received_us: int
    event_us: int
    kind: Kind
    source: Source
    values: Mapping[str, Json] = field(default_factory=dict)

    @property
    def key(self) -> MergeKey:
        """Spec: data-model.md#53-the-rule"""
        return (
            int(self.kind != "heartbeat"),
            self.event_us,
            PHASE[self.kind],
            self.seq,
            self.event_id.bytes,
        )


def make_event(
    identity: Identity,
    envelope: Envelope,
    index: int,
    kind: Kind,
    source: Source,
    values: Mapping[str, Json],
    *,
    heartbeat_us: int | None = None,
    check_start_window: bool = True,
    past_days: int = 400,
    future_days: int = 1,
) -> Event:
    """Build an event from resolved identity and normalized producer fields.

    Full protocol decoding/project resolution is a separate future model.
    Spec: data-model.md#31-run-identity
    Spec: data-model.md#52-event-time
    Spec: data-model.md#84-raw-event-archive
    """
    if identity.workspace_id != envelope.workspace_id or not 0 <= index < envelope.seq_count:
        raise ValueError("workspace or operation index does not match envelope")
    if check_start_window and not (
        envelope.received_us - past_days * 86_400_000_000
        <= identity.start_us
        <= envelope.received_us + future_days * 86_400_000_000
    ):
        raise ValueError("start_time_out_of_window")
    end = values.get("end_time")
    if end is not None and (not isinstance(end, int) or isinstance(end, bool)):
        raise ValueError("normalized end_time must be integer microseconds")
    if kind == "end" and end is None:
        raise ValueError("end event needs end_time")
    return Event(
        identity,
        event_id(envelope.request_id, index),
        envelope.request_id,
        envelope.seq_base + index,
        envelope.received_us,
        event_time(
            kind, identity.start_us, envelope.received_us, end_us=end, heartbeat_us=heartbeat_us
        ),
        kind,
        source,
        dict(values),
    )
