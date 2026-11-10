"""A client gets a connection it can reuse, or an honest `Connection: close`.

orrery can answer before it has read a body: a refusal needs only the headers, and
httpx, like most clients, sends the body in a second write. The connection cannot
serve another request until that body is gone, so the answer has to say so.
"""

from __future__ import annotations

import json
import re
import socket
import time

import httpx
import pytest

from security.stack import Stack
from security.test_limits import run_body
from security.wire import chunked, http2, request_head, two_writes

ROUNDS = 20
BAD_KEY = [("x-api-key", "not-a-key"), ("content-type", "application/json")]
BODY = b'{"name": "late"}'
WORKSPACE = "00000000-0000-7000-8000-000000000001"
SURFACES = [
    ("PATCH", f"/api/v1/workspaces/{WORKSPACE}"),
    ("POST", "/api/v1/runs/query"),
    ("POST", "/langsmith/runs"),
    ("POST", "/langsmith/runs/batch"),
    ("POST", "/langsmith/runs/multipart"),
    ("POST", "/v1/traces"),
    ("POST", "/langsmith/otel/v1/traces"),
]


def auth_port(stack: Stack) -> int:
    return int(stack.env["ORRERY_E2E_AUTH_PORT"])


@pytest.mark.parametrize(("method", "path"), SURFACES, ids=[path for _, path in SURFACES])
def test_a_refusal_before_a_late_body_never_closes_unannounced(
    stack: Stack, method: str, path: str
) -> None:
    port = auth_port(stack)
    headers = [*BAD_KEY, ("content-length", str(len(BODY)))]
    head = request_head(port, method, path, headers, close=False)
    outcomes = [two_writes(port, head, BODY) for _ in range(ROUNDS)]
    assert {status for status, _ in outcomes} == {401}
    assert {outcome for _, outcome in outcomes} <= {"announced", "reused"}, outcomes


def test_a_pooled_client_loses_nothing_to_refused_requests(stack: Stack) -> None:
    url = f"{stack.endpoint}/api/v1/workspaces/{WORKSPACE}"
    with httpx.Client(timeout=5) as client:
        for _ in range(ROUNDS * 5):
            refused = client.patch(url, headers={"x-api-key": "not-a-key"}, content=BODY)
            assert refused.status_code == 401
            assert client.get(stack.endpoint + "/healthz").status_code == 200


def run_batch(stack: Stack) -> tuple[bytes, list[tuple[str, str]]]:
    body = json.dumps({"post": [run_body()], "patch": []}).encode()
    key = stack.tenants[0].keys["valid"]
    return body, [("x-api-key", key), ("content-type", "application/json")]


def test_a_body_that_was_read_keeps_the_connection(stack: Stack) -> None:
    port = auth_port(stack)
    body, headers = run_batch(stack)
    headers = [*headers, ("content-length", str(len(body)))]
    head = request_head(port, "POST", "/langsmith/runs/batch", headers, close=False)
    assert two_writes(port, head, body) == (202, "reused")


def test_a_chunked_body_that_was_read_keeps_the_connection(stack: Stack) -> None:
    port = auth_port(stack)
    body, headers = run_batch(stack)
    headers = [*headers, ("transfer-encoding", "chunked")]
    head = request_head(port, "POST", "/langsmith/runs/batch", headers, close=False)
    assert two_writes(port, head, chunked([body])) == (202, "reused")


def test_a_chunked_multipart_body_that_was_read_keeps_the_connection(stack: Stack) -> None:
    port = auth_port(stack)
    run = run_body()
    content = json.dumps(run)
    body = (
        f'--part\r\nContent-Disposition: form-data; name="post.{run["id"]}"\r\n'
        f"Content-Type: application/json\r\nContent-Length: {len(content)}\r\n\r\n"
        f"{content}\r\n--part--\r\n"
    ).encode()
    headers = [
        ("x-api-key", stack.tenants[0].keys["valid"]),
        ("content-type", "multipart/form-data; boundary=part"),
        ("transfer-encoding", "chunked"),
    ]
    head = request_head(port, "POST", "/langsmith/runs/multipart", headers, close=False)
    assert two_writes(port, head, chunked([body])) == (202, "reused")


def test_http2_refuses_a_stream_and_keeps_connection_headers_out(stack: Stack) -> None:
    # What the client sees, which hyper guards too: it strips such a header from any HTTP/2
    # answer. That announce_close adds none is an_unread_body_is_announced_on_http_1_only.
    answer = http2(
        auth_port(stack),
        "PATCH",
        f"/api/v1/workspaces/{WORKSPACE}",
        BAD_KEY,
        [BODY],
    )
    assert answer.status == 401
    assert "connection" not in answer.headers
    assert "keep-alive" not in answer.headers


def test_the_keep_alive_hint_matches_the_real_idle_close(stack: Stack) -> None:
    port = auth_port(stack)
    with socket.create_connection(("127.0.0.1", port), timeout=20) as connection:
        connection.sendall(request_head(port, "GET", "/healthz", [], close=False))
        answer = b""
        while b"\r\n\r\n" not in answer:
            answer += connection.recv(65536)
        answered = time.monotonic()
        while connection.recv(65536):
            pass
    idle = time.monotonic() - answered
    match = re.search(rb"^keep-alive: timeout=(\d+)\r?$", answer, re.IGNORECASE | re.MULTILINE)
    assert match, answer[:200]
    assert int(match[1]) == 9, answer[:200]
    # The announced 9 s holds, and the real close comes at the 10 s limit.
    assert 9.0 <= idle < 10.5, f"closed after {idle:.3f} s"
