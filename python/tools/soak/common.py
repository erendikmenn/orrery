"""Bounded local HTTP and project-scoped Docker operations; no credential output."""

from __future__ import annotations

import http.client
import json
import os
import re
import subprocess
import time
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[3]
ROLES = ("ingest", "api", "worker")
PORT_NAMES = (
    "ORRERY_HTTP_PORT",
    "ORRERY_GRPC_PORT",
    "ORRERY_CLICKHOUSE_HTTP_PORT",
    "ORRERY_CLICKHOUSE_NATIVE_PORT",
    "ORRERY_POSTGRES_PORT",
    "ORRERY_S3_PORT",
    "ORRERY_INGEST_PORT",
    "ORRERY_WORKER_PORT",
)
# Creating, stopping or removing a container waits for a sync of the whole Docker
# filesystem: a no-op `docker run --rm` took 62.6 s behind 6 GiB of unsynced writes
# and 0.26 s on a quiet disk. vm.dirty_ratio allows about 10 GiB on the campaign host,
# over 100 s for each sync at its 105 MB/s, so 120 s failed steps that were only waiting.
STEP_TIMEOUT_SECONDS = 600
# A step this slow finished but may have distorted its schedule; the manifest says so.
SLOW_STEP_SECONDS = 20
# A step name is built from these words only, so argv values such as SQL,
# passwords or generated names cannot reach a manifest.
STEP_WORDS = frozenset(
    {
        *ROLES,
        "admin",
        "bash",
        "cargo",
        "clickhouse",
        "clickhouse-client",
        "clickhouse-proxy",
        "compose",
        "create-api-key",
        "create-organization",
        "create-workspace",
        "docker",
        "down",
        "exec",
        "git",
        "inspect",
        "kill",
        "logs",
        "migrate",
        "pause",
        "pg_dump",
        "pg_restore",
        "postgres",
        "postgres-proxy",
        "ps",
        "psql",
        "python3",
        "replay",
        "restart",
        "run",
        "rustc",
        "s3",
        "s3-proxy",
        "scripts/lib/campaign-guard.sh",
        "scripts/lib/campaign_guard.py",
        "start",
        "stop",
        "unpause",
        "up",
        "update",
        "version",
        "volume",
    }
)
# Fixed strings a failed step may print. A manifest gets the matching constant,
# never the text around it: raw output can hold credentials and API keys.
FAILURE_MARKERS = (
    "cannot migrate the target ClickHouse database",
    "ClickHouse migration failed",
    "Postgres migration failed",
    "cannot connect to Postgres",
    "cannot open the blob store",
    "cannot list the archive",
    "cannot read the target database",
    "already holds events of workspace",
    "cannot load the model prices",
    "cannot replay workspace",
    "replayed writes could not be stored",
    "campaign filesystem has less than 80 GiB free",
    *(name + " is unavailable" for name in PORT_NAMES),
    "address already in use",
    "port is already allocated",
    "has active endpoints",
    "No such container",
    "is not running",
    "no space left on device",
    "UNKNOWN_DATABASE",
    "TABLE_IS_READ_ONLY",
    "Timeout exceeded",
    "connection refused",
    "Connection refused",
    "connection reset",
    "Connection reset",
)


class StepError(RuntimeError):
    """A failed runner step; holds fixed text and numbers, never subprocess output."""

    def __init__(self, step: str, exit_code: int | None, reason: str) -> None:
        super().__init__(f"{step}: {reason}; raw output suppressed")
        self.step = step
        self.exit_code = exit_code
        self.reason = reason


def step_name(args: list[str]) -> str:
    return " ".join(word for word in args if word in STEP_WORDS) or "unnamed step"


def failure_reason(exit_code: int, output: str) -> str:
    """Name a failure by a fixed marker, or by its exit code when none matches."""
    for marker in FAILURE_MARKERS:
        if marker in output:
            return marker
    if exit_code < 0:
        return f"killed by signal {-exit_code}"
    if exit_code > 128:
        return f"exit status suggests signal {exit_code - 128}"
    return "no known failure marker in the suppressed output"


def failure_record(phase: str, error: BaseException) -> dict[str, Any]:
    """What a manifest keeps of an error; only `StepError` fields are descriptive."""
    record: dict[str, Any] = {"phase": phase, "category": type(error).__name__}
    if isinstance(error, StepError):
        record |= {"step": error.step, "exit_code": error.exit_code, "reason": error.reason}
    return record


def acknowledged(status: object) -> bool:
    """Every 2xx acknowledges data, even an unexpected success status."""
    return isinstance(status, int) and (200 <= status < 300 or status == 409)


def now_us() -> int:
    return time.time_ns() // 1000


def write_json(path: Path, value: object) -> None:
    temporary = path.with_suffix(".tmp")
    temporary.write_text(json.dumps(value, indent=2) + "\n")
    temporary.replace(path)


def append_json(path: Path, value: object) -> None:
    with path.open("a") as output:
        output.write(json.dumps(value, separators=(",", ":")) + "\n")
        output.flush()


def request(
    port: int,
    path: str,
    *,
    method: str = "GET",
    body: bytes | None = None,
    headers: dict[str, str] | None = None,
    authenticated: bool = False,
    timeout: float = 2,
) -> tuple[int, dict[str, str], bytes]:
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout)
    try:
        outgoing = dict(headers or {})
        if authenticated:
            outgoing["x-api-key"] = os.environ["ORRERY_API_KEY"]
        connection.request(method, path, body, outgoing)
        response = connection.getresponse()
        data = response.read(2 * 1024 * 1024 + 1)
        if len(data) > 2 * 1024 * 1024:
            raise ValueError("probe response too large")
        return response.status, dict(response.getheaders()), data
    finally:
        connection.close()


class Stack:
    def __init__(self, environment: dict[str, str]) -> None:
        self.env = environment
        self.project = environment["COMPOSE_PROJECT_NAME"]
        if self.project != "orrery-w5" and not re.fullmatch(
            r"orrery-campaign-[a-z0-9][a-z0-9_-]*-[0-9]+", self.project
        ):
            raise ValueError("unsafe compose project")
        self.compose = [
            "docker",
            "compose",
            "--env-file",
            "/dev/null",
            "-p",
            self.project,
            "-f",
            "deploy/docker-compose.yml",
            "-f",
            "deploy/test/split.yml",
            "-f",
            "deploy/test/chaos.yml",
        ]
        self.slow_steps: list[dict[str, Any]] = []
        # A replay of every workspace; scenarios with many workspaces need longer.
        self.replay_timeout: float = STEP_TIMEOUT_SECONDS

    def command(
        self, args: list[str], *, timeout: float = STEP_TIMEOUT_SECONDS, step: str | None = None
    ) -> str:
        name = step or step_name(args)
        started = time.monotonic()
        try:
            result = subprocess.run(
                args,
                cwd=ROOT,
                env=self.env,
                capture_output=True,
                text=True,
                timeout=timeout,
                check=False,
            )
        except subprocess.TimeoutExpired:
            raise StepError(name, None, f"timed out after {timeout:g} s") from None
        finally:
            seconds = time.monotonic() - started
            if seconds >= SLOW_STEP_SECONDS:
                self.slow_steps.append({"step": name, "seconds": round(seconds, 1)})
        if result.returncode:
            # stderr can contain credentials or API-key creation output. Retain neither.
            raise StepError(
                name,
                result.returncode,
                failure_reason(result.returncode, result.stdout + result.stderr),
            )
        return result.stdout

    def call(
        self, *args: str, timeout: float = STEP_TIMEOUT_SECONDS, step: str | None = None
    ) -> str:
        return self.command([*self.compose, *args], timeout=timeout, step=step)

    def assert_empty(self) -> None:
        for resource, command in (
            ("container", ["docker", "ps", "-aq"]),
            ("volume", ["docker", "volume", "ls", "-q"]),
            ("network", ["docker", "network", "ls", "-q"]),
        ):
            if self.command(
                [*command, "--filter", f"label=com.docker.compose.project={self.project}"]
            ).strip():
                raise RuntimeError(f"project still owns a {resource}")

    def container(self, service: str) -> str:
        ids = self.command(
            [
                "docker",
                "ps",
                "-aq",
                "--filter",
                f"label=com.docker.compose.project={self.project}",
                "--filter",
                f"label=com.docker.compose.service={service}",
                "--filter",
                "label=com.docker.compose.oneoff=False",
            ]
        ).split()
        if len(ids) != 1 or not re.fullmatch(r"[a-f0-9]+", ids[0]):
            raise RuntimeError("expected exactly one project-labelled container")
        return ids[0]

    def fault(self, service: str, configuration: dict[str, Any]) -> None:
        self.command(
            [
                "docker",
                "exec",
                self.container(service),
                "bash",
                "/usr/local/bin/proxy",
                "set",
                json.dumps(configuration),
            ]
        )

    def postgres(self, sql: str) -> Any:
        text = self.call(
            "exec",
            "-T",
            "postgres",
            "psql",
            "-U",
            "orrery",
            "-d",
            self.env["ORRERY_TEST_DATABASE"],
            "-XAtq",
            "-v",
            "ON_ERROR_STOP=1",
            "-c",
            "BEGIN READ ONLY; SET LOCAL statement_timeout='1500ms'; " + sql + "; COMMIT;",
            timeout=5,
        )
        return json.loads(text)
