from uuid import UUID

import pytest

from orrery_oracle.model.events import Identity, timestamp_us
from orrery_oracle.model.offload import (
    list_preview,
    metadata_index,
    offload,
    parse_pointer,
    utf8_preview,
    verify_payload,
)

IDENTITY = Identity(
    UUID(int=1), UUID(int=2), UUID(int=3), UUID(int=3), timestamp_us("2026-10-27T23:00:00-01:00")
)


@pytest.mark.parametrize(("size", "offloaded"), [(65535, False), (65536, False), (65537, True)])
def test_exact_byte_threshold(size, offloaded):
    result = offload("x" * (size - 2), IDENTITY, str(UUID(int=4)), "outputs")
    assert len(result.full_bytes) == size
    assert (result.pointer is not None) == offloaded
    if offloaded:
        assert len(result.text.encode()) == 8192
        assert result.pointer.key == (
            "payloads/00000000-0000-0000-0000-000000000001/2026/10/28/"
            "00000000-0000-0000-0000-000000000003/00000000-0000-0000-0000-000000000004/outputs.json.zst"
        )
        assert parse_pointer(str(result.pointer)) == result.pointer
        verify_payload(result.pointer, result.full_bytes)
        with pytest.raises(ValueError, match="mismatch"):
            verify_payload(result.pointer, result.full_bytes + b"x")


def test_multibyte_and_nul_sizes():
    result = offload("x" * 8189 + "😀" + "x" * 65536, IDENTITY, str(UUID(int=4)), "inputs")
    assert len(result.text.encode()) == 8190  # Opening quote + ASCII; no partial emoji.
    assert utf8_preview("a😀b".encode(), 4) == "a"
    assert offload("\0", IDENTITY, str(UUID(int=4)), "inputs").full_bytes == b'"\\u0000"'
    assert list_preview("😀" * 2049) == "😀" * 2048
    assert list_preview("😀" * 2049, unit="utf16") == "😀" * 1024
    assert metadata_index({"x": "😀" * 1025})["x"] == "😀" * 256
    assert metadata_index({"x": "😀" * 1025}, unit="codepoints")["x"] == "😀" * 1024


@pytest.mark.parametrize(
    "value",
    [
        "s3://bucket/key",
        "orrery-blob:v2:1:" + "a" * 64 + ":key",
        "orrery-blob:v1:1:abc:key",
        "orrery-blob:v1:-1:" + "a" * 64 + ":key",
        "orrery-blob:v1:1:" + "a" * 64 + ":key:extra",
    ],
)
def test_invalid_pointer(value):
    with pytest.raises(ValueError, match="invalid blob pointer"):
        parse_pointer(value)
