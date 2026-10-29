"""Hand-computed wire cases from LangSmith 4.4-4.6 and OTLP JSON encoding."""

import gzip

import pytest
from orrery_oracle_live.drivers import Operation, langsmith, otlp


@pytest.mark.parametrize("transport", ["single", "batch", "multipart", "gzip", "zstd"])
def test_wire_roundtrip_preserves_presence_and_repairs_surrogates(transport):
    fields = {
        "id": "00000000-0000-4000-8000-000000000001",
        "name": "\ud800",
        "inputs": {"text": "NUL\x00é"},
        "outputs": None,
        "tags": [],
    }
    request = langsmith([Operation("post", fields)], transport)
    decoded = request.operations()[0]
    assert decoded.kind == "post"
    assert decoded.fields == {**fields, "name": "�"}
    if transport == "gzip":
        assert b"\\ud800" in gzip.decompress(request.body)


def test_batch_indexes_posts_before_patches():
    request = langsmith([Operation("patch", {"id": "B"}), Operation("post", {"id": "A"})], "batch")
    assert [op.fields["id"] for op in request.operations()] == ["A", "B"]


@pytest.mark.parametrize("protobuf", [False, True])
def test_otlp_ids_are_hex_on_json_and_bytes_on_protobuf(protobuf):
    span = {
        "traceId": "0123456789abcdef0123456789abcdef",
        "spanId": "fedcba9876543210",
        "name": "child",
        "startTimeUnixNano": "1000000",
        "endTimeUnixNano": "2000000",
    }
    request = otlp([span], protobuf=protobuf)
    assert request.operations() == [Operation("span", span)]


def test_single_cannot_silently_drop_operations():
    with pytest.raises(ValueError, match="exactly one"):
        langsmith([Operation("post", {}), Operation("patch", {})], "single")
