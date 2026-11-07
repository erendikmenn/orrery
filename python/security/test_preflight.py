import socket
from typing import Any

import pytest

from security.preflight import refuse_occupied, validate

ENV = {
    "COMPOSE_PROJECT_NAME": "orrery-w4",
    "ORRERY_CLICKHOUSE_HTTP_PORT": "44123",
    "ORRERY_CLICKHOUSE_NATIVE_PORT": "44900",
    "ORRERY_POSTGRES_PORT": "44432",
    "ORRERY_S3_PORT": "44333",
    "ORRERY_E2E_PORT": "44484",
    "ORRERY_E2E_AUTH_PORT": "44485",
    "ORRERY_E2E_GRPC_PORT": "44317",
    "ORRERY_E2E_AUTH_GRPC_PORT": "44318",
    "ORRERY_CLICKHOUSE_URL": "http://127.0.0.1:44123",
    "ORRERY_DATABASE_URL": "postgres://orrery:orrery-dev@127.0.0.1:44432/orrery",
    "AWS_ENDPOINT_URL": "http://127.0.0.1:44333",
}


def test_isolated_settings_are_accepted() -> None:
    validate(ENV)


@pytest.mark.parametrize(
    "replacement",
    [
        {"COMPOSE_PROJECT_NAME": "orrery"},
        {"ORRERY_POSTGRES_PORT": "15432"},
        {"ORRERY_DATABASE_URL": "postgres://orrery:orrery-dev@127.0.0.1:15432/orrery"},
        {"ORRERY_E2E_AUTH_PORT": "44484"},
        {"ORRERY_E2E_AUTH_PORT": "44494"},
    ],
)
def test_shared_ports_projects_and_depth_port_collisions_are_rejected(
    replacement: dict[str, Any],
) -> None:
    with pytest.raises(ValueError, match=r"security|isolated|44000"):
        validate({**ENV, **replacement})


def test_a_worktree_project_owns_only_its_own_port_range() -> None:
    moved = {
        name: value.replace("44", "47") if name != "COMPOSE_PROJECT_NAME" else "orrery-w7"
        for name, value in ENV.items()
    }
    validate(moved)
    with pytest.raises(ValueError, match="47000"):
        validate({**moved, "ORRERY_E2E_PORT": "44484"})
    with pytest.raises(ValueError, match="47000"):
        validate(
            {**moved, "COMPOSE_PROJECT_NAME": "orrery-w7", "ORRERY_SECURITY_ZAP_PORT": "44487"}
        )


def test_a_rerun_passes_over_the_time_wait_a_finished_server_left() -> None:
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
def test_a_live_listener_is_still_refused(address: str) -> None:
    with socket.socket() as listener:
        listener.bind((address, 0))
        listener.listen()
        with pytest.raises(OSError, match=r"in use|has a listener"):
            refuse_occupied(listener.getsockname()[1])
