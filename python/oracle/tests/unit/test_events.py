from dataclasses import replace
from decimal import Decimal
from uuid import UUID

import pytest

from orrery_oracle.model.events import (
    Envelope,
    Identity,
    event_kind,
    event_time,
    make_event,
    timestamp_us,
)
from orrery_oracle.model.ids import event_id, uuid7

T = 1_798_000_000_000_000
WS = UUID(int=1)
ENV = Envelope(uuid7(T // 1000, 0), T, WS, T, 3)
IDENTITY = Identity(WS, UUID(int=2), UUID(int=3), UUID(int=3), T)


def test_timestamp_encodings():
    assert timestamp_us("1970-01-01T01:00:00.123456+01:00") == 123456
    assert timestamp_us(Decimal("123.456")) == 123456
    assert timestamp_us(123) == 123000
    with pytest.raises(ValueError, match="boolean"):
        timestamp_us(True)
    with pytest.raises(ValueError, match="UTC offset"):
        timestamp_us("2026-10-27T00:00:00")


@pytest.mark.parametrize(
    ("source", "create", "has_end", "expected"),
    [
        ("langsmith", True, True, "start"),
        ("langsmith", True, False, "start"),
        ("langsmith", False, True, "end"),
        ("langsmith", False, False, "update"),
        ("otlp", False, True, "end"),
        ("otlp", False, False, "start"),
        ("heartbeat", False, False, "heartbeat"),
    ],
)
def test_event_kinds(source, create, has_end, expected):
    assert event_kind(source, create=create, has_end=has_end) == expected


def test_js_millisecond_end_and_start_with_end():
    assert event_time("end", T + 999, T + 1000, end_us=T) == T + 999
    assert event_time("start", T + 999, T + 1000, end_us=T) == T
    assert event_time("update", T, T + 500) == T + 500


@pytest.mark.parametrize("offset", [-1, 0, 1])
def test_clock_skew_boundary(offset):
    assert event_time("end", T, T, end_us=T + 300_000_000 + offset) == (
        T + 300_000_000 + min(offset, 0)
    )
    assert event_time("end", T + 3_600_000_000, T, end_us=T) == T + 300_000_000


def test_heartbeat_clock_and_missing_time():
    assert event_time("heartbeat", T, T + 1, heartbeat_us=T - 99) == T
    with pytest.raises(ValueError, match="heartbeat needs"):
        event_time("heartbeat", T, T)


def test_envelope_fields_and_range_checks():
    ENV.validate_observation(T, T + 100, previous_seq_end=T - 1)
    event = make_event(IDENTITY, ENV, 2, "end", "langsmith", {"end_time": T + 5})
    assert event.seq == T + 2
    assert event.event_id == event_id(ENV.request_id, 2)
    assert event.request_id == ENV.request_id
    assert event.received_us == T
    with pytest.raises(ValueError, match="interval"):
        ENV.validate_observation(T + 1, T + 100)
    with pytest.raises(ValueError, match="increase"):
        ENV.validate_observation(T, T + 100, previous_seq_end=T)
    with pytest.raises(ValueError, match="sequence block"):
        replace(ENV, seq_base=2**64 - 1)
    with pytest.raises(ValueError, match="operation index"):
        make_event(IDENTITY, ENV, 3, "start", "langsmith", {})
    with pytest.raises(ValueError, match="workspace"):
        make_event(replace(IDENTITY, workspace_id=UUID(int=9)), ENV, 0, "start", "langsmith", {})


@pytest.mark.parametrize(
    ("offset", "valid"),
    [
        (-400 * 86_400_000_000, True),
        (-400 * 86_400_000_000 - 1, False),
        (86_400_000_000, True),
        (86_400_000_000 + 1, False),
    ],
)
def test_start_window(offset, valid):
    identity = replace(IDENTITY, start_us=T + offset)
    if valid:
        make_event(identity, ENV, 0, "start", "langsmith", {})
    else:
        with pytest.raises(ValueError, match="start_time_out_of_window"):
            make_event(identity, ENV, 0, "start", "langsmith", {})
