"""The worktree's port lane, its compose project and the host guards.

Every drill runs on the compose project and the ports that `deploy/.env` names, and
refuses a project outside `deploy/ports.toml`'s lanes, the default `orrery` project
and any project it would share with someone else. Values from the file are fake
local-dev settings (`deploy/.env.example`); no secret is read here.
"""

from __future__ import annotations

import os
import shutil
import socket
import subprocess
import time
import tomllib
from dataclasses import dataclass, field
from pathlib import Path

ROOT = Path(os.environ.get("ORRERY_DRILLS_ROOT") or Path(__file__).resolve().parents[3])
MIN_FREE_BYTES = 80 * 1024**3
#: At most this many orrery* compose projects run on the host at once.
MAX_STACKS = 3
#: Offset of the first port a drill's orrery processes take within the lane.
PROCESS_PORT_OFFSET = 600
PROCESS_PORTS = 100
#: Variables a child process may inherit; everything else (provider keys included)
#: stays out of its environment.
INHERITED = ("PATH", "HOME", "LANG", "TMPDIR", "DOCKER_HOST", "DOCKER_CONTEXT", "UV_CACHE_DIR")


class LaneError(RuntimeError):
    """A refused lane, port or host condition."""


def read_env(path: Path) -> dict[str, str]:
    """`KEY=VALUE` lines of an env file; comments and blank lines skipped."""
    values: dict[str, str] = {}
    for raw in path.read_text().splitlines():
        line = raw.strip()
        if not line or line.startswith("#") or "=" not in line:
            continue
        key, value = line.split("=", 1)
        values[key.strip()] = value.strip().strip('"').strip("'")
    return values


def base_env() -> dict[str, str]:
    """A clean environment for children: no provider keys, no inherited settings."""
    return {key: os.environ[key] for key in INHERITED if key in os.environ}


@dataclass
class Lane:
    project: str
    lower: int
    upper: int
    settings: dict[str, str]
    used: set[int] = field(default_factory=set)

    @property
    def compose(self) -> list[str]:
        return [
            "docker",
            "compose",
            "-p",
            self.project,
            "--env-file",
            str(ROOT / "deploy/.env"),
            "-f",
            str(ROOT / "deploy/docker-compose.yml"),
        ]

    def port(self, name: str) -> int:
        return int(self.settings[name])

    def free_process_port(self) -> int:
        """A lane port no process listens on, never handed out twice in a run."""
        start = self.lower + PROCESS_PORT_OFFSET
        for port in range(start, min(start + PROCESS_PORTS, self.upper + 1)):
            if port in self.used:
                continue
            with socket.socket() as probe:
                probe.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
                try:
                    probe.bind(("127.0.0.1", port))
                except OSError:
                    continue
            self.used.add(port)
            return port
        raise LaneError("no free process port left in the lane")

    def release(self, *ports: int) -> None:
        self.used.difference_update(ports)


def load_lane(env_file: Path | None = None) -> Lane:
    settings = read_env(env_file or ROOT / "deploy/.env")
    project = settings.get("COMPOSE_PROJECT_NAME", "")
    lanes = tomllib.loads((ROOT / "deploy/ports.toml").read_text())["lanes"]
    if project in ("", "orrery", "orrery-trial") or project not in lanes:
        raise LaneError("deploy/.env must name a worktree lane of deploy/ports.toml")
    if not project.startswith("orrery-w"):
        raise LaneError("drills run only on a worktree lane (orrery-w<n>)")
    lower, upper = lanes[project]["ports"]
    for key, value in settings.items():
        if key.endswith("_PORT") and not lower <= int(value) <= upper:
            raise LaneError(f"{key} is outside the lane {lower}..{upper}")
    for key in ("ORRERY_CLICKHOUSE_HTTP_PORT", "ORRERY_POSTGRES_PORT", "ORRERY_S3_PORT"):
        if key not in settings:
            raise LaneError(f"deploy/.env lacks {key}")
    return Lane(project, lower, upper, settings)


def running_projects() -> set[str]:
    out = subprocess.run(
        ["docker", "ps", "--format", '{{.Label "com.docker.compose.project"}}'],
        capture_output=True,
        text=True,
        check=True,
        env=base_env(),
    ).stdout
    return {line for line in out.splitlines() if line}


def wait_for_stack_slot(project: str, timeout: float = 6 * 3600, poll: float = 60) -> float:
    """Waits until `project` runs or fewer than MAX_STACKS orrery* projects do."""
    started = time.monotonic()
    while True:
        projects = {p for p in running_projects() if p.startswith("orrery")}
        if project in projects or len(projects) < MAX_STACKS:
            return time.monotonic() - started
        if time.monotonic() - started > timeout:
            raise LaneError("no free stack slot within the timeout")
        time.sleep(poll)


def check_disk(path: Path = ROOT) -> int:
    free = shutil.disk_usage(path).free
    if free < MIN_FREE_BYTES:
        raise LaneError("the filesystem has less than 80 GiB free")
    return free
