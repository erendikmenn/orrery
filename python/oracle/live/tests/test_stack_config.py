"""The live harness must not inherit a shared stack or provider credentials."""

import socket
import subprocess
import sys

import pytest
from orrery_oracle_live.stack import refuse_occupied


def test_isolated_configuration():
    script = (
        "from orrery_oracle_live import stack;"
        "env = stack.environment();"
        "assert env['COMPOSE_PROJECT_NAME'] == stack.PROJECT == 'orrery-w3';"
        "assert 'shared.invalid' not in env['ORRERY_CLICKHOUSE_URL'];"
        "assert 'EXAMPLE_API_KEY' not in env;"
        "assert all(22000 <= port < 23000 for port in stack.PORTS)"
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
        "assert all(27000 <= port < 28000 for port in stack.PORTS);"
        "assert stack.ENDPOINT == 'http://127.0.0.1:27484';"
        "env = stack.environment();"
        "assert env['COMPOSE_PROJECT_NAME'] == 'orrery-w7';"
        "assert ':27123' in env['ORRERY_CLICKHOUSE_URL']"
    )
    subprocess.run([sys.executable, "-c", script], check=True, env={"ORACLE_LANE": "7", "PATH": ""})


def test_a_rerun_passes_over_the_time_wait_a_finished_server_left():
    with socket.socket() as listener:
        listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        listener.bind(("127.0.0.1", 0))
        listener.listen()
        port = listener.getsockname()[1]
        client = socket.create_connection(("127.0.0.1", port))
        accepted, _ = listener.accept()
        accepted.close()  # The side that closes first keeps the TIME-WAIT socket, on `port`.
        assert client.recv(1) == b""
        client.close()
    with socket.socket() as plain, pytest.raises(OSError, match="in use"):
        plain.bind(("127.0.0.1", port))
    refuse_occupied(port)


@pytest.mark.parametrize("address", ["127.0.0.1", "0.0.0.0"])
def test_a_live_listener_is_refused(address):
    with socket.socket() as listener:
        listener.bind((address, 0))
        listener.listen()
        with pytest.raises(OSError, match=r"in use|has a listener"):
            refuse_occupied(listener.getsockname()[1])


def test_a_listener_is_refused_where_the_bind_alone_would_pass_it(monkeypatch):
    # A BSD stack lets the probe's bind sit beside a wildcard listener; Linux cannot.
    with socket.socket() as listener:
        listener.bind(("0.0.0.0", 0))
        listener.listen()
        monkeypatch.setattr(socket.socket, "bind", lambda *_: None)
        with pytest.raises(OSError, match="has a listener"):
            refuse_occupied(listener.getsockname()[1])
