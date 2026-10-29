"""The live harness must not inherit a shared stack or provider credentials."""

from orrery_oracle_live.stack import PORTS, PROJECT, environment


def test_isolated_configuration(monkeypatch):
    monkeypatch.setenv("COMPOSE_PROJECT_NAME", "orrery")
    monkeypatch.setenv("ORRERY_CLICKHOUSE_URL", "http://shared.invalid")
    monkeypatch.setenv("EXAMPLE_API_KEY", "synthetic-not-a-key")
    env = environment()
    assert env["COMPOSE_PROJECT_NAME"] == PROJECT == "orrery-oracle"
    assert "shared.invalid" not in env["ORRERY_CLICKHOUSE_URL"]
    assert "EXAMPLE_API_KEY" not in env
    assert all(30000 <= port < 40000 for port in PORTS)
