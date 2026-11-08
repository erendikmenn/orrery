"""The exact bytes on the socket reach both orrery and the ledger, unchanged."""

import base64
import errno
import gzip
import hashlib
import json
import threading
from collections.abc import Iterator
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any

import httpx
import pytest
import zstandard

from orrery_oracle.ledger import attempts, decode
from orrery_reality import recorder
from orrery_reality.recorder import Ledger, operations_of, protocol_of, recording


class Upstream(ThreadingHTTPServer):
    daemon_threads = True

    def __init__(self) -> None:
        super().__init__(("127.0.0.1", 0), _Handler)
        self.received: list[tuple[str, str, bytes, dict[str, str]]] = []
        self.status = 202


class _Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    server: Upstream

    def log_message(self, format: str, *args: Any) -> None:
        return

    def _answer(self) -> None:
        body = self.rfile.read(int(self.headers.get("content-length") or 0))
        self.server.received.append((self.command, self.path, body, dict(self.headers)))
        answer = b"{}"
        self.send_response(self.server.status)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(answer)))
        self.end_headers()
        self.wfile.write(answer)

    do_GET = do_POST = do_PATCH = _answer


@pytest.fixture
def upstream() -> Iterator[Upstream]:
    server = Upstream()
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    yield server
    server.shutdown()
    server.server_close()


def url(server: Upstream) -> str:
    return f"http://127.0.0.1:{server.server_address[1]}"


@pytest.mark.parametrize(
    ("method", "target", "content_type", "protocol"),
    [
        ("POST", "/langsmith/runs/multipart", "multipart/form-data", "langsmith-multipart"),
        ("POST", "/langsmith/runs/batch", "application/json", "langsmith-batch"),
        ("POST", "/langsmith/runs", "application/json", "langsmith-run"),
        ("PATCH", "/langsmith/runs/abc", "application/json", "langsmith-patch"),
        ("POST", "/v1/traces", "application/x-protobuf", "otlp-http-protobuf"),
        ("POST", "/langsmith/otel/v1/traces", "application/json", "otlp-http-json"),
        ("GET", "/langsmith/info", "", "read"),
        ("POST", "/api/v1/projects", "application/json", "metadata"),
    ],
)
def test_protocol_comes_from_the_route(
    method: str, target: str, content_type: str, protocol: str
) -> None:
    assert protocol_of(method, target, content_type) == protocol


def test_bytes_are_forwarded_and_ledgered_exactly(upstream: Upstream, tmp_path: Path) -> None:
    ledger = tmp_path / "ledger.jsonl"
    body = b'{"post": [], "patch": []}'
    with (
        recording(url(upstream), ledger, "s", "w") as (address, _),
        httpx.Client(trust_env=False) as client,
    ):
        answer = client.post(
            address + "/langsmith/runs/batch",
            content=body,
            headers={"content-type": "application/json", "x-api-key": "not-for-the-ledger"},
        )
    assert answer.status_code == 202
    assert upstream.received[0][2] == body
    row = attempts(decode(ledger.read_text()))[0]
    assert base64.b64decode(str(row["body_b64"])) == body
    assert row["body_sha256"] == hashlib.sha256(body).hexdigest()
    assert row["status"] == 202
    assert row["acked"] is True
    assert "not-for-the-ledger" not in ledger.read_text()


def test_credentials_still_reach_orrery(upstream: Upstream, tmp_path: Path) -> None:
    with (
        recording(url(upstream), tmp_path / "l.jsonl", "s", "w") as (address, _),
        httpx.Client(trust_env=False) as client,
    ):
        client.get(address + "/x", headers={"x-api-key": "key"})
    assert {k.lower(): v for k, v in upstream.received[0][3].items()}["x-api-key"] == "key"


def test_a_refused_send_is_recorded_as_not_acknowledged(upstream: Upstream, tmp_path: Path) -> None:
    upstream.status = 401
    ledger = tmp_path / "ledger.jsonl"
    with (
        recording(url(upstream), ledger, "s", "w") as (address, _),
        httpx.Client(trust_env=False) as client,
    ):
        answer = client.post(address + "/v1/traces", content=b"")
    assert answer.status_code == 401
    assert attempts(decode(ledger.read_text()))[0]["acked"] is False


def test_identical_bytes_are_a_retry_of_the_same_request(tmp_path: Path) -> None:
    ledger = Ledger(tmp_path / "l.jsonl", "s", "w")
    first = ledger.request("POST", "/v1/traces", b"x", {"content-type": "application/json"})
    second = ledger.request("POST", "/v1/traces", b"x", {"content-type": "application/json"})
    other = ledger.request("POST", "/v1/traces", b"y", {"content-type": "application/json"})
    assert first[0] == second[0]
    assert (first[1], second[1]) == (1, 2)
    assert other[0] != first[0]


def test_ports_outside_the_assigned_range_are_refused(upstream: Upstream, tmp_path: Path) -> None:
    with (
        pytest.raises(RuntimeError, match="25000-25999"),
        recording(url(upstream), tmp_path / "l.jsonl", "s", "w", port=18484),
    ):
        pass


def test_a_body_that_cannot_be_decoded_is_still_kept(tmp_path: Path) -> None:
    ledger = Ledger(tmp_path / "l.jsonl", "s", "w")
    ledger.request("POST", "/langsmith/runs/batch", b"not json", {})
    assert len(ledger.undecoded) == 1
    assert attempts(decode(ledger.path.read_text()))[0]["body_bytes"] == 8


def test_a_streamed_zstd_frame_without_a_content_size_decodes() -> None:
    batch = json.dumps({"post": [{"id": "a"}], "patch": []}).encode()
    compressor = zstandard.ZstdCompressor().compressobj()
    body = compressor.compress(batch) + compressor.flush()
    with pytest.raises(zstandard.ZstdError):
        zstandard.ZstdDecompressor().decompress(body)
    operations = operations_of(
        "POST", "/langsmith/runs/batch", "langsmith-batch", body, {"content-encoding": "zstd"}
    )
    assert [op.fields["id"] for op in operations] == ["a"]


def test_gzip_is_removed_before_decoding() -> None:
    body = gzip.compress(json.dumps({"post": [{"id": "a"}]}).encode())
    operations = operations_of(
        "POST", "/langsmith/runs/batch", "langsmith-batch", body, {"content-encoding": "gzip"}
    )
    assert operations[0].kind == "post"


def test_a_port_taken_between_the_probe_and_the_bind_is_tried_again(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    free = iter((25990, 25991))
    monkeypatch.setattr(recorder, "free_port", lambda: next(free))
    real_server = recorder._Server
    tried: list[int] = []

    def server(port: int, ledger: Any, client: Any) -> Any:
        tried.append(port)
        if len(tried) == 1:
            raise OSError(errno.EADDRINUSE, "taken")
        return real_server(0, ledger, client)

    monkeypatch.setattr(recorder, "_Server", server)
    ledger = Ledger(tmp_path / "l.jsonl", "s", "w")
    with httpx.Client() as client:
        recorder.bound(None, ledger, client).server_close()
    assert tried == [25990, 25991]


def test_a_port_that_was_asked_for_is_not_replaced(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    def server(*_: Any) -> Any:
        raise OSError(errno.EADDRINUSE, "taken")

    monkeypatch.setattr(recorder, "_Server", server)
    ledger = Ledger(tmp_path / "l.jsonl", "s", "w")
    with httpx.Client() as client, pytest.raises(OSError, match="taken"):
        recorder.bound(25990, ledger, client)
