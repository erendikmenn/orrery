"""The stack refuses to leave its own compose project and port range."""

import pytest

from orrery_reality import stack


def test_project_and_ports_are_the_assigned_ones() -> None:
    assert stack.PROJECT == "orrery-w8"
    assert all(49000 <= port <= 49999 for port in stack.PORTS)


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
