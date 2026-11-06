"""The harness's own request helper."""

from __future__ import annotations

import httpx
import pytest

from security.stack import once_more_if_disconnected


def test_a_disconnected_request_is_repeated_once() -> None:
    calls = []

    def send() -> httpx.Response:
        calls.append(1)
        if len(calls) == 1:
            raise httpx.RemoteProtocolError("Server disconnected")
        return httpx.Response(200)

    assert once_more_if_disconnected(send).status_code == 200
    assert len(calls) == 2


def test_a_second_disconnect_is_a_failure() -> None:
    calls = []

    def send() -> httpx.Response:
        calls.append(1)
        raise httpx.RemoteProtocolError("Server disconnected")

    with pytest.raises(httpx.RemoteProtocolError):
        once_more_if_disconnected(send)
    assert len(calls) == 2
