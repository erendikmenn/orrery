"""The live harness must not inherit a shared stack or provider credentials."""

import subprocess
import sys

from orrery_oracle_live.stack import PORTS, PROJECT, environment


def test_isolated_configuration(monkeypatch):
    monkeypatch.setenv("COMPOSE_PROJECT_NAME", "orrery")
    monkeypatch.setenv("ORRERY_CLICKHOUSE_URL", "http://shared.invalid")
    monkeypatch.setenv("EXAMPLE_API_KEY", "synthetic-not-a-key")
    env = environment()
    assert env["COMPOSE_PROJECT_NAME"] == PROJECT == "orrery-w3"
    assert "shared.invalid" not in env["ORRERY_CLICKHOUSE_URL"]
    assert "EXAMPLE_API_KEY" not in env
    assert all(43000 <= port < 44000 for port in PORTS)


def test_a_lane_moves_the_project_and_every_port_together():
    script = (
        "from orrery_oracle_live import stack;"
        "assert stack.PROJECT == 'orrery-w7';"
        "assert all(47000 <= port < 48000 for port in stack.PORTS);"
        "assert stack.ENDPOINT == 'http://127.0.0.1:47484';"
        "env = stack.environment();"
        "assert env['COMPOSE_PROJECT_NAME'] == 'orrery-w7';"
        "assert ':47123' in env['ORRERY_CLICKHOUSE_URL']"
    )
    subprocess.run([sys.executable, "-c", script], check=True, env={"ORACLE_LANE": "7", "PATH": ""})
