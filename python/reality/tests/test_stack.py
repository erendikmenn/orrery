"""The stack refuses to leave its own compose project and port range."""

import base64
import socket
import threading
from pathlib import Path

import pytest

from orrery_reality import recorder, stack


def test_project_and_ports_are_the_assigned_ones() -> None:
    assert stack.PROJECT == "orrery-w8"
    assert all(49000 <= port <= 49999 for port in stack.PORTS)


def held(port: int) -> socket.socket:
    """A listener, which keeps others off the port whatever TIME_WAIT an earlier test left."""
    listener = socket.socket()
    listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    listener.bind(("127.0.0.1", port))
    listener.listen()
    return listener


def test_a_port_a_client_held_for_a_moment_is_waited_for() -> None:
    port = recorder.free_port()
    listener = held(port)
    threading.Timer(0.2, listener.close).start()
    stack.wait_free(port, deadline_s=10)
    held(port).close()


def test_a_port_that_stays_taken_is_named() -> None:
    port = recorder.free_port()
    with held(port), pytest.raises(RuntimeError, match=str(port)):
        stack.wait_free(port, deadline_s=0.1)


def test_waiting_for_a_port_keeps_to_the_assigned_range() -> None:
    with pytest.raises(RuntimeError, match="outside"):
        stack.wait_free(48999)


def test_ports_outside_the_range_are_refused() -> None:
    with pytest.raises(RuntimeError, match="outside"):
        stack.check_port(48999)


def test_inherited_settings_cannot_redirect_the_stack(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("ORRERY_DATABASE_URL", "postgres://elsewhere")
    monkeypatch.setenv("COMPOSE_PROJECT_NAME", "orrery")
    monkeypatch.setenv("OPENAI_API_KEY", "value")
    env = stack.environment()
    assert env["COMPOSE_PROJECT_NAME"] == "orrery-w8"
    assert "49432" in env["ORRERY_DATABASE_URL"]
    assert "OPENAI_API_KEY" not in env


def test_only_the_server_may_reach_the_loopback_bridge() -> None:
    assert "ORRERY_LLM_ALLOWED_HOSTS" not in stack.environment()
    assert "ORRERY_MASTER_KEY" not in stack.environment()
    env = stack.server_environment()
    assert env["ORRERY_LLM_ALLOWED_HOSTS"] == "127.0.0.1"
    assert stack.BRIDGE_PORT in stack.PORTS


def test_each_server_gets_its_own_master_key() -> None:
    first, second = stack.server_environment(), stack.server_environment()
    assert first["ORRERY_MASTER_KEY"] != second["ORRERY_MASTER_KEY"]
    assert len(base64.b64decode(first["ORRERY_MASTER_KEY"])) == 32


def test_a_recorded_pid_alone_is_not_a_running_server(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(stack, "DIRECTORY", tmp_path)
    monkeypatch.setattr(stack, "ENDPOINT", "http://127.0.0.1:9")
    assert not stack.running()
    (tmp_path / "server.pid").write_text("1")
    assert not stack.running()
