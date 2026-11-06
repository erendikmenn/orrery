"""One disposable orrery stack, owned by compose project orrery-w8.

The campaign guard is not used here: it accepts only orrery-campaign-* names on
ports 30000-39999, and this workflow was given orrery-w8 and 49000-49999. The
same two rules are enforced below for those values.
"""

import base64
import json
import os
import signal
import socket
import subprocess
import time
from pathlib import Path

import httpx

from .budget import ROOT, STATE

PROJECT = "orrery-w8"
CLICKHOUSE_PORT = 49123
CLICKHOUSE_NATIVE_PORT = 49900
POSTGRES_PORT = 49432
S3_PORT = 49333
HTTP_PORT = 49484
GRPC_PORT = 49317
BRIDGE_PORT = 49600
PORTS = (
    CLICKHOUSE_PORT,
    CLICKHOUSE_NATIVE_PORT,
    POSTGRES_PORT,
    S3_PORT,
    HTTP_PORT,
    GRPC_PORT,
    BRIDGE_PORT,
)
ENDPOINT = f"http://127.0.0.1:{HTTP_PORT}"
DIRECTORY = STATE / "stack"
BLOBS = DIRECTORY / "blobs"
PROBE_USER = "reality_probe"


def check_port(port: int) -> None:
    if not 49000 <= port <= 49999:
        raise RuntimeError(f"port {port} is outside 49000-49999")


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


def start(binary: Path = ROOT / "target/debug/orrery") -> None:
    DIRECTORY.mkdir(parents=True, exist_ok=True)
    BLOBS.mkdir(exist_ok=True)
    pid_file = DIRECTORY / "server.pid"
    if pid_file.exists():
        raise RuntimeError("a server PID is recorded: stop this stack first")
    for port in PORTS:
        check_port(port)
        with socket.socket() as listener:
            # The previous stack's sockets may still be in TIME_WAIT.
            listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            listener.bind(("127.0.0.1", port))
    compose("up", "-d", "--wait", "clickhouse", "postgres")
    try:
        with (DIRECTORY / "server.log").open("ab") as log:
            child = subprocess.Popen(
                [str(binary), "--role", "all"],
                cwd=ROOT,
                env=server_environment(),
                stdout=log,
                stderr=log,
                start_new_session=True,
            )
        pid_file.write_text(str(child.pid))
        with httpx.Client(trust_env=False) as client:
            for _ in range(240):
                if child.poll() is not None:
                    raise RuntimeError("orrery exited; read target/real-llm/stack/server.log")
                try:
                    if client.get(ENDPOINT + "/readyz").status_code == 200:
                        break
                except httpx.HTTPError:
                    pass
                time.sleep(0.25)
            else:
                raise RuntimeError("orrery readiness deadline exceeded")
        _probe_user()
        (DIRECTORY / "stack.json").write_text(
            json.dumps({"project": PROJECT, "pid": child.pid, "endpoint": ENDPOINT}) + "\n"
        )
    except BaseException:
        stop()
        raise


def stop() -> None:
    pid_file = DIRECTORY / "server.pid"
    if pid_file.exists():
        pid = int(pid_file.read_text())
        command = subprocess.run(
            ["ps", "-p", str(pid), "-o", "command="], capture_output=True, text=True, check=False
        ).stdout.strip()
        if command:
            if "/target/debug/orrery " not in command + " ":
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
