"""Disposable stack ownership; never operate on the developer's compose project."""

import base64
import errno
import json
import os
import secrets
import signal
import socket
import subprocess
import time
import tomllib
from pathlib import Path

import httpx

ROOT = Path(__file__).resolve().parents[5]
STATE = ROOT / "python/oracle/.campaign"
# A worktree's lane: deploy/ports.toml gives orrery-wN its own range, so stacks of two
# worktrees cannot meet.
LANE = int(os.environ.get("ORACLE_LANE", "3"))
PROJECT = f"orrery-w{LANE}"
BASE, LAST = tomllib.loads((ROOT / "deploy/ports.toml").read_text())["lanes"][PROJECT]["ports"]
CLICKHOUSE_PORT, POSTGRES_PORT, HTTP_PORT, GRPC_PORT = (
    BASE + 123,
    BASE + 532,
    BASE + 484,
    BASE + 317,
)
PORTS = (CLICKHOUSE_PORT, BASE + 900, POSTGRES_PORT, BASE + 333, HTTP_PORT, GRPC_PORT)
ENDPOINT = f"http://127.0.0.1:{HTTP_PORT}"
# Supplemental servers on the same stores, each its own process with its own counters,
# so lockstep runs in parallel keep exact per-process metric deltas (C5): HTTP at
# BASE + 500 + i, gRPC at BASE + 600 + i.
EXTRA_LIMIT = 100


def environment(http_port: int = HTTP_PORT, grpc_port: int = GRPC_PORT) -> dict[str, str]:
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
            "ORRERY_CLICKHOUSE_NATIVE_PORT": str(BASE + 900),
            "ORRERY_POSTGRES_PORT": str(POSTGRES_PORT),
            "ORRERY_S3_PORT": str(BASE + 333),
            "ORRERY_CLICKHOUSE_DB": "orrery",
            "ORRERY_CLICKHOUSE_USER": "orrery",
            "ORRERY_CLICKHOUSE_PASSWORD": "orrery-dev",
            "ORRERY_POSTGRES_DB": "orrery",
            "ORRERY_CLICKHOUSE_URL": f"http://127.0.0.1:{CLICKHOUSE_PORT}",
            "ORRERY_DATABASE_URL": f"postgres://orrery:orrery-dev@127.0.0.1:{POSTGRES_PORT}/orrery",
            "ORRERY_LISTEN": f"127.0.0.1:{http_port}",
            "ORRERY_OTLP_GRPC_LISTEN": f"127.0.0.1:{grpc_port}",
            "ORRERY_BLOB_URL": "file://" + str(STATE / "blobs"),
            "ORRERY_AUTH": "local",
            "ORRERY_ROLE": "all",
            "ORRERY_LOG_FORMAT": "json",
            "ORRERY_WRITER_FLUSH_INTERVAL_MS": "25",
            "HOSTNAME": "oracle-campaign",
        }
    )
    return env


def compose(*args: str) -> None:
    command = [
        "docker",
        "compose",
        "--project-name",
        PROJECT,
        "--env-file",
        str(ROOT / "deploy/.env"),
        "-f",
        str(ROOT / "deploy/docker-compose.yml"),
        *args,
    ]
    subprocess.run(command, cwd=ROOT, env=environment(), check=True)


def refuse_occupied(port: int) -> None:
    """Raise OSError for a listener; pass over the TIME-WAIT a last run's server left."""
    # As the server and a Docker publish bind.
    with socket.socket() as probe:
        probe.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        probe.bind(("127.0.0.1", port))
    # BSD stacks let that bind sit beside a wildcard listener, so ask for the listener too.
    with socket.socket() as client:
        client.settimeout(1)
        if client.connect_ex(("127.0.0.1", port)) == 0:
            raise OSError(errno.EADDRINUSE, f"port {port} has a listener")


def start() -> None:
    STATE.mkdir(parents=True, exist_ok=True)
    if (STATE / "server.pid").exists():
        raise RuntimeError("owned server PID exists; stop this stack first")
    for port in PORTS:
        if not BASE <= port <= LAST:
            raise RuntimeError("campaign port outside this lane")
        refuse_occupied(port)
    compose("up", "-d", "--wait")
    try:
        with (STATE / "server.log").open("ab") as log:
            child = subprocess.Popen(
                [str(ROOT / "target/debug/orrery"), "--role", "all"],
                cwd=ROOT,
                env=environment(),
                stdout=log,
                stderr=log,
                start_new_session=True,
            )
        (STATE / "server.pid").write_text(str(child.pid))
        with httpx.Client(trust_env=False) as client:
            for _ in range(120):
                if child.poll() is not None:
                    raise RuntimeError("orrery exited; inspect campaign server log")
                try:
                    if client.get(ENDPOINT + "/readyz").status_code == 200:
                        break
                except httpx.HTTPError:
                    pass
                time.sleep(0.5)
            else:
                raise RuntimeError("orrery readiness deadline exceeded")
        (STATE / "stack.json").write_text(
            json.dumps(
                {
                    "project": PROJECT,
                    "pid": child.pid,
                    "endpoint": ENDPOINT,
                    "ports": PORTS,
                },
                indent=2,
            )
            + "\n"
        )
    except BaseException:
        stop()
        raise


def _wait_ready(endpoint: str, child: subprocess.Popen[bytes]) -> None:
    with httpx.Client(trust_env=False) as client:
        for _ in range(120):
            if child.poll() is not None:
                raise RuntimeError("orrery exited; inspect campaign server log")
            try:
                if client.get(endpoint + "/readyz").status_code == 200:
                    return
            except httpx.HTTPError:
                pass
            time.sleep(0.5)
    raise RuntimeError("orrery readiness deadline exceeded")


def start_extra(count: int) -> list[str]:
    """Start `count` supplemental servers on the stack's stores; returns their endpoints."""
    if not (STATE / "server.pid").exists():
        raise RuntimeError("start the stack first")
    if not 0 < count <= EXTRA_LIMIT or (STATE / "extra.json").exists():
        raise RuntimeError("supplemental servers already run, or count out of range")
    servers: list[dict[str, int | str]] = []
    try:
        for index in range(count):
            http, grpc = BASE + 500 + index, BASE + 600 + index
            for port in (http, grpc):
                if not BASE <= port <= LAST:
                    raise RuntimeError("campaign port outside this lane")
                refuse_occupied(port)
            with (STATE / f"server-{http}.log").open("ab") as log:
                child = subprocess.Popen(
                    [str(ROOT / "target/debug/orrery"), "--role", "all"],
                    cwd=ROOT,
                    env={**environment(http, grpc), "ORRERY_MIGRATE": "false"},
                    stdout=log,
                    stderr=log,
                    start_new_session=True,
                )
            endpoint = f"http://127.0.0.1:{http}"
            servers.append({"pid": child.pid, "endpoint": endpoint})
            (STATE / "extra.json").write_text(json.dumps(servers, indent=2) + "\n")
            _wait_ready(endpoint, child)
    except BaseException:
        stop_extra()
        raise
    return [str(server["endpoint"]) for server in servers]


def _terminate(pid: int) -> None:
    command = subprocess.run(
        ["ps", "-p", str(pid), "-o", "command="],
        capture_output=True,
        text=True,
        check=False,
    ).stdout.strip()
    if not command:
        return
    if not command.startswith(str(ROOT / "target/debug/orrery") + " "):
        raise RuntimeError("PID ownership mismatch; refusing to signal")
    os.kill(pid, signal.SIGTERM)
    for _ in range(60):
        try:
            os.kill(pid, 0)
        except ProcessLookupError:
            return
        time.sleep(0.5)
    os.kill(pid, signal.SIGKILL)


def stop_extra() -> None:
    for name in ("extra.json", "worker.json"):
        path = STATE / name
        if path.exists():
            for server in json.loads(path.read_text()):
                _terminate(int(server["pid"]))
            path.unlink()


WORKER_PORT = BASE + 590


def start_worker_server() -> str:
    """A server that supervises the real eval worker (ADR 0015) and may call the
    lane's fault stub (D10): a master key only it holds, generated here and never
    written, and the loopback host allowlisted for provider calls in local mode.
    Its worker leases every workspace's jobs, so no scripted-worker machine (queue,
    rule) may run beside it."""
    if not (STATE / "server.pid").exists():
        raise RuntimeError("start the stack first")
    if (STATE / "worker.json").exists():
        raise RuntimeError("the worker server already runs")
    http, grpc = WORKER_PORT, BASE + 690
    for port in (http, grpc):
        refuse_occupied(port)
    env = {
        **environment(http, grpc),
        "ORRERY_MIGRATE": "false",
        "ORRERY_MASTER_KEY": base64.b64encode(secrets.token_bytes(32)).decode(),
        "ORRERY_LLM_ALLOWED_HOSTS": "127.0.0.1",
        "ORRERY_WORKER_COMMAND": "exec uv run --directory python --locked --quiet orrery-worker",
        "ORRERY_WORKER_LEASE_SECONDS": "10",
    }
    with (STATE / f"server-{http}.log").open("ab") as log:
        child = subprocess.Popen(
            [str(ROOT / "target/debug/orrery"), "--role", "all"],
            cwd=ROOT,
            env=env,
            stdout=log,
            stderr=log,
            start_new_session=True,
        )
    del env
    endpoint = f"http://127.0.0.1:{http}"
    (STATE / "worker.json").write_text(
        json.dumps([{"pid": child.pid, "endpoint": endpoint}], indent=2) + "\n"
    )
    try:
        _wait_ready(endpoint, child)
    except BaseException:
        stop_extra()
        raise
    return endpoint


def stop() -> None:
    stop_extra()
    pid_file = STATE / "server.pid"
    if pid_file.exists():
        pid = int(pid_file.read_text())
        command = subprocess.run(
            ["ps", "-p", str(pid), "-o", "command="],
            capture_output=True,
            text=True,
            check=False,
        ).stdout.strip()
        if command:
            if not command.startswith(str(ROOT / "target/debug/orrery") + " "):
                raise RuntimeError("PID ownership mismatch; refusing to signal")
            os.kill(pid, signal.SIGTERM)
            for _ in range(60):
                try:
                    os.kill(pid, 0)
                except ProcessLookupError:
                    break
                time.sleep(0.5)
            else:
                os.kill(pid, signal.SIGKILL)
        pid_file.unlink()
    compose("down", "-v", "--remove-orphans")
