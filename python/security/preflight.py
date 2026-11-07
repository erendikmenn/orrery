"""A worktree's lane in deploy/ports.toml overrides generic campaign ports."""

from __future__ import annotations

import errno
import os
import re
import socket
import tomllib
from collections.abc import Mapping
from pathlib import Path
from urllib.parse import urlsplit

TABLE = Path(__file__).resolve().parents[2] / "deploy/ports.toml"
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
    lanes = tomllib.loads(TABLE.read_text())["lanes"]
    lane = f"orrery-w{project[1]}" if project[1] else "orrery-w4"
    if lane not in lanes:
        raise ValueError(f"security requires a project with a lane in deploy/ports.toml: {lane}")
    base, last = lanes[lane]["ports"]
    ports = [int(env[name]) for name in PORTS]
    ports.append(int(env.get("ORRERY_SECURITY_ZAP_PORT", str(base + 487))))
    ports += [int(env[name]) + 10 for name in PORTS[4:]]  # crash-isolated depth fixture
    if len(set(ports)) != len(ports) or not all(base <= port <= last for port in ports):
        raise ValueError(f"all security ports must be distinct and inside {base}..{last}")
    for url, port in (
        ("ORRERY_CLICKHOUSE_URL", PORTS[0]),
        ("ORRERY_DATABASE_URL", PORTS[2]),
        ("AWS_ENDPOINT_URL", PORTS[3]),
    ):
        parsed = urlsplit(env[url])
        if parsed.hostname != "127.0.0.1" or parsed.port != int(env[port]):
            raise ValueError(f"{url} must use loopback and the isolated configured port")


def refuse_occupied(port: int) -> None:
    """Raise OSError for a listener; pass over a TIME-WAIT socket a finished lane left.

    The server binds with SO_REUSEADDR, so a probe without it would fail a rerun for
    60 s on connections the last run's server accepted and closed.
    """
    with socket.socket() as probe:
        probe.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        probe.bind(("127.0.0.1", port))
    # BSD stacks let that bind sit beside a wildcard listener, so ask for the listener too.
    with socket.socket() as client:
        client.settimeout(1)
        if client.connect_ex(("127.0.0.1", port)) == 0:
            raise OSError(errno.EADDRINUSE, f"port {port} has a listener")


def main() -> None:
    validate(os.environ)
    # Refuse an occupied server port instead of attaching tests to someone else's
    # server. Database ports are owned by the project checked above.
    for name in PORTS[4:]:
        for offset in (0, 10):
            refuse_occupied(int(os.environ[name]) + offset)


if __name__ == "__main__":
    main()
