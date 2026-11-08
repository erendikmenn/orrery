from typing import Any

import pytest

from security.preflight import validate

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


def test_the_reality_lane_owns_its_range_below_the_ephemeral_ports() -> None:
    lane = {
        name: value.replace("44", "25") if name != "COMPOSE_PROJECT_NAME" else "orrery-w8"
        for name, value in ENV.items()
    }
    validate(lane)
    with pytest.raises(ValueError, match="25000"):
        validate({**lane, "ORRERY_E2E_PORT": "48484"})
    with pytest.raises(ValueError, match="25000"):
        validate({**lane, "ORRERY_SECURITY_ZAP_PORT": "48487"})
