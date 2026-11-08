import socket
from typing import Any

import pytest

from security.preflight import refuse_occupied, validate

ENV = {
    "COMPOSE_PROJECT_NAME": "orrery-w4",
    "ORRERY_CLICKHOUSE_HTTP_PORT": "23123",
    "ORRERY_CLICKHOUSE_NATIVE_PORT": "23900",
    "ORRERY_POSTGRES_PORT": "23432",
    "ORRERY_S3_PORT": "23333",
    "ORRERY_E2E_PORT": "23484",
    "ORRERY_E2E_AUTH_PORT": "23485",
    "ORRERY_E2E_GRPC_PORT": "23317",
    "ORRERY_E2E_AUTH_GRPC_PORT": "23318",
    "ORRERY_CLICKHOUSE_URL": "http://127.0.0.1:23123",
    "ORRERY_DATABASE_URL": "postgres://orrery:orrery-dev@127.0.0.1:23432/orrery",
    "AWS_ENDPOINT_URL": "http://127.0.0.1:23333",
}


def test_isolated_settings_are_accepted() -> None:
    validate(ENV)


@pytest.mark.parametrize(
    "replacement",
    [
        {"COMPOSE_PROJECT_NAME": "orrery"},
        {"ORRERY_POSTGRES_PORT": "15432"},
        {"ORRERY_DATABASE_URL": "postgres://orrery:orrery-dev@127.0.0.1:15432/orrery"},
        {"ORRERY_E2E_AUTH_PORT": "23484"},
        {"ORRERY_E2E_AUTH_PORT": "23494"},
    ],
)
def test_shared_ports_projects_and_depth_port_collisions_are_rejected(
    replacement: dict[str, Any],
) -> None:
    with pytest.raises(ValueError, match=r"security|isolated|23000"):
        validate({**ENV, **replacement})


def test_a_worktree_project_owns_only_its_own_port_range() -> None:
    moved: dict[str, str] = {
        name: value.replace(":23", ":27") if "://" in value else value.replace("23", "27", 1)
        for name, value in ENV.items()
    }
    moved["COMPOSE_PROJECT_NAME"] = "orrery-w7"
    validate(moved)
    with pytest.raises(ValueError, match="27000"):
        validate({**moved, "ORRERY_E2E_PORT": "23484"})
    with pytest.raises(ValueError, match="27000"):
        validate({**moved, "ORRERY_S3_PORT": "23333"})


def test_a_project_without_a_lane_is_refused() -> None:
    with pytest.raises(ValueError, match=r"deploy/ports\.toml"):
        validate({**ENV, "COMPOSE_PROJECT_NAME": "orrery-w10"})


def test_the_old_ephemeral_ports_are_refused() -> None:
    with pytest.raises(ValueError, match="23000"):
        validate({**ENV, "ORRERY_E2E_PORT": "44484"})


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


def test_a_listener_is_refused_where_the_bind_alone_would_pass_it(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    # A BSD stack lets the probe's bind sit beside a wildcard listener; Linux cannot.
    with socket.socket() as listener:
        listener.bind(("0.0.0.0", 0))
        listener.listen()
        monkeypatch.setattr(socket.socket, "bind", lambda *_: None)
        with pytest.raises(OSError, match="has a listener"):
            refuse_occupied(listener.getsockname()[1])
