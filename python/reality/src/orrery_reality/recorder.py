"""A loopback proxy that writes the exact bytes each producer sent into ledger v1.

Recording at the socket is the point: an SDK's in-memory objects are not what
orrery receives. Whatever the SDK or the CLI put on the wire, compression and
multipart framing included, is forwarded unchanged and kept as L0 evidence.
"""

import base64
import errno
import gzip
import hashlib
import json
import socket
import threading
import time
from collections.abc import Iterator
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any
from urllib.parse import urlsplit
from uuid import uuid4

import httpx
import zstandard
from orrery_oracle_live.drivers import Operation, Request, object_json

from orrery_oracle.ledger import (
    LedgerRecord,
    answer_record,
    attempts,
    decode,
    encode,
    operation_record,
    request_record,
)
from orrery_oracle.model.canonical import Json, loads

from .stack import FIRST_PORT, LAST_PORT, check_port

HOP_BY_HOP = {
    "connection",
    "content-length",
    "host",
    "keep-alive",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
}
CREDENTIALS = {"authorization", "cookie", "x-api-key"}
BIND_TRIES = 8


def free_port() -> int:
    """A loopback port inside the range this workflow was given."""
    for port in range(FIRST_PORT + 600, LAST_PORT + 1):
        with socket.socket() as probe:
            probe.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            try:
                probe.bind(("127.0.0.1", port))
            except OSError:
                continue
            return port
    raise RuntimeError(f"no free port in {FIRST_PORT + 600}-{LAST_PORT}")


def protocol_of(method: str, target: str, content_type: str) -> str:
    """The ledger's protocol name, from the route the bytes were sent to."""
    path = urlsplit(target).path
    if path.endswith("/v1/traces"):
        return "otlp-http-json" if "json" in content_type else "otlp-http-protobuf"
    if path == "/langsmith/runs/multipart":
        return "langsmith-multipart"
    if path == "/langsmith/runs/batch":
        return "langsmith-batch"
    if path == "/langsmith/runs" and method == "POST":
        return "langsmith-run"
    if path.startswith("/langsmith/runs/") and method == "PATCH":
        return "langsmith-patch"
    return "read" if method == "GET" else "metadata"


def operations_of(
    method: str, target: str, protocol: str, body: bytes, headers: dict[str, str]
) -> list[Operation]:
    """Decode real bytes with the oracle's own decoder, after removing the compression.

    The SDK streams zstd, so its frames declare no content size. The oracle's
    decoder uses the one-shot API, which refuses such a frame. That limit is
    listed as a coverage gap; decompressing here leaves the oracle unchanged.
    """
    encoding = headers.get("content-encoding")
    if encoding == "zstd":
        body = zstandard.ZstdDecompressor().decompressobj().decompress(body)
    elif encoding == "gzip":
        body = gzip.decompress(body)
    plain = {name: value for name, value in headers.items() if name != "content-encoding"}
    return Request(method, target, body, protocol, plain).operations()


class Ledger:
    """One append-only file. A retry of identical bytes keeps its req and raises attempt."""

    def __init__(self, path: Path, scenario: str, workspace: str) -> None:
        self.path = path
        self.scenario = scenario
        self.workspace = workspace
        self.lock = threading.Lock()
        self.sent: dict[tuple[str, str, str], tuple[str, int]] = {}
        self.undecoded: list[str] = []
        path.parent.mkdir(parents=True, exist_ok=True)

    def _write(self, records: list[LedgerRecord]) -> None:
        with self.lock, self.path.open("a", encoding="utf-8") as ledger:
            ledger.write(encode(records))

    def request(
        self, method: str, target: str, body: bytes, headers: dict[str, str]
    ) -> tuple[str, int]:
        digest = hashlib.sha256(body).hexdigest()
        lowered = {name.lower(): value for name, value in headers.items()}
        protocol = protocol_of(method, target, lowered.get("content-type", ""))
        with self.lock:
            key = (method, target, digest)
            previous = self.sent.get(key)
            req, attempt = (previous[0], previous[1] + 1) if previous else (str(uuid4()), 1)
            self.sent[key] = (req, attempt)
        records = [
            request_record(
                req,
                attempt,
                method=method,
                path=target,
                body=body,
                sent_at_us=time.time_ns() // 1000,
                protocol=protocol,
                workspace=self.workspace,
                scenario=self.scenario,
                headers=lowered,
            )
        ]
        try:
            operations = operations_of(method, target, protocol, body, lowered)
        except (ValueError, KeyError, zstandard.ZstdError, OSError) as error:
            self.undecoded.append(f"{req}: {type(error).__name__}: {error}")
            operations = []
        records.extend(
            operation_record(req, attempt, index, kind=op.kind, fields=op.fields)
            for index, op in enumerate(operations)
        )
        self._write(records)
        return req, attempt

    def answer(
        self, req: str, attempt: int, status: int | None, body: bytes, headers: dict[str, str]
    ) -> None:
        parsed: Json
        try:
            parsed = loads(body) if body else None
        except ValueError:
            parsed = {"raw_bytes": len(body)}
        self._write(
            [
                answer_record(
                    req,
                    attempt,
                    status=status,
                    acked_at_us=time.time_ns() // 1000,
                    body=parsed,
                    headers=headers,
                )
            ]
        )


def wire_spans(ledger: Path) -> list[dict[str, Any]]:
    """Every span in the recorded bytes, decoded again from the ledger."""
    spans: list[dict[str, Any]] = []
    for row in attempts(decode(ledger.read_text(encoding="utf-8"))):
        if str(row.get("protocol")).startswith("otlp"):
            body = base64.b64decode(str(row["body_b64"]))
            headers = {str(key): str(value) for key, value in object_json(row["headers"]).items()}
            operations = operations_of(
                str(row["method"]), str(row["path"]), str(row["protocol"]), body, headers
            )
            spans.extend(dict(op.fields) for op in operations)
    return spans


# The span attributes whose sum is a call's prompt on the wire. The standard name already
# holds the cache; Claude Code names its input without it and its cache reads and writes
# apart, so its prompt is their sum (data-model 9, producer profiles).
PROMPT_ATTRIBUTES = (
    "gen_ai.usage.input_tokens",
    "input_tokens",
    "cache_read_tokens",
    "cache_creation_tokens",
)
OUTPUT_ATTRIBUTES = ("gen_ai.usage.output_tokens", "output_tokens")


def wire_tokens(spans: list[dict[str, Any]], names: tuple[str, ...]) -> int:
    """The sum of integer attributes a third party reported under any of these names."""
    total = 0
    for span in spans:
        for attribute in span.get("attributes", []):
            if attribute["key"] in names and "intValue" in attribute["value"]:
                total += int(attribute["value"]["intValue"])
    return total


class _Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    server: "_Server"

    def log_message(self, format: str, *args: Any) -> None:
        return

    def _body(self) -> bytes:
        if "chunked" in self.headers.get("transfer-encoding", "").lower():
            parts: list[bytes] = []
            while True:
                size = int(self.rfile.readline().split(b";")[0].strip(), 16)
                if size == 0:
                    self.rfile.readline()
                    return b"".join(parts)
                parts.append(self.rfile.read(size))
                self.rfile.readline()
        return self.rfile.read(int(self.headers.get("content-length") or 0))

    def _relay(self) -> None:
        body = self._body()
        headers = {
            name: value for name, value in self.headers.items() if name.lower() not in HOP_BY_HOP
        }
        ledger = self.server.ledger
        safe = {k: v for k, v in headers.items() if k.lower() not in CREDENTIALS}
        req, attempt = ledger.request(self.command, self.path, body, safe)
        try:
            answer = self.server.client.request(
                self.command, self.path, content=body, headers=headers
            )
        except httpx.HTTPError as error:
            ledger.answer(req, attempt, None, type(error).__name__.encode(), {})
            self.send_error(502)
            return
        ledger.answer(req, attempt, answer.status_code, answer.content, dict(answer.headers))
        self.send_response(answer.status_code)
        for name, value in answer.headers.items():
            if name.lower() not in HOP_BY_HOP and name.lower() != "content-encoding":
                self.send_header(name, value)
        self.send_header("content-length", str(len(answer.content)))
        self.end_headers()
        self.wfile.write(answer.content)

    do_GET = do_POST = do_PATCH = do_PUT = do_DELETE = _relay


class _Server(ThreadingHTTPServer):
    daemon_threads = True

    def __init__(self, port: int, ledger: Ledger, client: httpx.Client) -> None:
        super().__init__(("127.0.0.1", port), _Handler)
        self.ledger = ledger
        self.client = client


def bound(port: int | None, ledger: Ledger, client: httpx.Client) -> _Server:
    """A server on this port, or on a free one: a client's source port can take it first."""
    for _ in range(BIND_TRIES):
        chosen = free_port() if port is None else port
        check_port(chosen)
        try:
            return _Server(chosen, ledger, client)
        except OSError as error:
            if port is not None or error.errno != errno.EADDRINUSE:
                raise
    raise RuntimeError(f"no free port after {BIND_TRIES} tries")


@contextmanager
def recording(
    upstream: str, ledger_path: Path, scenario: str, workspace: str, port: int | None = None
) -> Iterator[tuple[str, Ledger]]:
    """Serve on a loopback port for the lifetime of one channel of one run."""
    ledger = Ledger(ledger_path, scenario, workspace)
    with httpx.Client(base_url=upstream, trust_env=False, timeout=60) as client:
        server = bound(port, ledger, client)
        port = server.server_port
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield f"http://127.0.0.1:{port}", ledger
        finally:
            server.shutdown()
            server.server_close()
            thread.join(timeout=10)
    (ledger_path.with_suffix(".undecoded.json")).write_text(
        json.dumps(ledger.undecoded, indent=1) + "\n"
    )
