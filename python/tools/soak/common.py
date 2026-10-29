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

    def command(self, args: list[str], *, timeout: float = 120) -> str:
        result = subprocess.run(
            args,
            cwd=ROOT,
            env=self.env,
            capture_output=True,
            text=True,
            timeout=timeout,
            check=False,
        )
        if result.returncode:
            # stderr can contain credentials or API-key creation output. Retain neither.
            raise RuntimeError("subprocess failed; raw output suppressed")
        return result.stdout

    def call(self, *args: str, timeout: float = 120) -> str:
        return self.command([*self.compose, *args], timeout=timeout)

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
