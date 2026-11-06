"""CMP-066: real OTLP exporters retry what orrery answers under pressure.

A recording forwarder sits between the HTTP exporter and orrery, so the answers
are orrery's own and the attempts are counted on the wire. The ingest budget is
filled the way LIM-007 fills it: request bodies that declared their size and
never finish.
"""

from __future__ import annotations

import socket
import threading
import time
from collections.abc import Iterator
from contextlib import contextmanager
from dataclasses import dataclass, field
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any

import httpx
import pytest
from opentelemetry.exporter.otlp.proto.grpc.trace_exporter import OTLPSpanExporter as GrpcExporter
from opentelemetry.exporter.otlp.proto.http.trace_exporter import OTLPSpanExporter as HttpExporter
from opentelemetry.sdk.trace import ReadableSpan, TracerProvider
from opentelemetry.sdk.trace.export import SimpleSpanProcessor, SpanExporter, SpanExportResult
from opentelemetry.sdk.trace.export.in_memory_span_exporter import InMemorySpanExporter

from security.stack import Stack, uid

BUDGET = 16 << 20
BODY = 1 << 20


@pytest.fixture(scope="module")
def pressed(request: pytest.FixtureRequest) -> Iterator[Stack]:
    if not request.config.getoption("--security-live"):
        pytest.skip("live security lane: just security live")
    service = Stack(
        port_offset=430,
        settings={
            "ORRERY_INGEST_MAX_BODY_BYTES": str(BODY),
            "ORRERY_INGEST_MAX_DECODED_BYTES": str(2 * BODY),
            "ORRERY_INGEST_BUFFER_BYTES": str(BUDGET),
            "ORRERY_INGEST_BUFFER_WAIT_MS": "20",
        },
    )
    try:
        service.start()
        yield service
    finally:
        service.close()


@contextmanager
def budget_held(stack: Stack) -> Iterator[None]:
    """Every byte of the ingest budget reserved until the block ends."""
    holders = []
    port = int(stack.env["ORRERY_E2E_AUTH_PORT"])
    try:
        for _ in range(BUDGET // BODY):
            connection = socket.create_connection(("127.0.0.1", port), timeout=10)
            holders.append(connection)
            connection.sendall(
                (
                    "POST /langsmith/runs HTTP/1.1\r\nHost: localhost\r\n"
                    "Content-Type: application/json\r\nExpect: 100-continue\r\n"
                    + f"Content-Length: {BODY}\r\n"
                    + f"x-api-key: {stack.tenants[0].keys['valid']}\r\n\r\n"
                ).encode()
            )
            assert connection.recv(64).startswith(b"HTTP/1.1 100 Continue")
            connection.sendall(b"{")
        yield
    finally:
        for connection in holders:
            connection.close()


@dataclass
class Attempt:
    status: int
    at: float
    retry_after: str | None


@dataclass
class Forwarder:
    target: str
    attempts: list[Attempt] = field(default_factory=list)

    def statuses(self) -> list[int]:
        return [attempt.status for attempt in self.attempts]


@contextmanager
def recording(target: str, port: int) -> Iterator[Forwarder]:
    forwarder = Forwarder(target)

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, format: str, *args: object) -> None:
            pass

        def do_POST(self) -> None:
            body = self.rfile.read(int(self.headers["content-length"]))
            headers = {
                name: value
                for name, value in self.headers.items()
                if name.lower() not in ("host", "content-length")
            }
            answer = httpx.post(target + self.path, content=body, headers=headers, timeout=30)
            forwarder.attempts.append(
                Attempt(answer.status_code, time.monotonic(), answer.headers.get("retry-after"))
            )
            self.send_response(answer.status_code)
            for name in ("content-type", "retry-after"):
                if name in answer.headers:
                    self.send_header(name, answer.headers[name])
            self.send_header("content-length", str(len(answer.content)))
            self.end_headers()
            self.wfile.write(answer.content)

    server = ThreadingHTTPServer(("127.0.0.1", port), Handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        yield forwarder
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=5)


def finished_span(name: str) -> ReadableSpan:
    memory = InMemorySpanExporter()
    provider = TracerProvider()
    provider.add_span_processor(SimpleSpanProcessor(memory))
    provider.get_tracer("cmp066").start_span(name).end()
    [span] = memory.get_finished_spans()
    return span


class Export(threading.Thread):
    def __init__(self, exporter: SpanExporter, span: ReadableSpan) -> None:
        super().__init__(daemon=True)
        self.exporter, self.span = exporter, span
        self.result: Any = None

    def run(self) -> None:
        self.result = self.exporter.export([self.span])


def stored(stack: Stack, name: str) -> bool:
    return bool(
        stack.ch(f"SELECT 1 FROM run_events WHERE name='{name}' LIMIT 1 FORMAT JSONEachRow")
    )


def forwarder_port(stack: Stack) -> int:
    return int(stack.env["ORRERY_E2E_AUTH_PORT"]) + 3


def test_cmp066_the_http_exporter_retries_a_429_after_retry_after_and_delivers(
    pressed: Stack,
) -> None:
    name = "retried-" + uid()
    with recording(pressed.endpoint, forwarder_port(pressed)) as forwarder:
        exporter = HttpExporter(
            endpoint=f"http://127.0.0.1:{forwarder_port(pressed)}/v1/traces",
            headers={"x-api-key": pressed.tenants[0].keys["valid"]},
            timeout=30,
        )
        export = Export(exporter, finished_span(name))
        with budget_held(pressed):
            export.start()
            deadline = time.monotonic() + 10
            while 429 not in forwarder.statuses():
                assert time.monotonic() < deadline, forwarder.statuses()
                time.sleep(0.02)
            assert not stored(pressed, name)
        export.join(timeout=40)
    assert export.result == SpanExportResult.SUCCESS
    statuses = forwarder.statuses()
    assert statuses[0] == 429
    assert statuses[-1] == 200
    assert all(status in (200, 429) for status in statuses), statuses
    first, second = forwarder.attempts[:2]
    assert first.retry_after is not None
    assert second.at - first.at >= int(first.retry_after) * 0.9
    assert stored(pressed, name)


def test_cmp066_the_http_exporter_does_not_retry_a_400(pressed: Stack) -> None:
    name = "refused-" + uid()
    with recording(pressed.endpoint, forwarder_port(pressed)) as forwarder:
        exporter = HttpExporter(
            endpoint=f"http://127.0.0.1:{forwarder_port(pressed)}/v1/traces",
            headers={
                "x-api-key": pressed.tenants[0].keys["valid"],
                "Langsmith-Project": "x" * 1025,
            },
            timeout=10,
        )
        assert exporter.export([finished_span(name)]) == SpanExportResult.FAILURE
    assert forwarder.statuses() == [400]
    assert not stored(pressed, name)


def test_cmp066_the_grpc_exporter_retries_unavailable_and_delivers(pressed: Stack) -> None:
    name = "grpc-retried-" + uid()
    exporter = GrpcExporter(
        endpoint="127.0.0.1:" + pressed.env["ORRERY_E2E_AUTH_GRPC_PORT"],
        insecure=True,
        headers=(("x-api-key", pressed.tenants[0].keys["valid"]),),
        timeout=30,
    )
    export = Export(exporter, finished_span(name))
    with budget_held(pressed):
        export.start()
        time.sleep(1.5)
        assert export.is_alive(), "the export finished while the budget was full"
        assert not stored(pressed, name)
    export.join(timeout=40)
    assert export.result == SpanExportResult.SUCCESS
    assert stored(pressed, name)
