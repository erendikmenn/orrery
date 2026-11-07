"""The live harness must not inherit a shared stack or provider credentials."""

import subprocess
import sys


def test_isolated_configuration():
    script = (
        "from orrery_oracle_live import stack;"
        "env = stack.environment();"
        "assert env['COMPOSE_PROJECT_NAME'] == stack.PROJECT == 'orrery-w3';"
        "assert 'shared.invalid' not in env['ORRERY_CLICKHOUSE_URL'];"
        "assert 'EXAMPLE_API_KEY' not in env;"
        "assert all(43000 <= port < 44000 for port in stack.PORTS)"
    )
    # A subprocess of its own: the lane is read on import, and a caller may have one set.
    inherited = {
        "COMPOSE_PROJECT_NAME": "orrery",
        "ORRERY_CLICKHOUSE_URL": "http://shared.invalid",
        "EXAMPLE_API_KEY": "synthetic-not-a-key",
        "PATH": "",
    }
    subprocess.run([sys.executable, "-c", script], check=True, env=inherited)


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
