"""Archive bytes are assembled directly from the documented framing, not a product writer."""

import json
import struct
from uuid import UUID

import pytest
import zstandard

from orrery_oracle.model.archive import parse_envelope, read_segment, rejected_positions
from orrery_oracle.model.ids import uuid7

STAMP = "2026-10-27T12:00:00.123456Z"
WORKSPACE = str(UUID(int=1))
ENVELOPE = {
    "v": 1,
    "request_id": str(uuid7(1_798_000_000_000, 1)),
    "received_at": STAMP,
    "workspace_id": WORKSPACE,
    "protocol": "langsmith-batch",
    "path": "/langsmith/runs/batch",
    "seq_base": 1798000000000000,
    "seq_count": 10,
    "mapping_rules": 1,
}
KEY = f"archive/v1/{WORKSPACE}/2026/10/27/12/node-a-{uuid7(1, 1)}.seg.zst"


def frame(envelope=ENVELOPE, body=b"raw\x00\xffbody"):
    text = json.dumps(envelope, separators=(",", ":")).encode()
    return struct.pack(">I", len(text)) + text + struct.pack(">Q", len(body)) + body


def compress(data, *, checksum=True, content_size=True):
    return zstandard.ZstdCompressor(
        write_checksum=checksum, write_content_size=content_size
    ).compress(data)


def test_scrub_fields_of_the_envelope_are_read():
    envelope = {
        **ENVELOPE,
        "redacted_keys": ["user.account_id", "user.email"],
        "scrubbed_ops": "gQM",
        "scrubbed": True,
    }
    record = next(iter(read_segment(compress(frame(envelope)), key=KEY)))
    assert record.redacted_keys == ("user.account_id", "user.email")
    assert record.scrubbed_ops == {0, 7, 8, 9}
    assert record.scrubbed
    for bad in ({"scrubbed": 1}, {"redacted_keys": "user.email"}):
        with pytest.raises(ValueError, match="archive"):
            next(iter(read_segment(compress(frame({**ENVELOPE, **bad})), key=KEY)))


def test_binary_archive_preserves_original_body_and_envelope():
    body = zstandard.ZstdCompressor().compress(b'{"post":[]}')
    envelope = {
        **ENVELOPE,
        "content_encoding": "zstd",
        "content_type": "application/json",
        "project_hint": "project",
        "rejected_feedback": "gQM",
    }
    rows = list(read_segment(compress(frame(envelope, body) * 2), key=KEY))
    assert len(rows) == 2
    record = rows[0]
    assert record.body == body
    assert record.content_encoding == "zstd"
    assert record.project_hint == "project"
    assert record.rejected_feedback == {0, 7, 8, 9}
    assert record.envelope.seq_base == 1798000000000000
    assert record.envelope.seq_count == 10
    assert record.envelope.mapping_rules == 1
    assert rows[0] == rows[1]
    assert (
        next(iter(read_segment(compress(frame(), content_size=False)))).body == b"raw\x00\xffbody"
    )


def test_bitmap_little_endian_bits_unpadded_base64url():
    assert rejected_positions("gQM", 10) == {0, 7, 8, 9}
    assert rejected_positions("") == set()
    with pytest.raises(ValueError, match="exceeds"):
        rejected_positions("gQM", 9)
    for invalid in ("gQM=", "+/", "A", "AB"):
        with pytest.raises(ValueError, match="bitmap"):
            rejected_positions(invalid)


@pytest.mark.parametrize(
    "data", [b"\x00", struct.pack(">I", 65537), struct.pack(">I", 4) + b"{}", frame()[:-1]]
)
def test_truncated_and_oversized_records(data):
    with pytest.raises(ValueError, match=r"truncated|64 KiB"):
        list(read_segment(compress(data)))


def test_corruption_trailing_frames_and_resource_bounds():
    data = compress(frame())
    with pytest.raises(ValueError, match="checksum"):
        list(read_segment(compress(frame(), checksum=False)))
    for bad in (data[:-1], data[:-1] + bytes([data[-1] ^ 1]), data + data, data + b"trailing"):
        with pytest.raises(ValueError, match="zstd frame"):
            list(read_segment(bad))
    with pytest.raises(ValueError, match="segment limit"):
        list(read_segment(data, max_segment_bytes=10))
    with pytest.raises(ValueError, match="reader limit"):
        list(read_segment(data, max_body_bytes=1))
    with pytest.raises(ValueError, match="zstd frame"):
        list(read_segment(compress(frame(), content_size=False), max_segment_bytes=10))


@pytest.mark.parametrize(
    ("patch", "message"),
    [
        ({"v": 2}, "version"),
        ({"v": True}, "integer"),
        ({"seq_base": -1}, "sequence"),
        ({"seq_count": True}, "integer"),
        ({"seq_base": 2**64 - 1}, "sequence"),
        ({"mapping_rules": 0}, "mapping"),
        ({"protocol": "unknown"}, "protocol"),
        ({"request_id": str(UUID(int=1))}, "UUIDv7"),
        ({"received_at": "2026-10-27T12:00:00Z"}, "RFC3339"),
        ({"Authorization": "synthetic-canary"}, "unknown archive"),
        ({"content_type": None}, "must be text"),
        ({"feedback_materialized": "true"}, "boolean"),
    ],
)
def test_invalid_envelope(patch, message):
    with pytest.raises(ValueError, match=message):
        parse_envelope({**ENVELOPE, **patch}, b"")


def test_the_feedback_marker_is_optional_and_defaults_to_false():
    assert parse_envelope(ENVELOPE, b"").feedback_materialized is False
    marked = parse_envelope({**ENVELOPE, "feedback_materialized": True}, b"")
    assert marked.feedback_materialized is True


def test_workspace_hour_and_key_validation():
    for patch in (
        {"workspace_id": str(UUID(int=2))},
        {"received_at": "2026-10-27T13:00:00.000000Z"},
    ):
        with pytest.raises(ValueError, match="mixes"):
            list(read_segment(compress(frame() + frame({**ENVELOPE, **patch}))))
    with pytest.raises(ValueError, match="disagrees"):
        list(read_segment(compress(frame()), key=KEY.replace("/12/", "/13/")))
    with pytest.raises(ValueError, match="archive key"):
        list(read_segment(compress(frame()), key="arbitrary"))
    for protocol in ("orrery-feedback", "orrery-delete", "otlp-grpc", "langsmith-feedback-delete"):
        assert (
            next(iter(read_segment(compress(frame({**ENVELOPE, "protocol": protocol}, b""))))).body
            == b""
        )
