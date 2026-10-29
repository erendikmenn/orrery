import hashlib
from uuid import UUID, uuid5

import pytest

from orrery_oracle.model.events import timestamp_us
from orrery_oracle.model.ids import (
    EVENT_NAMESPACE,
    FEEDBACK_NAMESPACE,
    Segment,
    build_dotted_order,
    evaluator_run_id,
    event_id,
    export_otel_ids,
    feedback_id,
    otel_ids,
    parse_dotted_order,
    uuid7,
    uuid7_milliseconds,
    validate_dotted_order,
)

RUN = UUID("01a17e76-9c64-738e-9cc4-e33934b7a2de")
CHILD = UUID(int=2)
EXAMPLE = "20261027T174424932410Z01a17e76-9c64-738e-9cc4-e33934b7a2de"


def test_contract_dotted_order_example():
    segment = Segment(timestamp_us("2026-10-27T17:44:24.932410Z"), RUN)
    assert parse_dotted_order(EXAMPLE) == (segment,)
    assert build_dotted_order((segment,)) == EXAMPLE
    child = Segment(segment.start_us + 1, CHILD)
    value = build_dotted_order((segment, child))
    assert validate_dotted_order(value, CHILD, RUN, RUN) == (segment, child)


@pytest.mark.parametrize(
    "value",
    [
        "",
        EXAMPLE + ".",
        EXAMPLE.replace("T", " "),
        EXAMPLE.replace("20261027", "20260230"),
        EXAMPLE[1:],
    ],
)
def test_bad_dotted_order(value):
    with pytest.raises(ValueError, match=r"dotted_order|day is out of range"):
        parse_dotted_order(value)


@pytest.mark.parametrize(
    ("run", "trace", "parent"),
    [
        (RUN, RUN, RUN),
        (CHILD, CHILD, RUN),
        (CHILD, RUN, CHILD),
    ],
)
def test_identity_contradictions(run, trace, parent):
    value = EXAMPLE + ".20261027T174424932411Z" + str(CHILD)
    with pytest.raises(ValueError, match="contradicts"):
        validate_dotted_order(value, run, trace, parent)


def test_uuid5_binary_name_and_job_names():
    # Independent SHA-1 construction: 16 namespace + 16 request + 4 big-endian index bytes.
    raw = hashlib.sha1(EVENT_NAMESPACE.bytes + RUN.bytes + b"\x00\x00\x01\x02").digest()
    expected = bytearray(raw[:16])
    expected[6] = (expected[6] & 15) | 80
    expected[8] = (expected[8] & 63) | 128
    assert event_id(RUN, 258).bytes == bytes(expected)
    assert event_id(RUN, 258) != uuid5(EVENT_NAMESPACE, str(RUN) + "258")
    assert feedback_id("job", "quality") == uuid5(FEEDBACK_NAMESPACE, "job/quality")
    assert evaluator_run_id("job") == uuid5(FEEDBACK_NAMESPACE, "job/run")


@pytest.mark.parametrize("index", [-1, 2**32, True])
def test_invalid_event_index(index):
    with pytest.raises(ValueError, match="operation index"):
        event_id(RUN, index)


def test_uuid7_fields_and_bounds():
    value = uuid7(0x0123456789AB, (1 << 74) - 1)
    assert str(value) == "01234567-89ab-7fff-bfff-ffffffffffff"
    assert uuid7_milliseconds(value) == 0x0123456789AB
    with pytest.raises(ValueError, match="UUIDv7"):
        uuid7_milliseconds(UUID(int=1))
    with pytest.raises(ValueError, match="out of range"):
        uuid7(2**48, 0)
    with pytest.raises(ValueError, match="out of range"):
        uuid7(0, 2**74)


def test_otel_mapping_is_bijective_without_rfc_bits():
    trace = bytes.fromhex("0102030405060708090a0b0c0d0e0f10")
    span = bytes.fromhex("1122334455667788")
    mapped_trace, run, parent = otel_ids(trace, span, b"\0" * 7 + b"\x01")
    assert run == UUID("11223344-5566-7788-090a-0b0c0d0e0f10")
    assert parent == UUID("00000000-0000-0001-090a-0b0c0d0e0f10")
    assert export_otel_ids(mapped_trace, run) == (trace.hex(), span.hex())
    assert otel_ids(trace, span, b"\0" * 8)[2] is None
    assert otel_ids(RUN.bytes, RUN.bytes[:8])[1] == RUN


@pytest.mark.parametrize(
    ("trace", "span", "parent"),
    [
        (bytes(16), b"1" * 8, b""),
        (b"1" * 16, bytes(8), b""),
        (b"1" * 15, b"1" * 8, b""),
        (b"1" * 16, b"1" * 7, b""),
        (b"1" * 16, b"1" * 8, b"1" * 4),
    ],
)
def test_invalid_otel_ids(trace, span, parent):
    with pytest.raises(ValueError, match="invalid OTel"):
        otel_ids(trace, span, parent)
