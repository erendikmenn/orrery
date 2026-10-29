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


def test_multipart_indexes_main_parts_and_preserves_repeated_operations():
    # LS 4.4 numbers arrival order even though processing posts precedes patches.
    ops = [
        Operation("patch", {"id": "A", "outputs": {"v": 1}}),
        Operation("post", {"id": "A", "inputs": {"v": 2}}),
        Operation("patch", {"id": "A", "outputs": {"v": 3}}),
    ]
    assert langsmith(ops, "zstd").operations() == ops


def test_native_otlp_workspace_header_is_not_langsmith_header(tmp_path):
    import httpx
    from orrery_oracle_live.drivers import Driver

    seen = []

    def respond(request):
        seen.append(request.headers)
        return httpx.Response(200, json={})

    driver = Driver("http://localhost", tmp_path / "ledger.jsonl", "header")
    driver.client.close()
    driver.client = httpx.Client(
        base_url="http://localhost", transport=httpx.MockTransport(respond)
    )
    driver.send(otlp([], protobuf=False), "00000000-0000-4000-8000-000000000001")
    assert seen[0]["x-workspace-id"] == "00000000-0000-4000-8000-000000000001"
    assert "x-tenant-id" not in seen[0]
    driver.close()


def test_wire_decimal_does_not_round_through_float_or_erase_surrogate_escape():
    from decimal import Decimal

    from orrery_oracle_live.drivers import wire_json

    from orrery_oracle.model.canonical import loads

    body = wire_json({"cost": Decimal("0.123456789123456789"), "text": "\ud800"})
    assert b"0.123456789123456789" in body
    assert b"\\ud800" in body
    assert loads(body) == {"cost": Decimal("0.123456789123456789"), "text": "�"}
