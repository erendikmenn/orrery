"""LIM-002..005/008/009: default-size and lowered transport boundaries."""

from __future__ import annotations

import gzip
import json
from collections.abc import Iterator
from typing import Any

import grpc  # type: ignore[import-untyped]
import pytest
import zstandard

from security.stack import Stack, uid
from security.test_limits import run_body


@pytest.fixture(scope="module", params=["default", "lowered"])
def ingest_limits(request: pytest.FixtureRequest) -> Iterator[Stack]:
    if not request.config.getoption("--security-heavy"):
        pytest.skip("full-size limits: just security limits")
    default = request.param == "default"
    service = Stack(
        port_offset=10,
        binary="release",
        settings={
            "ORRERY_INGEST_MAX_BODY_BYTES": str(64 << 20 if default else 1 << 20),
            "ORRERY_INGEST_MAX_DECODED_BYTES": str(256 << 20 if default else 2 << 20),
            "ORRERY_INGEST_MAX_OPERATIONS": str(100000 if default else 16),
        },
    )
    try:
        service.start()
        yield service
    finally:
        service.close()


@pytest.mark.parametrize(
    "path", ["/langsmith/runs", "/langsmith/runs/batch", "/v1/traces", "/langsmith/otel/v1/traces"]
)
@pytest.mark.parametrize("chunked", [False, True])
def test_lim002_raw_body_at_default_and_lowered_limit(
    ingest_limits: Stack, path: str, chunked: bool
) -> None:
    stack = ingest_limits
    maximum = int(stack.env["ORRERY_INGEST_MAX_BODY_BYTES"])
    base: Any = run_body()
    if path.endswith("batch"):
        base = {"post": [base]}
    if "traces" in path:
        base = {"resourceSpans": []}
    wire = json.dumps(base).encode()
    wire += b" " * (maximum - len(wire))
    for extra in (0, 1):
        payload = wire + b" " * extra
        before = stack.snapshot() if extra else None
        headers = {"content-type": "application/json", "x-api-key": stack.tenants[0].keys["valid"]}
        content = (
            (payload[index : index + 65536] for index in range(0, len(payload), 65536))
            if chunked
            else payload
        )
        response = stack.http.post(
            stack.endpoint + path, content=content, headers=headers, timeout=180
        )
        assert response.status_code == (413 if extra else 200 if "traces" in path else 202)
        if extra:
            assert before == stack.snapshot()
        assert stack.http.get(stack.endpoint + "/healthz").status_code == 200


def padded_protobuf(size: int) -> bytes:
    # A valid unknown length-delimited field, ignored by OTLP decoding. Its
    # length is chosen to make the *whole* message exactly the requested size.
    def varint(value: int) -> bytes:
        encoded = bytearray()
        while value >= 128:
            encoded.append((value & 127) | 128)
            value >>= 7
        encoded.append(value)
        return bytes(encoded)

    for overhead in range(2, 8):
        length = size - overhead
        prefix = b"\x7a" + varint(length)
        if len(prefix) == overhead:
            return prefix + b"x" * length
    raise AssertionError("cannot pad protobuf")


def test_lim002_grpc_message_frame_limit(ingest_limits: Stack) -> None:
    stack = ingest_limits
    maximum = int(stack.env["ORRERY_INGEST_MAX_BODY_BYTES"])
    with grpc.insecure_channel(
        "127.0.0.1:" + stack.env["ORRERY_E2E_AUTH_GRPC_PORT"],
        options=[("grpc.max_send_message_length", maximum + 1024)],
    ) as channel:
        export = channel.unary_unary("/opentelemetry.proto.collector.trace.v1.TraceService/Export")
        metadata = [("x-api-key", stack.tenants[0].keys["valid"])]
        before = stack.snapshot()
        export(padded_protobuf(maximum - 5), metadata=metadata, timeout=180)
        before = stack.snapshot()
        with pytest.raises(grpc.RpcError) as error:
            export(padded_protobuf(maximum - 4), metadata=metadata, timeout=180)
        assert error.value.code() == grpc.StatusCode.RESOURCE_EXHAUSTED
        assert before == stack.snapshot()


@pytest.mark.parametrize("encoding", ["gzip", "zstd"])
@pytest.mark.parametrize("surface", ["run", "batch", "otlp", "examples"])
def test_lim003_decoded_bytes_on_every_surface(
    ingest_limits: Stack, encoding: str, surface: str
) -> None:
    stack = ingest_limits
    maximum = int(stack.env["ORRERY_INGEST_MAX_DECODED_BYTES"])
    if surface == "examples":
        maximum = 256 << 20  # Example multipart has its own fixed decoded cap.
        identifier = uid()
        path = f"/langsmith/v1/platform/datasets/{stack.tenants[0].ids['dataset_id']}/examples"
        prefix = (
            f'--limit\r\nContent-Disposition: form-data; name="{identifier}"\r\n'
            "Content-Type: application/json\r\n\r\n{}\r\n"
            f'--limit\r\nContent-Disposition: form-data; name="{identifier}.inputs"\r\n'
            "Content-Type: application/json\r\n\r\n{}"
        ).encode()
        suffix = b"\r\n--limit--\r\n"
        content_type = "multipart/form-data; boundary=limit"
        expected = 200
    else:
        body: Any = run_body()
        path = "/langsmith/runs"
        expected = 202
        if surface == "batch":
            body, path = {"post": [body]}, "/langsmith/runs/batch"
        elif surface == "otlp":
            body, path, expected = {"resourceSpans": []}, "/v1/traces", 200
        prefix, suffix = json.dumps(body).encode(), b""
        content_type = "application/json"
    compress = gzip.compress if encoding == "gzip" else zstandard.ZstdCompressor().compress
    for extra in (0, 1):
        payload = prefix + b" " * (maximum + extra - len(prefix) - len(suffix)) + suffix
        before = stack.snapshot() if extra else None
        wire = compress(payload)
        del payload
        response = stack.http.post(
            stack.endpoint + path,
            content=wire,
            timeout=180,
            headers={
                "x-api-key": stack.tenants[0].keys["valid"],
                "content-type": content_type,
                "content-encoding": encoding,
            },
        )
        assert response.status_code == (413 if extra else expected), (
            surface,
            response.status_code,
            response.text[:200],
        )
        if extra:
            assert before == stack.snapshot()


@pytest.mark.parametrize("surface", ["runs", "spans", "parts"])
def test_lim004_005_cardinality_before_decoding(ingest_limits: Stack, surface: str) -> None:
    stack = ingest_limits
    count = int(stack.env["ORRERY_INGEST_MAX_OPERATIONS"])
    if surface == "parts":
        count *= 8
    for extra in (0, 1):
        headers = {"content-type": "application/json"}
        if surface == "runs":
            payload = b'{"post":[' + b",".join([b"{}"] * (count + extra)) + b"]}"
            path, expected = "/langsmith/runs/batch", 202
        elif surface == "spans":
            payload = (
                b'{"resourceSpans":[{"scopeSpans":[{"spans":['
                + b",".join([b"{}"] * (count + extra))
                + b"]}]}]}"
            )
            path, expected = "/v1/traces", 200
        else:
            payload = (
                b'--l\r\nContent-Disposition: form-data; name="unknown"\r\n\r\nx\r\n'
                * (count + extra)
                + b"--l--\r\n"
            )
            headers["content-type"] = "multipart/form-data; boundary=l"
            path, expected = "/langsmith/runs/multipart", 202
        before = stack.snapshot()
        response = stack.request(stack.tenants[0], "POST", path, content=payload, headers=headers)
        assert response.status_code == (413 if extra else expected), (surface, response.status_code)
        # Accepted malformed/unknown operations are dropped; their raw request
        # is archived. Refusals must not even archive the rejected request.
        if extra:
            assert before == stack.snapshot()


@pytest.mark.parametrize("path", ["/langsmith/runs/batch", "/v1/traces", "examples"])
def test_lim008_zstd_window_at_eight_mib_and_next_encodable_value(
    ingest_limits: Stack, path: str
) -> None:
    stack = ingest_limits
    params = zstandard.ZstdCompressionParameters.from_level(3, window_log=23, write_content_size=0)
    encoder = zstandard.ZstdCompressor(compression_params=params).compressobj()
    media = "application/json"
    plain = b'{"resourceSpans":[]}' if "traces" in path else b'{"post":[{}]}'
    if path == "examples":
        identifier = uid()
        path = f"/langsmith/v1/platform/datasets/{stack.tenants[0].ids['dataset_id']}/examples"
        media = "multipart/form-data; boundary=window"
        plain = (
            f'--window\r\nContent-Disposition: form-data; name="{identifier}"\r\n'
            "Content-Type: application/json\r\n\r\n{}\r\n"
            f'--window\r\nContent-Disposition: form-data; name="{identifier}.inputs"\r\n'
            "Content-Type: application/json\r\n\r\n{}\r\n--window--\r\n"
        ).encode()
    wire = encoder.compress(plain) + encoder.flush()
    assert zstandard.get_frame_parameters(wire).window_size == 8 << 20
    assert not wire[4] & 32  # Multi-segment frame has a window descriptor.
    # Zstd cannot encode 8 MiB + 1 byte. Its immediately next window code is 9 MiB.
    larger = wire[:5] + bytes([wire[5] + 1]) + wire[6:]
    assert zstandard.get_frame_parameters(larger).window_size == 9 << 20
    for body, expected in (
        (wire, 200 if "traces" in path or path.endswith("/examples") else 202),
        (larger, 400 if "traces" in path else 422),
    ):
        before = stack.snapshot() if body == larger else None
        response = stack.request(
            stack.tenants[0],
            "POST",
            path,
            content=body,
            headers={"content-type": media, "content-encoding": "zstd"},
        )
        assert response.status_code == expected
        if before is not None:
            assert before == stack.snapshot()
