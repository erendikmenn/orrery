"""A worktree's allocated range (orrery-wN owns 40000 + 1000 N) overrides generic campaign ports."""

from __future__ import annotations

import os
import re
import socket
from collections.abc import Mapping
from urllib.parse import urlsplit

PORTS = (
    "ORRERY_CLICKHOUSE_HTTP_PORT",
    "ORRERY_CLICKHOUSE_NATIVE_PORT",
    "ORRERY_POSTGRES_PORT",
    "ORRERY_S3_PORT",
    "ORRERY_E2E_PORT",
    "ORRERY_E2E_GRPC_PORT",
    "ORRERY_E2E_AUTH_PORT",
    "ORRERY_E2E_AUTH_GRPC_PORT",
)


def validate(env: Mapping[str, str]) -> None:
    project = re.fullmatch(
        r"orrery-(?:w([0-9]+)|campaign-security-[0-9]+)", env.get("COMPOSE_PROJECT_NAME", "")
    )
    if not project:
        raise ValueError(
            "security requires its own orrery-wN or orrery-campaign-security-N project"
        )
    base = 40000 + 1000 * int(project[1]) if project[1] else 44000
    ports = [int(env[name]) for name in PORTS]
    ports += [
        int(env.get("ORRERY_SECURITY_PROVIDER_PORT", str(base + 486))),
        int(env.get("ORRERY_SECURITY_ZAP_PORT", str(base + 487))),
    ]
    ports += [int(env[name]) + 10 for name in PORTS[4:]]  # crash-isolated depth fixture
    if len(set(ports)) != len(ports) or not all(base <= port <= base + 999 for port in ports):
        raise ValueError(f"all security ports must be distinct and inside {base}..{base + 999}")
    for url, port in (
        ("ORRERY_CLICKHOUSE_URL", PORTS[0]),
        ("ORRERY_DATABASE_URL", PORTS[2]),
        ("AWS_ENDPOINT_URL", PORTS[3]),
    ):
        parsed = urlsplit(env[url])
        if parsed.hostname != "127.0.0.1" or parsed.port != int(env[port]):
            raise ValueError(f"{url} must use loopback and the isolated configured port")


def main() -> None:
    validate(os.environ)
    # Refuse an occupied server port instead of attaching tests to someone else's
    # server. Database ports are owned by the project checked above.
    for name in PORTS[4:]:
        for offset in (0, 10):
            with socket.socket() as probe:
                probe.bind(("127.0.0.1", int(os.environ[name]) + offset))


if __name__ == "__main__":
    main()
