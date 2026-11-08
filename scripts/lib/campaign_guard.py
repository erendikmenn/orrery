"""Private stdlib implementation of the shell campaign preflight; no secret output."""

from __future__ import annotations

import contextlib
import errno
import os
import random
import re
import shutil
import socket
import sys
import tomllib
from collections.abc import Mapping
from pathlib import Path
from urllib.parse import urlsplit

MIN_FREE_BYTES = 80 * 1024**3
# deploy/ports.toml stops below the ephemeral range Linux assigns by default
# (32768..60999). A port in that range can be taken by any outbound connection while a
# run has it unpublished, and the TIME-WAIT socket that connection leaves blocks a
# Docker publish for 60 s.
LANES = tomllib.loads((Path(__file__).parents[2] / "deploy/ports.toml").read_text())["lanes"]
CAMPAIGN_PORTS = tuple(LANES["orrery-campaign"]["ports"])
ASSIGNED_PORTS = tuple(LANES["orrery-w5"]["ports"])
PORT_VARIABLES = (
    "ORRERY_HTTP_PORT",
    "ORRERY_GRPC_PORT",
    "ORRERY_CLICKHOUSE_HTTP_PORT",
    "ORRERY_CLICKHOUSE_NATIVE_PORT",
    "ORRERY_POSTGRES_PORT",
    "ORRERY_S3_PORT",
    "ORRERY_INGEST_PORT",
    "ORRERY_WORKER_PORT",
)


class GuardError(Exception):
    """A safe, deliberately value-free preflight diagnostic."""


def check_project(project: str) -> None:
    if project != "orrery-w5" and not re.fullmatch(r"orrery-campaign-[a-z0-9][a-z0-9_-]*-[0-9]+", project):
        raise GuardError("COMPOSE_PROJECT_NAME must be orrery-campaign-<suite>-<n>")


def check_disk(path: Path) -> None:
    if shutil.disk_usage(path).free < MIN_FREE_BYTES:
        raise GuardError("campaign filesystem has less than 80 GiB free")


def parse_port(value: str, name: str, *, assigned: bool = False) -> int:
    lower, upper = ASSIGNED_PORTS if assigned else CAMPAIGN_PORTS
    if (
        len(value) != 5
        or not value.isascii()
        or not value.isdecimal()
        or not lower <= int(value) <= upper
    ):
        raise GuardError(f"{name} must be an integer in {lower}..{upper}")
    return int(value)


def check_urls(env: Mapping[str, str], ports: list[int]) -> None:
    """Refuse inherited URLs/listeners pointing outside the checked host ports."""
    for name, position in (
        ("ORRERY_ENDPOINT", 0),
        ("ORRERY_CLICKHOUSE_URL", 2),
        ("ORRERY_DATABASE_URL", 4),
        ("AWS_ENDPOINT_URL", 5),
        ("ORRERY_TEST_S3_URL", 5),
    ):
        if env.get(name):
            try:
                parsed = urlsplit(env[name])
                valid = parsed.hostname == "127.0.0.1" and parsed.port == ports[position]
            except ValueError:
                valid = False
            if not valid:
                raise GuardError(f"{name} must use 127.0.0.1 and its selected campaign port")
    for name, position in (("ORRERY_LISTEN", 0), ("ORRERY_OTLP_GRPC_LISTEN", 1)):
        if env.get(name) and env[name] != f"127.0.0.1:{ports[position]}":
            raise GuardError(f"{name} must use 127.0.0.1 and its selected campaign port")


def bind_as_a_server(port: int) -> socket.socket:
    """Bind `port` the way orrery and a Docker publish do; raise OSError for a listener.

    SO_REUSEADDR passes the TIME-WAIT sockets of connections a finished server accepted,
    which fail a plain bind for 60 s and block neither of those binds. A number that is
    fixed before the run starts has to pass this, not the plain bind.
    """
    probe = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    try:
        probe.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        # Wildcard detects listeners on any IPv4 interface, not only loopback.
        probe.bind(("0.0.0.0", port))
        # BSD stacks let that bind sit beside a 127.0.0.1 listener, so ask for the listener too.
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as client:
            client.settimeout(1)
            if client.connect_ex(("127.0.0.1", port)) == 0:
                raise OSError(errno.EADDRINUSE, "port has a listener")
    except OSError:
        probe.close()
        raise
    return probe


def allocate_ports(env: Mapping[str, str]) -> list[int]:
    """Hold all probes until every port is checked; allocation is still advisory.

    A port the guard picks itself keeps the plain bind: it can take another number, and
    that bind excludes a second guard's pick. A required port has only its one number.
    """
    assigned = env.get("COMPOSE_PROJECT_NAME") == "orrery-w5"
    explicit = {
        name: parse_port(env[name], name, assigned=assigned)
        for name in PORT_VARIABLES if env.get(name)
    }
    extra_ports = [
        parse_port(raw, "ORRERY_CAMPAIGN_REQUIRED_PORTS", assigned=assigned)
        for raw in env.get("ORRERY_CAMPAIGN_REQUIRED_PORTS", "").replace(",", " ").split()
    ]
    reserved = [*explicit.values(), *extra_ports]
    if len(reserved) != len(set(reserved)):
        raise GuardError("required campaign ports must be distinct")
    selected: list[int] = []
    with contextlib.ExitStack() as stack:
        lower, upper = ASSIGNED_PORTS if assigned else CAMPAIGN_PORTS
        candidates = [port for port in range(lower, upper + 1) if port not in reserved]
        random.SystemRandom().shuffle(candidates)
        for name in PORT_VARIABLES:
            requested = explicit.get(name)
            options = [requested] if requested is not None else candidates
            for port in options:
                if port in selected:
                    if requested:
                        raise GuardError("required campaign ports must be distinct")
                    continue
                try:
                    if requested:
                        stack.enter_context(bind_as_a_server(port))
                    else:
                        probe = stack.enter_context(
                            socket.socket(socket.AF_INET, socket.SOCK_STREAM)
                        )
                        probe.bind(("0.0.0.0", port))
                except OSError:
                    if requested:
                        raise GuardError(f"{name} is unavailable") from None
                    continue
                selected.append(port)
                break
            else:
                raise GuardError(f"no free campaign TCP ports in {lower}..{upper}")
        for port in extra_ports:
            if port in selected:
                raise GuardError("required campaign ports must be distinct")
            try:
                stack.enter_context(bind_as_a_server(port))
            except OSError:
                raise GuardError("an additional required campaign port is unavailable") from None
            selected.append(port)
        check_urls(env, selected)
    return selected[: len(PORT_VARIABLES)]


def check_released(env: Mapping[str, str]) -> None:
    """Refuse a port that a process still holds after a stack's teardown.

    Free disk says nothing about a teardown, so the next preflight is what checks it.
    """
    assigned = env.get("COMPOSE_PROJECT_NAME") == "orrery-w5"
    for name in PORT_VARIABLES:
        port = parse_port(env.get(name, ""), name, assigned=assigned)
        try:
            bind_as_a_server(port).close()
        except OSError:
            raise GuardError(f"{name} is unavailable") from None


def main(arguments: list[str]) -> int:
    try:
        check_project(os.environ.get("COMPOSE_PROJECT_NAME", ""))
        if arguments == ["--released"]:
            check_released(os.environ)
            return 0
        check_disk(Path(os.environ.get("ORRERY_CAMPAIGN_DISK_PATH", ".")))
        print(" ".join(map(str, allocate_ports(os.environ))))
    except (GuardError, OSError):
        # OS errors can contain file paths; never interpolate arbitrary environment values.
        error = sys.exception()
        message = (
            str(error) if isinstance(error, GuardError) else "cannot inspect campaign filesystem"
        )
        print(f"campaign guard: {message}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
