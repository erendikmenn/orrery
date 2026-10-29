"""LIM-010 default deadlines over real TCP, with every persistent store checked."""

import socket
import threading
import time
from concurrent.futures import ThreadPoolExecutor

import pytest

from security.stack import Stack


def slow(stack: Stack, kind: str) -> tuple[int, float]:
    tenant = stack.tenants[0]
    path = "/langsmith/runs" if kind == "idle" else "/v1/traces"
    media = "application/json"
    if kind == "examples":
        path = f"/langsmith/v1/platform/datasets/{tenant.ids['dataset_id']}/examples"
        media = "multipart/form-data; boundary=slow"
    stopped = threading.Event()
    connection = socket.create_connection(
        ("127.0.0.1", int(stack.env["ORRERY_E2E_AUTH_PORT"])), timeout=320
    )
    # No secret-bearing wire buffer is retained in a traceback local.
    connection.sendall(
        (
            f"POST {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: {media}\r\n"
            "Transfer-Encoding: chunked\r\nConnection: close\r\n"
            f"x-api-key: {tenant.keys['valid']}\r\n\r\n1\r\n \r\n"
        ).encode()
    )

    def write() -> None:
        while not stopped.wait(10):
            try:
                connection.sendall(b"1\r\n \r\n")
            except OSError:
                return

    writer = threading.Thread(target=write, daemon=True)
    start = time.monotonic()
    if kind != "idle":
        writer.start()
    try:
        response = connection.recv(4096)
        elapsed = time.monotonic() - start
        assert response.startswith(b"HTTP/1.1 "), response
        return int(response.split(b" ", 2)[1]), elapsed
    finally:
        stopped.set()
        connection.close()
        if kind != "idle":
            writer.join(timeout=2)
            assert not writer.is_alive()


def test_lim010_wire_idle_total_and_example_deadlines(request: pytest.FixtureRequest) -> None:
    if not request.config.getoption("--security-heavy"):
        pytest.skip("default 300s wire deadline: just security limits")
    stack = Stack(port_offset=60)
    try:
        stack.start()
        before = stack.snapshot()
        with ThreadPoolExecutor(max_workers=3) as pool:
            results = list(pool.map(lambda kind: slow(stack, kind), ["idle", "total", "examples"]))
        for (status, elapsed), deadline in zip(results, [30, 120, 300], strict=True):
            assert status == 400
            assert deadline <= elapsed < deadline + 10
        assert before == stack.snapshot()
        assert stack.http.get(stack.endpoint + "/healthz").status_code == 200
    finally:
        stack.close()
