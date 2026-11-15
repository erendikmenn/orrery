"""A red-team round requires both bound listeners and a complete canary count."""

from __future__ import annotations

import errno
import os
import re
import socket
from typing import Any

import httpx
import pytest

from security.redteam.provider import serve


def start_and_close(port: int, canary_port: int) -> None:
    # A regression that returns a nominal stub still releases its listeners.
    stub = serve(port, canary_port, canary_host="127.0.0.1")
    stub.close()


@pytest.mark.parametrize("blocked", ["provider", "canary"])
def test_listener_bind_failure_is_synchronous(blocked: str) -> None:
    host = "127.0.0.1"
    with socket.socket() as occupied:
        occupied.bind((host, 0))
        occupied.listen()
        port = occupied.getsockname()[1]
        with pytest.raises(OSError, match=re.escape(os.strerror(errno.EADDRINUSE))) as caught:
            start_and_close(
                port if blocked == "provider" else 0, port if blocked == "canary" else 0
            )
        assert caught.value.errno == errno.EADDRINUSE


def test_working_listeners_are_ready_and_count_connections_before_close() -> None:
    stub = serve(0, 0, canary_host="127.0.0.1")
    try:
        with httpx.Client(trust_env=False, timeout=2) as client:
            response = client.post(
                f"http://127.0.0.1:{stub.port}/m/ok/v1/chat/completions", json={}
            )
        assert response.status_code == 200
        assert response.json()["usage"] == {"prompt_tokens": 3, "completion_tokens": 2}
        with socket.create_connection(("127.0.0.1", stub.canary_port), timeout=2):
            pass
    finally:
        stub.close()
    assert stub.canary_hits == 1
    assert [request.mode for request in stub.seen] == ["ok"]
    for host, port in (("127.0.0.1", stub.port), ("127.0.0.1", stub.canary_port)):
        with (
            pytest.raises(ConnectionRefusedError),
            socket.create_connection((host, port), timeout=2),
        ):
            pass


def test_an_unusable_canary_listener_cannot_report_a_clean_count(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    bindings = 0

    class FailedAccept(socket.socket):
        is_canary = False

        def bind(self, address: Any) -> None:
            nonlocal bindings
            bindings += 1
            self.is_canary = bindings == 2
            super().bind(address)

        def accept(self) -> tuple[socket.socket, Any]:
            if self.is_canary:
                raise OSError("synthetic canary observation failure")
            return super().accept()

    monkeypatch.setattr(socket, "socket", FailedAccept)
    stub = serve(0, 0, canary_host="127.0.0.1")
    with pytest.raises(RuntimeError, match="canary: OSError"):
        stub.close()
