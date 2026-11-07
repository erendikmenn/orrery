"""Disposable stack ownership; never operate on the developer's compose project."""

import errno
import json
import os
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


def environment() -> dict[str, str]:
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
            "ORRERY_LISTEN": f"127.0.0.1:{HTTP_PORT}",
            "ORRERY_OTLP_GRPC_LISTEN": f"127.0.0.1:{GRPC_PORT}",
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


def stop() -> None:
    pid_file = STATE / "server.pid"
    if pid_file.exists():
        pid = int(pid_file.read_text())
        command = subprocess.run(
            ["ps", "-p", str(pid), "-o", "command="], capture_output=True, text=True, check=False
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
