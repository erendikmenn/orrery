"""B-2 configured ingest caps through real HTTP and gRPC listeners."""

from __future__ import annotations

import datetime as dt
import gzip
import json
import os
import subprocess
import time
import uuid
from collections.abc import Iterator
from pathlib import Path
from typing import Any

import grpc
import httpx
import pytest
from opentelemetry.proto.collector.trace.v1.trace_service_pb2 import (
    ExportTraceServiceRequest,
    ExportTraceServiceResponse,
)

from orrery_e2e.acceptance import free_ports

pytestmark = pytest.mark.e2e
LIMIT = 1024 * 1024


@pytest.fixture
def limited_ports() -> list[int]:
    return free_ports()


@pytest.fixture
def limited_server(orrery_endpoint: str, limited_ports: list[int]) -> Iterator[str]:
    root = Path(__file__).resolve().parents[3]
    port, grpc_port = limited_ports
    assert httpx.get(f"{orrery_endpoint}/healthz", timeout=5).text == "ok"
    process = subprocess.Popen(
        [
            str(root / "target/debug/orrery"),
            "--role",
            "all",
            "--migrate",
            "false",
            "--listen",
            f"127.0.0.1:{port}",
            "--otlp-grpc-listen",
            f"127.0.0.1:{grpc_port}",
            "--ingest-max-body-bytes",
            str(LIMIT),
            "--ingest-max-decoded-bytes",
            str(LIMIT),
            "--ingest-max-operations",
            "2",
        ],
        cwd=root,
        env=os.environ,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    try:
        for _ in range(100):
            assert process.poll() is None, "limited server failed to start"
            try:
                if httpx.get(f"http://127.0.0.1:{port}/healthz", timeout=1).text == "ok":
                    break
            except httpx.TransportError:
                pass
            time.sleep(0.1)
        else:
            pytest.fail("limited server startup deadline exceeded")
        yield f"http://127.0.0.1:{port}"
    finally:
        process.terminate()
        try:
            process.wait(timeout=30)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait(timeout=5)
    assert process.returncode == 0


def operation() -> dict[str, Any]:
    return {
        "id": str(uuid.uuid4()),
        "name": "bounded-ingest",
        "run_type": "chain",
        "start_time": (dt.datetime.now(dt.UTC) - dt.timedelta(seconds=1)).isoformat(),
        "inputs": {"accepted": True},
    }


def document(surface: str) -> tuple[str, dict[str, Any], str]:
    run = operation()
    if surface == "single":
        return "/langsmith/runs", run, run["id"]
    if surface == "batch":
        return "/langsmith/runs/batch", {"post": [run]}, run["id"]
    trace = uuid.uuid4().bytes
    span = uuid.uuid4().bytes[:8]
    return (
        "/v1/traces",
        {
            "resourceSpans": [
                {
                    "scopeSpans": [
                        {
                            "spans": [
                                {
                                    "traceId": trace.hex(),
                                    "spanId": span.hex(),
                                    "name": "bounded-ingest",
                                    "startTimeUnixNano": str(time.time_ns() - 1_000_000_000),
                                }
                            ]
                        }
                    ]
                }
            ]
        },
        str(uuid.UUID(bytes=span + trace[8:])),
    )


def padded(body: dict[str, Any], size: int) -> bytes:
    body = {**body, "padding": ""}

    def encode() -> bytes:
        return json.dumps(body, separators=(",", ":")).encode()

    body["padding"] = "x" * (size - len(encode()))
    result = encode()
    assert len(result) == size
    return result


def chunks(body: bytes) -> Iterator[bytes]:
    for position in range(0, len(body), 4096):
        yield body[position : position + 4096]


def assert_readback(http: httpx.Client, run_id: str, accepted: bool) -> None:
    read = http.get(f"/api/v1/runs/{run_id}")
    if accepted:
        assert read.status_code == 200
        assert read.json()["id"] == run_id
        assert read.json()["name"] == "bounded-ingest"
    else:
        assert read.status_code == 404
        assert read.json()["error"]["code"] == "not_found"


@pytest.mark.parametrize("surface", ["single", "batch", "otlp"])
@pytest.mark.parametrize("chunked", [False, True])
def test_acceptance_ingest_raw_byte_limit(limited_server: str, surface: str, chunked: bool) -> None:
    with httpx.Client(base_url=limited_server, timeout=30) as http:
        for size in [LIMIT, LIMIT + 1]:
            path, body, run_id = document(surface)
            raw = padded(body, size)
            response = http.post(
                path,
                content=chunks(raw) if chunked else raw,
                headers={"content-type": "application/json"},
            )
            assert response.request.headers.get("transfer-encoding") == (
                "chunked" if chunked else None
            )
            if size == LIMIT:
                assert response.status_code == (200 if surface == "otlp" else 202)
                assert response.json() == {}
            else:
                assert response.status_code == 413
                if surface == "otlp":
                    assert response.json()["code"] == 8
                else:
                    assert isinstance(response.json()["detail"], str)
            assert_readback(http, run_id, size == LIMIT)


@pytest.mark.parametrize("surface", ["single", "batch", "otlp"])
def test_acceptance_ingest_decoded_gzip_limit(limited_server: str, surface: str) -> None:
    with httpx.Client(base_url=limited_server, timeout=30) as http:
        for size in [LIMIT, LIMIT + 1]:
            path, body, run_id = document(surface)
            compressed = gzip.compress(padded(body, size))
            assert len(compressed) < LIMIT
            response = http.post(
                path,
                content=compressed,
                headers={"content-type": "application/json", "content-encoding": "gzip"},
            )
            if size == LIMIT:
                assert response.status_code == (200 if surface == "otlp" else 202)
                assert response.json() == {}
            else:
                assert response.status_code == 413
                assert (
                    response.json()["code"] == 8
                    if surface == "otlp"
                    else isinstance(response.json()["detail"], str)
                )
            assert_readback(http, run_id, size == LIMIT)


def test_acceptance_operation_and_part_caps_refuse_whole_requests(limited_server: str) -> None:
    with httpx.Client(base_url=limited_server, timeout=30) as http:
        for count in [2, 3]:
            runs = [operation() for _ in range(count)]
            response = http.post("/langsmith/runs/batch", json={"post": runs})
            assert response.status_code == (202 if count == 2 else 413)
            assert (
                response.json() == {} if count == 2 else isinstance(response.json()["detail"], str)
            )
            for run in runs:
                assert_readback(http, run["id"], count == 2)
        for count in [16, 17]:
            run = operation()
            files = [(f"post.{run['id']}", (None, json.dumps(run), "application/json"))]
            files += [(f"ignored-{i}", (None, "", "application/json")) for i in range(count - 1)]
            response = http.post("/langsmith/runs/multipart", files=files)
            assert response.status_code == (202 if count == 16 else 413)
            assert (
                response.json() == {} if count == 16 else isinstance(response.json()["detail"], str)
            )
            assert_readback(http, run["id"], count == 16)


def varint(value: int) -> bytes:
    encoded = bytearray()
    while value >= 128:
        encoded.append((value & 127) | 128)
        value >>= 7
    encoded.append(value)
    return bytes(encoded)


def test_acceptance_grpc_frame_raw_byte_boundary(
    limited_server: str, limited_ports: list[int]
) -> None:
    with (
        grpc.insecure_channel(f"127.0.0.1:{limited_ports[1]}") as channel,
        httpx.Client(base_url=limited_server, timeout=30) as http,
    ):
        export = channel.unary_unary(
            "/opentelemetry.proto.collector.trace.v1.TraceService/Export",
            request_serializer=lambda body: body,
            response_deserializer=ExportTraceServiceResponse.FromString,
        )
        for frame_size in [LIMIT, LIMIT + 1]:
            trace = uuid.uuid4().bytes
            span_id = uuid.uuid4().bytes[:8]
            message = ExportTraceServiceRequest()
            span = message.resource_spans.add().scope_spans.add().spans.add()
            span.trace_id, span.span_id = trace, span_id
            span.name = "bounded-ingest"
            span.start_time_unix_nano = time.time_ns() - 1_000_000_000
            raw = message.SerializeToString()
            tag = varint((127 << 3) | 2)  # Unknown length-delimited proto field.
            padding = frame_size - 5 - len(raw) - len(tag) - 3
            body = raw + tag + varint(padding) + b"x" * padding
            assert len(body) + 5 == frame_size
            if frame_size == LIMIT:
                answer = export(body, timeout=30)
                assert answer.partial_success.rejected_spans == 0
                assert answer.partial_success.error_message == ""
            else:
                with pytest.raises(grpc.RpcError) as refused:
                    export(body, timeout=30)
                assert refused.value.code() == grpc.StatusCode.RESOURCE_EXHAUSTED
                assert refused.value.details()
            assert_readback(http, str(uuid.UUID(bytes=span_id + trace[8:])), frame_size == LIMIT)
