"""One disposable orrery stack, owned by compose project orrery-w8.

The campaign guard is not used here: it accepts only orrery-campaign-* names, and
this workflow owns the orrery-w8 lane of deploy/ports.toml. The same two rules
are enforced below for that lane.
"""

import base64
import errno
import json
import os
import shutil
import signal
import socket
import subprocess
import time
import tomllib
from collections.abc import Iterator
from contextlib import contextmanager
from pathlib import Path
from typing import Any

import httpx

from .budget import ROOT, STATE

PROJECT = "orrery-w8"
# This workflow's lane in the one port table; every port below is an offset into it.
FIRST_PORT, LAST_PORT = tomllib.loads((ROOT / "deploy/ports.toml").read_text())["lanes"][PROJECT][
    "ports"
]
CLICKHOUSE_PORT = FIRST_PORT + 123
CLICKHOUSE_NATIVE_PORT = FIRST_PORT + 900
POSTGRES_PORT = FIRST_PORT + 432
S3_PORT = FIRST_PORT + 333
HTTP_PORT = FIRST_PORT + 484
GRPC_PORT = FIRST_PORT + 317
BRIDGE_PORT = FIRST_PORT + 600
REPLAY_HTTP_PORT = FIRST_PORT + 485
REPLAY_GRPC_PORT = FIRST_PORT + 318
PORTS = (
    CLICKHOUSE_PORT,
    CLICKHOUSE_NATIVE_PORT,
    POSTGRES_PORT,
    S3_PORT,
    HTTP_PORT,
    GRPC_PORT,
    BRIDGE_PORT,
    REPLAY_HTTP_PORT,
    REPLAY_GRPC_PORT,
)
ENDPOINT = f"http://127.0.0.1:{HTTP_PORT}"
REPLAY_ENDPOINT = f"http://127.0.0.1:{REPLAY_HTTP_PORT}"
REPLAY_DATABASE = "orrery_replayed"
# A corpus run keeps the times it was recorded at, so a stack that replays one accepts them.
CORPUS_AGE_DAYS = "36500"
# A campaign reads every run a few times over, and the release server is what makes that fit.
BINARY = ROOT / (
    "target/release/orrery" if os.environ.get("ORRERY_REALITY_RELEASE") else "target/debug/orrery"
)
DIRECTORY = STATE / "stack"
BLOBS = DIRECTORY / "blobs"
PROBE_USER = "reality_probe"
# The range lies below Linux's source ports, so no client takes one of ours.
# What is left to wait for is a stack of ours that is still going away.
BIND_WAIT_S = 90.0


def check_port(port: int) -> None:
    if not FIRST_PORT <= port <= LAST_PORT:
        raise RuntimeError(f"port {port} is outside {FIRST_PORT}-{LAST_PORT}")


def wait_free(port: int, deadline_s: float = BIND_WAIT_S) -> None:
    """Return once a listener can have this port, or name the port that stayed taken."""
    check_port(port)
    end = time.monotonic() + deadline_s
    while True:
        with socket.socket() as listener:
            listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            try:
                listener.bind(("127.0.0.1", port))
                return
            except OSError as error:
                if error.errno != errno.EADDRINUSE:
                    raise
        if time.monotonic() >= end:
            raise RuntimeError(f"port {port} stayed in use for {deadline_s:.0f} s")
        time.sleep(min(1.0, deadline_s))


def environment() -> dict[str, str]:
    """Fake local-dev credentials only; nothing inherited can point at another stack."""
    env = {
        key: value
        for key, value in os.environ.items()
        if not key.startswith(("ORRERY_", "AWS_", "COMPOSE_"))
        and not any(word in key for word in ("API_KEY", "TOKEN", "SECRET", "PASSWORD"))
    }
    env.update(
        {
            "COMPOSE_PROJECT_NAME": PROJECT,
            "ORRERY_CLICKHOUSE_HTTP_PORT": str(CLICKHOUSE_PORT),
            "ORRERY_CLICKHOUSE_NATIVE_PORT": str(CLICKHOUSE_NATIVE_PORT),
            "ORRERY_POSTGRES_PORT": str(POSTGRES_PORT),
            "ORRERY_S3_PORT": str(S3_PORT),
            "ORRERY_CLICKHOUSE_DB": "orrery",
            "ORRERY_CLICKHOUSE_USER": "orrery",
            "ORRERY_CLICKHOUSE_PASSWORD": "orrery-dev",
            "ORRERY_POSTGRES_DB": "orrery",
            "ORRERY_CLICKHOUSE_URL": f"http://127.0.0.1:{CLICKHOUSE_PORT}",
            "ORRERY_DATABASE_URL": f"postgres://orrery:orrery-dev@127.0.0.1:{POSTGRES_PORT}/orrery",
            "ORRERY_LISTEN": f"127.0.0.1:{HTTP_PORT}",
            "ORRERY_OTLP_GRPC_LISTEN": f"127.0.0.1:{GRPC_PORT}",
            "ORRERY_BLOB_URL": "file://" + str(BLOBS),
            "ORRERY_AUTH": "local",
            "ORRERY_ROLE": "all",
            "ORRERY_LOG_FORMAT": "json",
            "ORRERY_WRITER_FLUSH_INTERVAL_MS": "25",
            "HOSTNAME": "reality",
        }
    )
    return env


def server_environment() -> dict[str, str]:
    """What only this test stack's server gets: a run's own key and the loopback bridge.

    The master key lives and dies with the process, like the stack's volumes. Allowing
    127.0.0.1 is what lets the LLM proxy reach the bridge, so it stays out of every
    other environment.
    """
    return {
        **environment(),
        "ORRERY_MASTER_KEY": base64.b64encode(os.urandom(32)).decode(),
        "ORRERY_LLM_ALLOWED_HOSTS": "127.0.0.1",
        "ORRERY_WORKER_COMMAND": "exec uv run --directory python --locked --quiet orrery-worker",
    }


def replay(workspaces: list[str], binary: Path = BINARY) -> dict[str, Any]:
    """`orrery replay`: rebuild these workspaces from the archive into a second database."""
    command = [str(binary), "replay", "--clickhouse-database", REPLAY_DATABASE]
    for workspace in workspaces:
        command += ["--workspace", workspace]
    done = subprocess.run(
        command, cwd=ROOT, env=server_environment(), capture_output=True, text=True, check=False
    )
    if done.returncode != 0:
        raise RuntimeError(f"orrery replay failed: {done.stderr[-2000:]}")
    summary = json.loads(done.stdout)
    if not isinstance(summary, dict):
        raise ValueError("orrery replay printed no summary")
    return summary


@contextmanager
def replayed_reader(binary: Path = BINARY) -> Iterator[str]:
    """A second server over the replayed database, for the length of a check.

    It runs no worker, and the first server keeps the rule scheduler's lead. Only `all`
    serves both read APIs: the `api` role answers LangSmith routes with 501.
    """
    wait_free(REPLAY_HTTP_PORT)
    wait_free(REPLAY_GRPC_PORT)
    env = {
        **{k: v for k, v in server_environment().items() if k != "ORRERY_WORKER_COMMAND"},
        "ORRERY_CLICKHOUSE_DATABASE": REPLAY_DATABASE,
        "ORRERY_LISTEN": f"127.0.0.1:{REPLAY_HTTP_PORT}",
        "ORRERY_OTLP_GRPC_LISTEN": f"127.0.0.1:{REPLAY_GRPC_PORT}",
    }
    with (DIRECTORY / "replay-server.log").open("ab") as log:
        child = subprocess.Popen(
            [str(binary), "--role", "all"], cwd=ROOT, env=env, stdout=log, stderr=log
        )
    try:
        _wait_ready(child, REPLAY_ENDPOINT)
        yield REPLAY_ENDPOINT
    finally:
        child.terminate()
        child.wait(timeout=30)


def _wait_ready(child: subprocess.Popen[bytes], endpoint: str) -> None:
    with httpx.Client(trust_env=False) as client:
        for _ in range(240):
            if child.poll() is not None:
                raise RuntimeError("orrery exited; read target/real-llm/stack/server.log")
            try:
                if client.get(endpoint + "/readyz").status_code == 200:
                    return
            except httpx.HTTPError:
                pass
            time.sleep(0.25)
    raise RuntimeError("orrery readiness deadline exceeded")


def compose(*args: str) -> None:
    command = [
        "docker",
        "compose",
        "--project-name",
        PROJECT,
        "--env-file",
        "/dev/null",
        "-f",
        str(ROOT / "deploy/docker-compose.yml"),
        *args,
    ]
    subprocess.run(command, cwd=ROOT, env=environment(), check=True)


def _probe_user() -> None:
    """A read-only ClickHouse user, so a comparison cannot change what it reads."""
    with httpx.Client(
        base_url=f"http://127.0.0.1:{CLICKHOUSE_PORT}",
        trust_env=False,
        auth=("orrery", "orrery-dev"),
    ) as client:
        for query in (
            f"CREATE USER IF NOT EXISTS {PROBE_USER} IDENTIFIED WITH no_password",
            f"GRANT SELECT ON orrery.* TO {PROBE_USER}",
        ):
            client.post("/", content=query).raise_for_status()


def start(binary: Path = BINARY, extra: dict[str, str] | None = None) -> None:
    DIRECTORY.mkdir(parents=True, exist_ok=True)
    BLOBS.mkdir(exist_ok=True)
    pid_file = DIRECTORY / "server.pid"
    if pid_file.exists():
        raise RuntimeError("a server PID is recorded: stop this stack first")
    for port in PORTS:
        wait_free(port)
    compose("up", "-d", "--wait", "clickhouse", "postgres")
    try:
        with (DIRECTORY / "server.log").open("ab") as log:
            child = subprocess.Popen(
                [str(binary), "--role", "all"],
                cwd=ROOT,
                env={**server_environment(), **(extra or {})},
                stdout=log,
                stderr=log,
                start_new_session=True,
            )
        pid_file.write_text(str(child.pid))
        _wait_ready(child, ENDPOINT)
        _probe_user()
        (DIRECTORY / "stack.json").write_text(
            json.dumps({"project": PROJECT, "pid": child.pid, "endpoint": ENDPOINT}) + "\n"
        )
    except BaseException:
        stop()
        raise


def running() -> bool:
    """Whether the recorded server answers: a machine that was replaced leaves only its PID."""
    if not (DIRECTORY / "server.pid").exists():
        return False
    try:
        with httpx.Client(trust_env=False, timeout=5) as client:
            return client.get(ENDPOINT + "/readyz").status_code == 200
    except httpx.HTTPError:
        return False


def resume(extra: dict[str, str] | None = None) -> None:
    """The stack that is up, or a new server on the volumes and archive the last one left."""
    if running():
        return
    (DIRECTORY / "server.pid").unlink(missing_ok=True)
    start(extra=extra)


def fresh(extra: dict[str, str] | None = None) -> None:
    """A new stack with nothing from the last one: no volumes and no archive."""
    stop()
    shutil.rmtree(BLOBS, ignore_errors=True)
    start(extra=extra)


def stop() -> None:
    pid_file = DIRECTORY / "server.pid"
    if pid_file.exists():
        pid = int(pid_file.read_text())
        command = subprocess.run(
            ["ps", "-p", str(pid), "-o", "command="], capture_output=True, text=True, check=False
        ).stdout.strip()
        if command:
            if f"/{BINARY.parent.name}/orrery " not in command + " ":
                raise RuntimeError("recorded PID is not this stack's server; refusing to signal")
            os.kill(pid, signal.SIGTERM)
            for _ in range(60):
                try:
                    os.kill(pid, 0)
                except ProcessLookupError:
                    break
                time.sleep(0.25)
            else:
                os.kill(pid, signal.SIGKILL)
        pid_file.unlink()
    compose("down", "-v", "--remove-orphans")
