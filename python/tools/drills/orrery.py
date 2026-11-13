"""orrery binaries of this tree and of earlier revisions, and the processes a drill runs.

An earlier revision is exported with `git archive` into `target/compat/<sha>/src`
and built into `target/compat/<sha>/build`, so no branch is switched and no
worktree is touched. Processes are stopped by their own PID only.
"""

from __future__ import annotations

import base64
import contextlib
import http.client
import json
import os
import signal
import subprocess
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import IO, Any

from .lane import ROOT, Lane, base_env
from .stores import Stores

BUILD_ENV = {"CARGO_INCREMENTAL": "0", "CARGO_PROFILE_DEV_DEBUG": "0"}


class ProcessError(RuntimeError):
    """A failed orrery command or process; fixed text plus exit status only."""


@dataclass(frozen=True)
class Binary:
    label: str
    path: Path
    source: Path

    @property
    def worker_command(self) -> str:
        """The supervised eval worker of this revision (ADR 0015)."""
        return f"exec uv run --directory {self.source / 'python'} --locked --quiet orrery-worker"


def git(*args: str) -> str:
    return subprocess.run(
        ["git", *args], cwd=ROOT, capture_output=True, text=True, check=True, env=base_env()
    ).stdout.strip()


def current() -> Binary:
    path = ROOT / "target/debug/orrery"
    if not path.exists():
        raise ProcessError("build this tree first: cargo build --locked -p orrery-server")
    return Binary("N", path, ROOT)


def previous(revision: str, log: Path) -> Binary:
    """Builds (once) the orrery binary of `revision`."""
    sha = git("rev-parse", "--short=8", revision + "^{commit}")
    home = ROOT / "target/compat" / sha
    binary = home / "build/debug/orrery"
    if not binary.exists():
        source = home / "src"
        source.mkdir(parents=True, exist_ok=True)
        archive = subprocess.run(
            ["git", "archive", sha], cwd=ROOT, capture_output=True, check=True, env=base_env()
        ).stdout
        subprocess.run(["tar", "-x", "-C", str(source)], input=archive, check=True)
        with log.open("ab") as out:
            built = subprocess.run(
                ["cargo", "build", "--locked", "-p", "orrery-server", "--target-dir", "../build"],
                cwd=source,
                env={**base_env(), **BUILD_ENV},
                stdout=out,
                stderr=subprocess.STDOUT,
                timeout=3600,
                check=False,
            )
        if built.returncode:
            raise ProcessError(f"build of {sha} exited {built.returncode}")
    return Binary(sha, binary, home / "src")


def random_key() -> str:
    return base64.b64encode(os.urandom(32)).decode()


def request(
    port: int,
    path: str,
    *,
    method: str = "GET",
    body: Any = None,
    headers: dict[str, str] | None = None,
    timeout: float = 30,
) -> tuple[int, Any]:
    """One local HTTP call; JSON in and out when there is a body."""
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout)
    try:
        payload = None if body is None else json.dumps(body).encode()
        all_headers = {"Accept": "application/json", **(headers or {})}
        if payload is not None:
            all_headers["Content-Type"] = "application/json"
        connection.request(method, path, body=payload, headers=all_headers)
        response = connection.getresponse()
        raw = response.read()
    finally:
        connection.close()
    try:
        value = json.loads(raw) if raw else None
    except ValueError:
        value = raw.decode(errors="replace")[:200]
    return response.status, value


@dataclass
class Deployment:
    """The settings one logical deployment's processes share."""

    stores: Stores
    pg_database: str
    ch_database: str
    blob_url: str
    master_key: str = field(default_factory=random_key)
    previous_master_keys: list[str] = field(default_factory=list)
    signing_key: str = field(default_factory=random_key)
    auth: str = "local"
    extra: dict[str, str] = field(default_factory=dict)

    def env(self) -> dict[str, str]:
        env = {
            **base_env(),
            "ORRERY_DATABASE_URL": self.stores.pg_url(self.pg_database),
            "ORRERY_CLICKHOUSE_URL": self.stores.ch_url,
            "ORRERY_CLICKHOUSE_USER": self.stores.ch_user,
            "ORRERY_CLICKHOUSE_PASSWORD": self.stores.ch_password,
            "ORRERY_CLICKHOUSE_DATABASE": self.ch_database,
            "ORRERY_BLOB_URL": self.blob_url,
            "ORRERY_MASTER_KEY": self.master_key,
            "ORRERY_URL_SIGNING_KEY": self.signing_key,
            "ORRERY_AUTH": self.auth,
            "ORRERY_LOG_FORMAT": "json",
            "ORRERY_INGEST_MAX_START_AGE_DAYS": str(100 * 365),
            "AWS_ENDPOINT_URL": self.stores.s3_endpoint,
            "AWS_ACCESS_KEY_ID": self.stores.lane.settings.get("ORRERY_S3_ACCESS_KEY_ID", "orrery"),
            "AWS_SECRET_ACCESS_KEY": self.stores.lane.settings.get(
                "ORRERY_S3_SECRET_ACCESS_KEY", "orrery-dev-secret"
            ),
            "AWS_REGION": "us-east-1",
            "AWS_ALLOW_HTTP": "true",
            "ORRERY_WORKER_COMMAND": "exec sleep 86400",
        }
        if self.previous_master_keys:
            env["ORRERY_PREVIOUS_MASTER_KEYS"] = ",".join(self.previous_master_keys)
        env.update(self.extra)
        return env

    def command(
        self,
        binary: Binary,
        *args: str,
        log: Path,
        timeout: float = 900,
        env: dict[str, str] | None = None,
    ) -> tuple[int, str]:
        """Runs a one-off command; stdout returned, stderr appended to `log`."""
        with log.open("ab") as err:
            result = subprocess.run(
                [str(binary.path), *args],
                cwd=ROOT,
                env={**self.env(), **(env or {})},
                stdout=subprocess.PIPE,
                stderr=err,
                timeout=timeout,
                check=False,
            )
        return result.returncode, result.stdout.decode()

    def start(
        self,
        lane: Lane,
        binary: Binary,
        log: Path,
        *,
        role: str = "all",
        migrate: bool | None = None,
        env: dict[str, str] | None = None,
    ) -> Process:
        http_port = lane.free_process_port()
        grpc_port = lane.free_process_port()
        args = [
            str(binary.path),
            "--role",
            role,
            "--listen",
            f"127.0.0.1:{http_port}",
            "--otlp-grpc-listen",
            f"127.0.0.1:{grpc_port}",
        ]
        if migrate is not None:
            args += ["--migrate", "true" if migrate else "false"]
        settings = {**self.env(), **(env or {})}
        if role != "all":
            # Split roles never supervise a worker and refuse the setting.
            settings.pop("ORRERY_WORKER_COMMAND", None)
        handle = log.open("ab")
        popen = subprocess.Popen(
            args,
            cwd=ROOT,
            env=settings,
            stdin=subprocess.DEVNULL,
            stdout=handle,
            stderr=subprocess.STDOUT,
            start_new_session=True,
        )
        return Process(lane, binary, role, popen, http_port, grpc_port, handle)


@dataclass
class Process:
    lane: Lane
    binary: Binary
    role: str
    popen: subprocess.Popen[bytes]
    port: int
    grpc_port: int
    handle: IO[bytes]

    @property
    def endpoint(self) -> str:
        return f"http://127.0.0.1:{self.port}"

    def alive(self) -> bool:
        return self.popen.poll() is None

    def wait_ready(self, timeout: float = 120) -> float:
        started = time.monotonic()
        while time.monotonic() - started < timeout:
            if not self.alive():
                raise ProcessError(f"orrery {self.role} exited {self.popen.returncode}")
            try:
                status, _ = request(self.port, "/readyz", timeout=3)
                if status == 200:
                    return time.monotonic() - started
                if status == 404:
                    status, _ = request(self.port, "/healthz", timeout=3)
                    if status == 200:
                        return time.monotonic() - started
            except OSError:
                pass
            time.sleep(0.2)
        raise ProcessError(f"orrery {self.role} not ready within {timeout:g} s")

    def stop(self, timeout: float = 60) -> int | None:
        """SIGTERM to this process group (orrery and its supervised worker), then SIGKILL."""
        if self.alive():
            os.killpg(self.popen.pid, signal.SIGTERM)
            try:
                self.popen.wait(timeout)
            except subprocess.TimeoutExpired:
                os.killpg(self.popen.pid, signal.SIGKILL)
                self.popen.wait(30)
        else:
            with contextlib.suppress(ProcessLookupError):
                os.killpg(self.popen.pid, signal.SIGKILL)
        self.handle.close()
        self.lane.release(self.port, self.grpc_port)
        return self.popen.returncode

    def kill(self) -> None:
        if self.alive():
            os.killpg(self.popen.pid, signal.SIGKILL)
            self.popen.wait(30)
        self.handle.close()
        self.lane.release(self.port, self.grpc_port)
