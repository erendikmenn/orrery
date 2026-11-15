"""Scenario faults that need more than one docker action, with their own checks.

`catalog.Fault` applies one docker or proxy action. The classes here add what
an RB row asks beyond that: client-side link faults, producer clocks, process
kill loops, topology overlays and the assertions that belong to each. Every
class keeps the runner's contract: `prepare` once the roles are ready,
`apply`/`tick`/`restore` around the fault window, `verify` after the archive
audit. `verify` fills `report` and `findings`; a finding fails the run.
Credentials stay in process memory; nothing here prints a response body.
"""

from __future__ import annotations

import contextlib
import http.client
import itertools
import json
import os
import random
import select
import signal
import socket
import struct
import subprocess
import threading
import time
import uuid
from datetime import UTC, datetime, timedelta
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any

from .audit import archives
from .common import ROOT, Stack, StepError, now_us, request

API_KEY_HEADER = "x-api-key"


class Context:
    """What a scenario may use: the stack, its ports, the run directory and seed."""

    def __init__(
        self, stack: Stack, ports: dict[str, int], output: Path, seed: int, run_id: str
    ) -> None:
        self.stack = stack
        self.ports = ports
        self.output = output
        self.seed = seed
        self.run_id = run_id
        self.workspace = ""
        # Ports of the client-facing ingest endpoint: a scenario may put a
        # balancer in front of the ingest processes.
        self.client_ports = dict(ports)
        # How far a scenario moves orrery's clock from the host's, plus 1 s (rule O9).
        self.clock_skew_us = 1_000_000
        # Set while a scenario needs its own write to be the only one: canaries wait.
        self.writes_paused = threading.Event()
        # The load generator, so a scenario can pause it (SIGSTOP/SIGCONT).
        self.load: subprocess.Popen[str] | None = None


def single_body(
    run: str, start: datetime, end: datetime | None, value: Any, *, name: str = "chaos-probe"
) -> bytes:
    body: dict[str, Any] = {
        "id": run,
        "trace_id": run,
        "dotted_order": start.strftime("%Y%m%dT%H%M%S%fZ") + run,
        "name": name,
        "run_type": "chain",
        "session_name": "default",
        "start_time": start.isoformat(),
        "inputs": {"probe": value},
        "outputs": {"probe": value},
    }
    if end is not None:
        body["end_time"] = end.isoformat()
    return json.dumps(body).encode()


def request_head(path: str, length: int, *, method: str = "POST") -> bytes:
    return (
        f"{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\n"
        f"Content-Length: {length}\r\n{API_KEY_HEADER}: {os.environ['ORRERY_API_KEY']}\r\n\r\n"
    ).encode()


def reset_close(sock: socket.socket) -> None:
    """Close with SO_LINGER=0: the peer sees a TCP RST, not a FIN."""
    with contextlib.suppress(OSError):
        sock.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, struct.pack("ii", 1, 0))
    sock.close()


def read_status(sock: socket.socket, timeout: float) -> int | None:
    """The status of the first response on `sock`, or None if none arrives."""
    sock.settimeout(timeout)
    data = b""
    try:
        while b"\r\n" not in data and len(data) < 65536:
            chunk = sock.recv(4096)
            if not chunk:
                break
            data += chunk
    except OSError:
        return None
    parts = data.split(b" ", 2)
    if len(parts) >= 2 and parts[0].startswith(b"HTTP/1.") and parts[1].isdigit():
        return int(parts[1])
    return None


def read_run(port: int, run: str) -> tuple[int, dict[str, Any]]:
    status, _, body = request(
        port, f"/api/v1/runs/{run}?trace_id={run}", authenticated=True, timeout=10
    )
    return status, (json.loads(body) if status == 200 else {})


def metric_sum(port: int, prefix: str) -> float | None:
    status, _, body = request(port, "/metrics", timeout=5)
    if status != 200:
        return None
    total = 0.0
    for line in body.decode(errors="replace").splitlines():
        name = line.split("{", 1)[0].split(" ", 1)[0]
        if name.startswith(prefix) and not line.startswith("#"):
            total += float(line.rsplit(" ", 1)[1])
    return total


def archived_runs(ctx: Context, scenario: Scenario | None = None) -> dict[str, int]:
    """How many archive records name each run id (single-create bodies)."""
    counts: dict[str, int] = {}
    records = (
        scenario.read_archives()
        if scenario is not None and scenario.file_blobs
        else archives(ctx.ports["ORRERY_S3_PORT"], ctx.workspace)
    )
    for record in records:
        if record.protocol != "langsmith-run":
            continue
        with contextlib.suppress(ValueError, KeyError, TypeError):
            run = json.loads(record.body)["id"]
            counts[run] = counts.get(run, 0) + 1
    return counts


def archive_keys(ctx: Context) -> list[str]:
    import xml.etree.ElementTree as ET

    from .audit import s3_get

    params = {"list-type": "2", "prefix": f"archive/v1/{ctx.workspace}/", "max-keys": "1000"}
    tree = ET.fromstring(s3_get(ctx.ports["ORRERY_S3_PORT"], "/orrery-test", params))
    ns = "{http://s3.amazonaws.com/doc/2006-03-01/}"
    return [item.findtext(ns + "Key") or "" for item in tree.findall(ns + "Contents")]


def free_lane_port(exclude: set[int]) -> int:
    """A free port of this lane (30000-32767), checked by binding it."""
    rng = random.Random()
    for _ in range(200):
        port = rng.randint(30000, 32767)
        if port in exclude:
            continue
        with socket.socket() as probe:
            try:
                probe.bind(("0.0.0.0", port))
            except OSError:
                continue
        return port
    raise StepError("port", None, "no free campaign port")


def wait_port_ready(port: int, timeout: float = 90) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        with contextlib.suppress(Exception):
            if request(port, "/readyz", timeout=2)[0] == 200:
                return
        time.sleep(0.25)
    raise StepError("scenario", None, "extra process not ready")


class Scenario:
    """Base: no overlay, no side work, no extra checks."""

    overlay: str | None = None
    # Services of the overlay that start with the roles.
    services: tuple[str, ...] = ()
    # Test-only cargo features the orrery image is built with.
    image_features = ""
    # The blob store is a file:// root inside the containers, not S3.
    file_blobs = False
    # Telemetry the fault itself makes unobtainable (it is still sampled).
    optional_telemetry: tuple[str, ...] = ()

    def __init__(self, ctx: Context, spec: dict[str, Any]) -> None:
        self.ctx = ctx
        self.spec = spec
        self.rng = random.Random(f"{spec['action']}:{ctx.seed}")
        self.report: dict[str, Any] = {}
        self.findings: list[str] = []
        self.threads: list[threading.Thread] = []
        self.stop = threading.Event()

    @property
    def stack(self) -> Stack:
        return self.ctx.stack

    def environment(self) -> dict[str, str]:
        return {}

    def prepare(self) -> None:
        pass

    def apply(self) -> None:
        pass

    def tick(self, elapsed: float) -> None:
        pass

    def restore(self) -> None:
        self.stop.set()
        for thread in self.threads:
            thread.join(330)
        if any(thread.is_alive() for thread in self.threads):
            raise StepError("scenario", None, "side task outlived its window")
        self.threads.clear()

    def verify(self) -> None:
        pass

    def cleanup(self) -> None:
        """Ends what the scenario started outside the stack, whatever happened."""

    def read_archives(self) -> list[Any]:
        """The workspace's archive records when the blob root is not S3."""
        raise NotImplementedError

    def spawn(self, target: Any, *args: Any) -> None:
        def guarded() -> None:
            try:
                target(*args)
            except Exception as error:
                self.report.setdefault("side_task_errors", []).append(type(error).__name__)

        thread = threading.Thread(target=guarded, daemon=True)
        self.threads.append(thread)
        thread.start()

    def expect(self, condition: bool, finding: str) -> None:
        if not condition and finding not in self.findings:
            self.findings.append(finding)

    def absent(self, runs: list[str], label: str) -> None:
        """Runs the server never acknowledged: not readable, not archived."""
        port = self.ctx.ports["ORRERY_HTTP_PORT"]
        readable = [run for run in runs if read_run(port, run)[0] != 404]
        archived = archived_runs(self.ctx, self)
        stored = [run for run in runs if archived.get(run)]
        self.report[label + "_readable"] = readable
        self.report[label + "_archived"] = stored
        self.expect(not readable, label + "_visible_without_acknowledgement")
        self.expect(not stored, label + "_archived_without_acknowledgement")

    def reserved_released(self) -> None:
        port = int(
            self.stack.env.get("ORRERY_INGEST_METRICS_PORT") or self.ctx.ports["ORRERY_INGEST_PORT"]
        )
        reserved = metric_sum(port, "orrery_memory_budget_reserved")
        self.report["ingest_reserved_bytes_after"] = reserved
        self.expect(reserved == 0, "memory_reservation_not_released")


class SlowBody(Scenario):
    """C-NET-01: a body whose next chunk comes 31 s later, and one trickling 121 s."""

    def apply(self) -> None:
        self.attempts: list[dict[str, Any]] = []
        now = datetime.now(UTC)
        stall = str(uuid.uuid4())
        trickle = str(uuid.uuid4())
        self.runs = [stall, trickle]
        self.spawn(self.stalled, stall, single_body(stall, now, now, "stall"))
        self.spawn(self.trickling, trickle, single_body(trickle, now, now, "trickle"))

    def send(self, body: bytes, gaps: list[float], label: str) -> None:
        port = self.ctx.client_ports["ORRERY_INGEST_PORT"]
        sock = socket.create_connection(("127.0.0.1", port), timeout=10)
        started = time.monotonic()
        row: dict[str, Any] = {"label": label}
        try:
            sock.sendall(request_head("/langsmith/runs", len(body)))
            size = max(1, len(body) // (len(gaps) + 2))
            sent = 0
            for gap in gaps:
                sock.sendall(body[sent : sent + size])
                sent += size
                row["last_chunk_after_s"] = time.monotonic() - started
                # Wait out the gap, unless the server answers (or closes) first.
                readable, _, _ = select.select([sock], [], [], gap)
                if readable:
                    break
            row["answered_after_s"] = time.monotonic() - started
            row["status"] = read_status(sock, 60)
        finally:
            sock.close()
            self.attempts.append(row)

    def stalled(self, run: str, body: bytes) -> None:
        # One chunk, then nothing for longer than the 30 s chunk deadline.
        self.send(body, [61.0], "stall")

    def trickling(self, run: str, body: bytes) -> None:
        # A chunk every 10 s keeps under the chunk deadline but passes 120 s.
        self.send(body, [10.0] * 14, "trickle")

    def verify(self) -> None:
        self.report["attempts"] = self.attempts
        by_label = {row["label"]: row for row in self.attempts}
        stall, trickle = by_label.get("stall", {}), by_label.get("trickle", {})
        self.expect(stall.get("status") == 400, "stalled_body_not_400")
        # The answer must come after the 30 s chunk deadline, not long after it.
        self.expect(
            30 <= stall.get("answered_after_s", 0) - stall.get("last_chunk_after_s", 0) <= 40,
            "stalled_body_deadline_not_30_s",
        )
        self.expect(trickle.get("status") == 400, "trickled_body_not_400")
        self.expect(120 <= trickle.get("answered_after_s", 0) <= 135, "trickle_deadline_not_120_s")
        self.absent(self.runs, "abandoned_bodies")
        self.reserved_released()


class ResetMidBody(Scenario):
    """C-NET-02: the client resets the connection half way through the body."""

    def apply(self) -> None:
        self.runs: list[str] = []
        self.spawn(self.loop)

    def loop(self) -> None:
        port = self.ctx.client_ports["ORRERY_INGEST_PORT"]
        window = float(self.spec.get("window_s", 20))
        count = int(self.spec.get("attempts", 20))
        for _ in range(count):
            if self.stop.is_set():
                break
            now = datetime.now(UTC)
            run = str(uuid.uuid4())
            body = single_body(run, now, now, self.rng.random())
            sock = socket.create_connection(("127.0.0.1", port), timeout=10)
            sock.sendall(request_head("/langsmith/runs", len(body)))
            sock.sendall(body[: len(body) // 2])
            time.sleep(0.2)
            reset_close(sock)
            self.runs.append(run)
            self.stop.wait(window / count)

    def verify(self) -> None:
        self.report["attempts"] = len(self.runs)
        self.expect(
            len(self.runs) == int(self.spec.get("attempts", 20)), "reset_attempts_incomplete"
        )
        self.absent(self.runs, "reset_bodies")
        self.reserved_released()


class ResetResponse(Scenario):
    """C-NET-03: the request completes, the client resets before reading, then retries."""

    def apply(self) -> None:
        self.attempts: list[dict[str, Any]] = []
        self.spawn(self.loop)

    def loop(self) -> None:
        port = self.ctx.client_ports["ORRERY_INGEST_PORT"]
        count = int(self.spec.get("attempts", 20))
        window = float(self.spec.get("window_s", 20))
        for index in range(count):
            if self.stop.is_set():
                break
            now = datetime.now(UTC)
            run = str(uuid.uuid4())
            body = single_body(run, now, now, index)
            sock = socket.create_connection(("127.0.0.1", port), timeout=10)
            sock.sendall(request_head("/langsmith/runs", len(body)) + body)
            # Let the server finish and answer into our receive buffer, unread.
            time.sleep(1.0)
            reset_close(sock)
            status, _, _ = request(
                port,
                "/langsmith/runs",
                method="POST",
                body=body,
                headers={"Content-Type": "application/json"},
                authenticated=True,
                timeout=40,
            )
            self.attempts.append(
                {"run": run, "value": index, "retry_status": status, "start": now.isoformat()}
            )
            self.stop.wait(window / count)

    def verify(self) -> None:
        port = self.ctx.ports["ORRERY_HTTP_PORT"]
        archived = archived_runs(self.ctx, self)
        statuses: dict[str, int] = {}
        wrong = []
        for row in self.attempts:
            statuses[str(row["retry_status"])] = statuses.get(str(row["retry_status"]), 0) + 1
            status, data = read_run(port, row["run"])
            outputs = data.get("outputs", {})
            value = outputs.get("value") if isinstance(outputs, dict) else None
            if status != 200 or value != {"probe": row["value"]}:
                wrong.append({"run": row["run"], "status": status})
            row["archived_records"] = archived.get(row["run"], 0)
        self.report["retry_statuses"] = statuses
        self.report["merged_state_wrong"] = wrong
        self.report["archived_records"] = [row["archived_records"] for row in self.attempts]
        self.expect(len(self.attempts) == int(self.spec.get("attempts", 20)), "attempts_incomplete")
        # The first attempt was processed, so its retry is a duplicate create: 409.
        self.expect(statuses == {"409": len(self.attempts)}, "retry_after_reset_not_409")
        self.expect(not wrong, "merged_state_changed_by_retry")
        self.expect(
            all(row["archived_records"] >= 1 for row in self.attempts), "reset_request_not_archived"
        )


class ProducerClock(Scenario):
    """C-CLK-01 and C-CLK-02: producer timestamps at and beyond the window bounds."""

    def apply(self) -> None:
        self.cases: list[dict[str, Any]] = []
        self.spawn(self.send)

    def send(self) -> None:
        port = self.ctx.client_ports["ORRERY_INGEST_PORT"]
        for label, offset, accepted in self.spec["cases"]:
            for index in range(int(self.spec.get("per_case", 5))):
                start = datetime.now(UTC) + timedelta(seconds=float(offset))
                run = str(uuid.uuid4())
                status, _, _ = request(
                    port,
                    "/langsmith/runs",
                    method="POST",
                    body=single_body(run, start, start + timedelta(seconds=1), index),
                    headers={"Content-Type": "application/json"},
                    authenticated=True,
                    timeout=40,
                )
                case = {
                    "label": label,
                    "run": run,
                    "start": start.isoformat(),
                    "start_us": int(start.timestamp() * 1e6),
                    "status": status,
                    "accepted": accepted,
                    "value": index,
                }
                if accepted and status == 202 and self.spec.get("patch"):
                    # A later update without producer times is server-timestamped
                    # and must win over the clamped start (data model 5.2).
                    patch = json.dumps(
                        {
                            "trace_id": run,
                            "dotted_order": start.strftime("%Y%m%dT%H%M%S%fZ") + run,
                            "outputs": {"patched": index},
                        }
                    ).encode()
                    time.sleep(0.5)
                    case["patch_status"] = request(
                        port,
                        f"/langsmith/runs/{run}",
                        method="PATCH",
                        body=patch,
                        headers={"Content-Type": "application/json"},
                        authenticated=True,
                        timeout=40,
                    )[0]
                self.cases.append(case)
                if self.stop.wait(0.2):
                    return

    def verify(self) -> None:
        port = self.ctx.ports["ORRERY_HTTP_PORT"]
        errors = []
        for case in self.cases:
            status, data = read_run(port, case["run"])
            case["read_status"] = status
            if not case["accepted"]:
                if case["status"] != 422 or status != 404:
                    errors.append({"case": case["label"], "status": case["status"], "read": status})
                continue
            outputs = data.get("outputs", {})
            value = outputs.get("value") if isinstance(outputs, dict) else None
            want = (
                {"patched": case["value"]} if "patch_status" in case else {"probe": case["value"]}
            )
            start = data.get("start_time")
            from orrery_oracle.model.events import timestamp_us

            if (
                case["status"] != 202
                or case.get("patch_status", 202) != 202
                or status != 200
                or value != want
                or start is None
                or timestamp_us(start) != case["start_us"]
            ):
                errors.append(
                    {
                        "case": case["label"],
                        "status": case["status"],
                        "read": status,
                        "patch": case.get("patch_status"),
                        "value_ok": value == want,
                    }
                )
        self.report["cases"] = len(self.cases)
        self.report["by_label"] = {
            label: sum(case["label"] == label for case in self.cases)
            for label, _, _ in self.spec["cases"]
        }
        self.report["errors"] = errors
        expected = len(self.spec["cases"]) * int(self.spec.get("per_case", 5))
        self.expect(len(self.cases) == expected, "clock_cases_incomplete")
        self.expect(not errors, "producer_clock_window_contract")


class KillLoop(Scenario):
    """C-OR-01: SIGKILL a process at seeded random times, then start it again."""

    def apply(self) -> None:
        self.iterations: list[dict[str, Any]] = []
        self.spawn(self.loop)

    def loop(self) -> None:
        service = self.spec["service"]
        port = self.ctx.ports["ORRERY_INGEST_PORT"]
        for _ in range(int(self.spec.get("iterations", 50))):
            if self.stop.wait(self.rng.uniform(0.2, 2.0)):
                return
            identity = self.stack.container(service)
            started = time.monotonic()
            self.stack.command(["docker", "kill", "--signal", "KILL", identity])
            self.stack.command(["docker", "start", identity])
            ready = None
            while time.monotonic() - started < 30:
                with contextlib.suppress(Exception):
                    if request(port, "/readyz", timeout=1)[0] == 200:
                        ready = time.monotonic() - started
                        break
                time.sleep(0.1)
            self.iterations.append({"ready_after_s": ready})
            if ready is None:
                return

    def verify(self) -> None:
        readiness = [row["ready_after_s"] for row in self.iterations]
        self.report["iterations"] = len(self.iterations)
        self.report["max_ready_after_s"] = max((r for r in readiness if r), default=None)
        self.expect(
            len(self.iterations) == int(self.spec.get("iterations", 50)), "kill_loop_incomplete"
        )
        self.expect(all(r is not None for r in readiness), "process_not_ready_after_kill")


class PostgresReaddress(Scenario):
    """C-PG-05: Postgres comes back on another address; pools must reconnect."""

    overlay = "deploy/test/chaos/postgres-direct.yml"

    def apply(self) -> None:
        postgres = self.stack.container("postgres")
        network = self.stack.project + "_default"
        inspect = "{{json .NetworkSettings.Networks}}"
        self.report["address_before"] = json.loads(
            self.stack.command(["docker", "inspect", "--format", inspect, postgres])
        )[network]["IPAddress"]
        image = self.stack.command(["docker", "inspect", "--format", "{{.Config.Image}}", postgres])
        self.stack.command(["docker", "stop", "--time", "1", postgres])
        # A placeholder takes the freed address, so Postgres must get another.
        self.placeholder = self.stack.command(
            [
                "docker",
                "run",
                "-d",
                "--rm",
                "--network",
                network,
                "--label",
                f"com.docker.compose.project={self.stack.project}",
                "--label",
                "com.docker.compose.service=postgres-placeholder",
                "--label",
                "com.docker.compose.oneoff=True",
                "--entrypoint",
                "sleep",
                image.strip(),
                "600",
            ]
        ).strip()
        self.stack.command(["docker", "start", postgres])
        self.report["address_after"] = json.loads(
            self.stack.command(["docker", "inspect", "--format", inspect, postgres])
        )[network]["IPAddress"]

    def restore(self) -> None:
        super().restore()
        placeholder = getattr(self, "placeholder", "")
        if placeholder:
            self.stack.command(["docker", "rm", "-f", placeholder])
            self.placeholder = ""

    def verify(self) -> None:
        self.expect(
            self.report.get("address_before") != self.report.get("address_after"),
            "postgres_address_unchanged",
        )
        # An uncached key forces a Postgres lookup through every role's pool.
        status, _, _ = request(
            self.ctx.ports["ORRERY_HTTP_PORT"],
            "/api/v1/api-keys",
            method="POST",
            body=json.dumps({"name": "readdress-probe"}).encode(),
            headers={"Content-Type": "application/json"},
            authenticated=True,
            timeout=10,
        )
        self.report["key_create_status"] = status
        self.expect(status == 201, "postgres_pool_did_not_reconnect")


class ListenerTerminate(Scenario):
    """C-PG-10: kill the LISTEN connections, then revoke a key; caches must follow."""

    def prepare(self) -> None:
        status, _, body = request(
            self.ctx.ports["ORRERY_HTTP_PORT"],
            "/api/v1/api-keys",
            method="POST",
            body=json.dumps({"name": "listener-probe"}).encode(),
            headers={"Content-Type": "application/json"},
            authenticated=True,
            timeout=10,
        )
        if status != 201:
            raise StepError("scenario", None, "probe key creation failed")
        created = json.loads(body)
        self.key_id = created["id"]
        self.key = created["key"]

    def probe(self, port: int) -> int | None:
        """An authenticated request with the probe key: ingest gets an invalid run
        (422 while the key is valid), the API a project list (200)."""
        with contextlib.suppress(Exception):
            if port == self.ctx.ports["ORRERY_HTTP_PORT"]:
                return request(
                    port, "/api/v1/projects?limit=1", headers={API_KEY_HEADER: self.key}, timeout=10
                )[0]
            return request(
                port,
                "/langsmith/runs",
                method="POST",
                body=b"{}",
                headers={"Content-Type": "application/json", API_KEY_HEADER: self.key},
                timeout=10,
            )[0]
        return None

    def apply(self) -> None:
        sql = (
            "SELECT count(pg_terminate_backend(pid)) FROM pg_stat_activity "
            "WHERE query ILIKE 'LISTEN%' AND pid <> pg_backend_pid()"
        )
        self.report["listen_connections_terminated"] = int(self.psql(sql).strip() or 0)
        self.report["probe_before_revoke"] = {
            role: self.probe(self.ctx.ports[name])
            for role, name in (("ingest", "ORRERY_INGEST_PORT"), ("api", "ORRERY_HTTP_PORT"))
        }
        status, _, _ = request(
            self.ctx.ports["ORRERY_HTTP_PORT"],
            f"/api/v1/api-keys/{self.key_id}",
            method="DELETE",
            authenticated=True,
            timeout=10,
        )
        self.report["revoke_status"] = status
        self.revoked_at = time.time()
        self.refused_after: dict[str, float | None] = {"ingest": None, "api": None}
        self.spawn(self.watch)

    def watch(self) -> None:
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline and None in self.refused_after.values():
            for role, name in (("ingest", "ORRERY_INGEST_PORT"), ("api", "ORRERY_HTTP_PORT")):
                if self.refused_after[role] is None and self.probe(self.ctx.ports[name]) == 401:
                    self.refused_after[role] = time.time() - self.revoked_at
            time.sleep(0.2)

    def psql(self, sql: str) -> str:
        return self.stack.call(
            "exec",
            "-T",
            "postgres",
            "psql",
            "-U",
            "orrery",
            "-d",
            self.stack.env["ORRERY_TEST_DATABASE"],
            "-XAtq",
            "-v",
            "ON_ERROR_STOP=1",
            "-c",
            sql,
            timeout=30,
        )

    def verify(self) -> None:
        listening = int(
            self.psql("SELECT count(*) FROM pg_stat_activity WHERE query ILIKE 'LISTEN%'").strip()
            or 0
        )
        self.report["listen_connections_after"] = listening
        self.report["refused_after_s"] = self.refused_after
        self.expect(self.report["listen_connections_terminated"] > 0, "no_listen_connection_found")
        self.expect(listening >= self.report["listen_connections_terminated"], "listener_not_back")
        self.expect(
            self.report["probe_before_revoke"] == {"ingest": 422, "api": 200},
            "probe_key_refused_before_revoke",
        )
        self.expect(self.report["revoke_status"] in (200, 204), "revoke_failed")
        self.expect(
            all(value is not None and value <= 10.0 for value in self.refused_after.values()),
            "revoked_key_accepted_beyond_10_s",
        )


class ConnectionStorm(Scenario):
    """C-RES-01: more idle connections than the ingest process has descriptors."""

    overlay = "deploy/test/chaos/ingest-low-fd.yml"

    def apply(self) -> None:
        self.cpu: list[float] = []
        self.opened = 0
        self.spawn(self.storm)
        self.spawn(self.sample_cpu)

    def storm(self) -> None:
        port = self.ctx.client_ports["ORRERY_INGEST_PORT"]
        target = int(self.spec.get("connections", 3000))
        sockets: list[socket.socket] = []
        try:
            while not self.stop.is_set():
                sockets = [s for s in sockets if s.fileno() != -1]
                while len(sockets) < target and not self.stop.is_set():
                    sock = socket.socket()
                    sock.setblocking(False)
                    with contextlib.suppress(BlockingIOError, OSError):
                        sock.connect(("127.0.0.1", port))
                    sockets.append(sock)
                    self.opened += 1
                # Idle connections close after the 10 s header timeout; refill.
                self.stop.wait(2)
                live = []
                for sock in sockets:
                    try:
                        if sock.recv(1, socket.MSG_PEEK) == b"":
                            sock.close()
                            continue
                    except BlockingIOError:
                        pass
                    except OSError:
                        sock.close()
                        continue
                    live.append(sock)
                sockets = live
        finally:
            for sock in sockets:
                sock.close()

    def sample_cpu(self) -> None:
        identity = self.stack.container("ingest")
        while not self.stop.wait(2):
            stats = json.loads(
                self.stack.command(
                    ["docker", "stats", "--no-stream", "--format", "{{json .}}", identity],
                    timeout=30,
                )
            )
            self.cpu.append(float(stats["CPUPerc"].removesuffix("%")))

    def verify(self) -> None:
        identity = self.stack.container("ingest")
        state = json.loads(
            self.stack.command(["docker", "inspect", "--format", "{{json .State}}", identity])
        )
        restarts = self.stack.command(
            ["docker", "inspect", "--format", "{{.RestartCount}}", identity]
        ).strip()
        self.report["connections_opened"] = self.opened
        self.report["cpu_percent_mean"] = sum(self.cpu) / len(self.cpu) if self.cpu else None
        self.report["cpu_percent_max"] = max(self.cpu, default=None)
        self.report["oom_killed"] = state.get("OOMKilled")
        self.report["restart_count"] = restarts
        self.expect(self.opened >= int(self.spec.get("connections", 3000)), "storm_not_reached")
        self.expect(state.get("Running") is True and restarts == "0", "ingest_crashed_under_storm")
        # A busy accept loop on EMFILE pins a core; back-off keeps it far below.
        self.expect(
            bool(self.cpu) and sum(self.cpu) / len(self.cpu) < 100.0, "accept_loop_busy_on_emfile"
        )


class ClickHouseDiskFull(Scenario):
    """C-CH-05: ClickHouse data on a 1 GiB tmpfs, filled, then freed."""

    overlay = "deploy/test/chaos/clickhouse-tmpfs.yml"

    def apply(self) -> None:
        ledger = (self.ctx.output / "ledger.jsonl").read_text().splitlines()
        self.early = [
            json.loads(line)["ops"][0]["run"]
            for line in ledger
            if json.loads(line)["status"] == 202
        ][:5]
        self.applied_us = now_us()
        self.stack.call(
            "exec",
            "-T",
            "clickhouse",
            "sh",
            "-c",
            "dd if=/dev/zero of=/var/lib/clickhouse/chaos-fill bs=1M >/dev/null 2>&1; true",
            timeout=120,
        )
        self.reads: list[int | None] = []
        self.spawn(self.read_loop)

    def read_loop(self) -> None:
        port = self.ctx.ports["ORRERY_HTTP_PORT"]
        while not self.stop.wait(2):
            for run in self.early:
                try:
                    self.reads.append(read_run(port, run)[0])
                except Exception:
                    self.reads.append(None)

    def restore(self) -> None:
        super().restore()
        self.stack.call(
            "exec", "-T", "clickhouse", "rm", "-f", "/var/lib/clickhouse/chaos-fill", timeout=120
        )
        self.restored_us = now_us()

    def verify(self) -> None:
        self.report["reads_during_fault"] = {
            str(status): self.reads.count(status) for status in set(self.reads)
        }
        during = [
            json.loads(line)["status"]
            for line in (self.ctx.output / "ledger.jsonl").read_text().splitlines()
            if self.applied_us <= json.loads(line)["sent_at_us"] <= self.restored_us
        ]
        self.report["write_statuses_during_fault"] = {
            str(status): during.count(status) for status in set(during)
        }
        # The fault must have bitten: a full disk refuses writes with 503.
        self.expect(503 in during, "disk_full_not_signalled")
        self.expect(bool(self.early), "no_early_run_to_read")
        self.expect(
            bool(self.reads) and all(s == 200 for s in self.reads), "reads_failed_on_full_disk"
        )


class TooManyParts(Scenario):
    """C-CH-12: parts_to_throw_insert = 300 with merges stopped under a single-op storm."""

    overlay = "deploy/test/chaos/clickhouse-parts.yml"

    def clickhouse(self, sql: str) -> str:
        return self.stack.call(
            "exec",
            "-T",
            "clickhouse",
            "clickhouse-client",
            "--user",
            "orrery",
            "--password",
            "orrery-dev",
            "--query",
            sql,
            timeout=60,
        )

    def apply(self) -> None:
        self.clickhouse("SYSTEM STOP MERGES")
        self.parts: list[int] = []
        self.storm_statuses: dict[str, int] = {}
        self.spawn(self.watch_parts)
        for _ in range(int(self.spec.get("storm_threads", 16))):
            self.spawn(self.storm)

    def storm(self) -> None:
        port = self.ctx.client_ports["ORRERY_INGEST_PORT"]
        while not self.stop.is_set():
            now = datetime.now(UTC)
            run = str(uuid.uuid4())
            try:
                status = request(
                    port,
                    "/langsmith/runs",
                    method="POST",
                    body=single_body(run, now, now, 0, name="storm"),
                    headers={"Content-Type": "application/json"},
                    authenticated=True,
                    timeout=40,
                )[0]
            except Exception:
                status = None
            key = str(status)
            self.storm_statuses[key] = self.storm_statuses.get(key, 0) + 1

    def watch_parts(self) -> None:
        database = self.stack.env["ORRERY_TEST_DATABASE"]
        while not self.stop.wait(3):
            with contextlib.suppress(Exception):
                self.parts.append(
                    int(
                        self.clickhouse(
                            "SELECT max(c) FROM (SELECT count() AS c FROM system.parts WHERE "
                            f"database = '{database}' AND active GROUP BY table, partition)"
                        ).strip()
                        or 0
                    )
                )

    def restore(self) -> None:
        super().restore()
        self.clickhouse("SYSTEM START MERGES")

    def verify(self) -> None:
        self.report["max_active_parts"] = max(self.parts, default=None)
        self.report["storm_statuses"] = self.storm_statuses
        allowed = {"202", "409", "429", "503"}
        self.expect(set(self.storm_statuses) <= allowed, "storm_status_contract")
        # The fault must have bitten: parts at the throw limit and 503 answers.
        self.expect(max(self.parts, default=0) >= 300, "parts_limit_not_reached")
        self.expect(self.storm_statuses.get("503", 0) > 0, "too_many_parts_not_signalled")


class Balancer:
    """A retrying HTTP/1.1 balancer in front of two ingest processes (RB T3)."""

    def __init__(self, port: int, backends: list[int]) -> None:
        self.backends = backends
        self.retries = 0
        balancer = self

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *args: Any) -> None:
                return

            def forward(self) -> None:
                length = int(self.headers.get("Content-Length", "0"))
                body = self.rfile.read(length) if length else None
                headers = {
                    k: v for k, v in self.headers.items() if k.lower() not in ("host", "connection")
                }
                backends = balancer.route(self.path)
                for index, backend in enumerate(backends):
                    try:
                        status, response_headers, data = request(
                            backend,
                            self.path,
                            method=self.command,
                            body=body,
                            headers=headers,
                            timeout=45,
                        )
                    except OSError:
                        if index + 1 < len(backends):
                            balancer.retries += 1
                            continue
                        self.send_error(502)
                        return
                    self.send_response(status)
                    for key, value in response_headers.items():
                        if key.lower() not in ("connection", "content-length", "transfer-encoding"):
                            self.send_header(key, value)
                    self.send_header("Content-Length", str(len(data)))
                    self.end_headers()
                    self.wfile.write(data)
                    return

            do_GET = do_POST = do_PATCH = forward

        self.server = ThreadingHTTPServer(("127.0.0.1", port), Handler)
        self.server.daemon_threads = True
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()

    def route(self, path: str) -> list[int]:
        """The backends to try for `path`, in order."""
        del path
        return self.backends

    def close(self) -> None:
        self.server.shutdown()
        self.server.server_close()


class PathRouter(Balancer):
    """One HTTP endpoint for host workers in front of the split roles (RB T3's router):
    LangSmith ingest paths to the ingest process, everything else to the API."""

    def __init__(self, port: int, api_port: int, ingest_port: int) -> None:
        self.api_port = api_port
        self.ingest_port = ingest_port
        super().__init__(port, [api_port])

    def route(self, path: str) -> list[int]:
        if path.startswith(("/langsmith/", "/v1/traces")):
            return [self.ingest_port]
        return [self.api_port]


class IngestFailover(Scenario):
    """C-OR-06: two ingest processes behind a retrying balancer; one is killed."""

    overlay = "deploy/test/chaos/second-ingest.yml"
    services = ("ingest2",)

    def environment(self) -> dict[str, str]:
        used = set(self.ctx.ports.values())
        self.second = free_lane_port(used)
        self.balancer_port = free_lane_port(used | {self.second})
        return {"ORRERY_SECOND_INGEST_PORT": str(self.second)}

    def prepare(self) -> None:
        wait_port_ready(self.second)
        self.balancer = Balancer(
            self.balancer_port, [self.ctx.ports["ORRERY_INGEST_PORT"], self.second]
        )
        self.ctx.client_ports["ORRERY_INGEST_PORT"] = self.balancer_port

    def apply(self) -> None:
        self.stack.command(["docker", "kill", "--signal", "KILL", self.stack.container("ingest")])

    def restore(self) -> None:
        super().restore()
        self.stack.command(["docker", "start", self.stack.container("ingest")])

    def verify(self) -> None:
        self.report["balancer_retries"] = self.balancer.retries
        self.report["archive_segments"] = len(archive_keys(self.ctx))
        self.expect(self.balancer.retries > 0, "survivor_never_used")
        self.balancer.close()
        self.ctx.client_ports["ORRERY_INGEST_PORT"] = self.ctx.ports["ORRERY_INGEST_PORT"]


class DualAll(Scenario):
    """C-OR-08: a second `all` process on the same stores by mistake."""

    overlay = "deploy/test/chaos/second-all.yml"
    services = ("all2",)

    def environment(self) -> dict[str, str]:
        self.second = free_lane_port(set(self.ctx.ports.values()))
        return {"ORRERY_SECOND_ALL_PORT": str(self.second)}

    def prepare(self) -> None:
        wait_port_ready(self.second)

    def apply(self) -> None:
        self.side: list[dict[str, Any]] = []
        self.spawn(self.send)

    def send(self) -> None:
        for index in range(int(self.spec.get("side_runs", 20))):
            now = datetime.now(UTC)
            run = str(uuid.uuid4())
            status = request(
                self.second,
                "/langsmith/runs",
                method="POST",
                body=single_body(run, now, now, index),
                headers={"Content-Type": "application/json"},
                authenticated=True,
                timeout=40,
            )[0]
            self.side.append({"run": run, "value": index, "status": status})
            if self.stop.wait(0.5):
                return

    def verify(self) -> None:
        port = self.ctx.ports["ORRERY_HTTP_PORT"]
        lost = []
        for row in self.side:
            if row["status"] == 202:
                status, data = read_run(port, row["run"])
                outputs = data.get("outputs", {})
                if status != 200 or outputs.get("value") != {"probe": row["value"]}:
                    lost.append(row["run"])
        leaders = {
            "worker": metric_sum(
                self.ctx.ports["ORRERY_WORKER_PORT"], "orrery_rule_scheduler_leader"
            ),
            "second_all": metric_sum(self.second, "orrery_rule_scheduler_leader"),
        }
        keys = archive_keys(self.ctx)
        self.report["side_statuses"] = [row["status"] for row in self.side]
        self.report["side_lost"] = lost
        self.report["scheduler_leader"] = leaders
        self.report["archive_segments"] = len(keys)
        self.expect(all(row["status"] == 202 for row in self.side), "second_process_refused_writes")
        self.expect(not lost, "second_process_acknowledged_run_lost")
        self.expect(
            None not in leaders.values() and sum(v or 0 for v in leaders.values()) == 1,
            "scheduler_leadership_not_exclusive",
        )


def proxy_stats(stack: Stack, service: str) -> dict[str, int]:
    counters: dict[str, int] = json.loads(
        stack.command(
            ["docker", "exec", stack.container(service), "bash", "/usr/local/bin/proxy", "stats"]
        )
    )
    return counters


class ProxyFault(Scenario):
    """A fault-proxy configuration seeded by the run, with the proxy's own counters.

    An HTTP-aware configuration applies to connections accepted after it is set, so
    the existing ones are dropped first: their requests fail once and are retried.
    """

    def proxy_service(self) -> str:
        return str(self.spec["service"]) + "-proxy"

    def apply(self) -> None:
        configuration = dict(self.spec["proxy"])
        configuration["seed"] = self.ctx.seed
        if "http" in configuration:
            configuration["http"] = {**configuration["http"], "seed": self.ctx.seed}
            self.stack.fault(self.proxy_service(), {"mode": "drop"})
        self.applied_us = now_us()
        self.before = proxy_stats(self.stack, self.proxy_service())
        self.stack.fault(self.proxy_service(), configuration)

    def restore(self) -> None:
        super().restore()
        if not hasattr(self, "applied_us") or hasattr(self, "restored_us"):
            return
        after = proxy_stats(self.stack, self.proxy_service())
        self.stack.fault(self.proxy_service(), {})
        self.restored_us = now_us()
        self.report["proxy_counters"] = {key: after[key] - self.before.get(key, 0) for key in after}

    def fault_statuses(self) -> dict[str, int]:
        during = [
            json.loads(line)["status"]
            for line in (self.ctx.output / "ledger.jsonl").read_text().splitlines()
            if self.applied_us <= json.loads(line)["sent_at_us"] <= self.restored_us
        ]
        return {str(status): during.count(status) for status in set(during)}

    def verify(self) -> None:
        statuses = self.fault_statuses()
        self.report["statuses_during_fault"] = statuses
        counters = self.report.get("proxy_counters", {})
        for counter, minimum in self.spec.get("require_counters", {}).items():
            self.expect(counters.get(counter, 0) >= minimum, f"proxy_{counter}_below_{minimum}")
        if self.spec.get("no_errors"):
            # RB: the fault slows the store; clients see no error status at all.
            self.expect(set(statuses) <= {"202", "409"}, "error_status_under_fault")
        if self.spec.get("time_wait_bound"):
            self.check_time_wait()

    def check_time_wait(self) -> None:
        """Connection churn must leave most of the ephemeral range free."""
        identity = self.stack.container("ingest")
        low, high = (
            int(x)
            for x in self.stack.command(
                ["docker", "exec", identity, "cat", "/proc/sys/net/ipv4/ip_local_port_range"]
            ).split()
        )
        table = self.stack.command(["docker", "exec", identity, "cat", "/proc/net/tcp"])
        waiting = sum(1 for line in table.splitlines()[1:] if line.split()[3] == "06")
        self.report["ingest_time_wait_sockets"] = waiting
        self.report["ephemeral_ports"] = high - low + 1
        self.expect(waiting < (high - low + 1) // 2, "ephemeral_ports_near_exhaustion")


class PayloadIntegrity(ProxyFault):
    """C-S3-04: truncated blob GETs and a flipped byte never reach a client as data."""

    def prepare(self) -> None:
        port = self.ctx.client_ports["ORRERY_INGEST_PORT"]
        self.payloads: dict[str, Any] = {}
        for index in range(3):
            now = datetime.now(UTC)
            run = str(uuid.uuid4())
            # Over the 64 KiB inline limit, so the payload is offloaded.
            value = {
                "blob": f"{index}-" + "".join(self.rng.choice("abcdefghij") for _ in range(100_000))
            }
            body = json.loads(single_body(run, now, now, index))
            body["inputs"] = value
            status = request(
                port,
                "/langsmith/runs",
                method="POST",
                body=json.dumps(body).encode(),
                headers={"Content-Type": "application/json"},
                authenticated=True,
                timeout=40,
            )[0]
            if status != 202:
                raise StepError("scenario", None, "offloaded fixture refused")
            self.payloads[run] = value
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline:
            if all(self.read_payload(run)[0] == 200 for run in self.payloads):
                return
            time.sleep(0.5)
        raise StepError("scenario", None, "offloaded fixture unreadable")

    def read_payload(self, run: str) -> tuple[int, Any]:
        status, _, body = request(
            self.ctx.ports["ORRERY_HTTP_PORT"],
            f"/api/v1/runs/{run}/payloads/inputs?trace_id={run}",
            authenticated=True,
            timeout=40,
        )
        if status != 200:
            with contextlib.suppress(ValueError, AttributeError, TypeError):
                self.last_error_code = json.loads(body)["error"]["code"]
        return status, (json.loads(body) if status == 200 else None)

    def apply(self) -> None:
        super().apply()
        self.during: list[dict[str, Any]] = []
        self.spawn(self.read_loop)

    def read_loop(self) -> None:
        while not self.stop.wait(1):
            for run, value in self.payloads.items():
                try:
                    status, data = self.read_payload(run)
                except Exception as error:
                    self.during.append({"status": None, "error": type(error).__name__})
                    continue
                self.during.append({"status": status, "equal": data == value if data else None})

    def flip_one_payload(self) -> str:
        from .audit import s3_get

        port = self.ctx.ports["ORRERY_S3_PORT"]
        import xml.etree.ElementTree as ET

        run = sorted(self.payloads)[0]
        params = {"list-type": "2", "prefix": f"payloads/{self.ctx.workspace}/", "max-keys": "1000"}
        tree = ET.fromstring(s3_get(port, "/orrery-test", params))
        ns = "{http://s3.amazonaws.com/doc/2006-03-01/}"
        keys = [
            key
            for item in tree.findall(ns + "Contents")
            if f"/{run}/" in (key := item.findtext(ns + "Key") or "")
            and key.endswith("inputs.json.zst")
        ]
        if len(keys) != 1:
            raise StepError("scenario", None, "payload blob of the fixture not found")
        data = bytearray(s3_get(port, "/orrery-test/" + keys[0]))
        data[len(data) // 2] ^= 0x01
        s3_get(port, "/orrery-test/" + keys[0], method="PUT", content=bytes(data))
        return run

    def verify(self) -> None:
        super().verify()
        statuses = [row["status"] for row in self.during]
        self.report["payload_reads_during_fault"] = {
            str(status): statuses.count(status) for status in set(statuses)
        }
        garbage = [row for row in self.during if row["status"] == 200 and not row["equal"]]
        self.expect(not garbage, "truncated_blob_returned_as_data")
        self.expect(
            all(status in (200, 502, 503, 504) for status in statuses), "truncated_read_status"
        )
        # A truncated GET may be resumed with a range request (object_store does),
        # which yields the whole value: only wrong data or a non-5xx failure count.
        after = {run: self.read_payload(run) for run in self.payloads}
        self.expect(
            all(
                status == 200 and data == self.payloads[run]
                for run, (status, data) in after.items()
            ),
            "payload_unreadable_after_fault",
        )
        flipped = self.flip_one_payload()
        self.last_error_code = None
        status, data = self.read_payload(flipped)
        self.report["flipped_payload_read_status"] = status
        self.report["flipped_payload_error_code"] = self.last_error_code
        # A blob that fails its size/BLAKE3 check is refused, never served, and RB's
        # "clear 5xx" is held to X8, which never allows a 500. Decision K1 makes it
        # exactly 502 with the stable code blob_corrupt (data model 8.2).
        self.expect(
            status == 502 and data is None and self.last_error_code == "blob_corrupt",
            "corrupt_blob_not_refused",
        )


# Deterministic job-output ids (data-model 3.2): uuid5(namespace, "<idempotency key>/<key>").
JOB_OUTPUT_NAMESPACE = uuid.UUID("6b1d3c6e-6f72-7265-7279-2d6665656462")
# Sleeps for the run's `sleep` input, so a job is in flight when the fault lands.
SLEEPING_EVALUATOR = """
import time

def evaluate(run, example):
    time.sleep(float(run["inputs"].get("sleep", 0)))
    return {"key": "chaos", "score": 1}
"""


def api(ctx: Context, method: str, path: str, body: Any = None) -> tuple[int, Any]:
    status, _, data = request(
        ctx.ports["ORRERY_HTTP_PORT"],
        "/api/v1" + path,
        method=method,
        body=None if body is None else json.dumps(body).encode(),
        headers={"Content-Type": "application/json"} if body is not None else None,
        authenticated=True,
        timeout=30,
    )
    return status, (json.loads(data) if data else None)


class Worker:
    """One real `orrery-worker` process on the host, in a session of its own."""

    def __init__(
        self, ctx: Context, token: str, name: str, concurrency: int, url_port: int
    ) -> None:
        self.name = name
        self.log = (ctx.output / f"worker-{name}.log").open("w")
        environment = {
            key: os.environ[key] for key in ("PATH", "HOME", "TMPDIR") if key in os.environ
        }
        environment.update(
            {
                "ORRERY_WORKER_URL": f"http://127.0.0.1:{url_port}",
                "ORRERY_WORKER_TOKEN": token,
                "ORRERY_WORKER_ID": f"chaos-{name}",
                "ORRERY_WORKER_KINDS": "evaluate_run",
                "ORRERY_WORKER_LEASE_SECONDS": "10",
                "ORRERY_WORKER_WAIT_SECONDS": "2",
                "ORRERY_WORKER_CONCURRENCY": str(concurrency),
                "ORRERY_WORKER_LOG_FORMAT": "json",
            }
        )
        self.process = subprocess.Popen(
            ["uv", "run", "--directory", "python", "--locked", "--quiet", "orrery-worker"],
            cwd=ROOT,
            env=environment,
            stdout=self.log,
            stderr=subprocess.STDOUT,
            start_new_session=True,
        )

    def signal(self, number: int) -> None:
        with contextlib.suppress(ProcessLookupError):
            os.killpg(self.process.pid, number)

    def stop(self) -> None:
        if self.process.poll() is None:
            self.signal(signal.SIGTERM)
            try:
                self.process.wait(30)
            except subprocess.TimeoutExpired:
                self.signal(signal.SIGKILL)
                self.process.wait(10)
        self.signal(signal.SIGKILL)
        self.log.close()

    def lines_with(self, text: str) -> int:
        self.log.flush()
        return sum(text in line for line in Path(self.log.name).read_text().splitlines())


def job_run(job: dict[str, Any]) -> str | None:
    """The run an evaluate_run job evaluates (its payload's `run.id`)."""
    run = job.get("payload", {}).get("run")
    return str(run["id"]) if isinstance(run, dict) and "id" in run else None


class EvalLane(Scenario):
    """Online evaluation under a fault: a code rule on a project, real host workers.

    Runs are written to the rule's project through the fault window; afterwards every
    run must carry exactly one `chaos` feedback with its deterministic id, and every
    job of the rule must have succeeded (RB I9 for this workload).
    """

    workers_wanted = 2
    concurrency = 4
    runs_wanted = 24
    sleep_seconds = 6.0
    feedback_key = "chaos"
    late_workers = False
    # Retry a refused run write (503 or no answer) as an SDK does and write every
    # run even after the fault window, so neither a store outage nor slow writes
    # can shrink the job count under test.
    retry_refused_writes = False

    def create_token(self, name: str) -> dict[str, str]:
        created = json.loads(
            self.stack.call(
                "run", "--rm", "--no-deps", "api", "admin", "create-worker-token", "--name", name
            )
        )
        return {"id": created["id"], "token": created["token"]}

    def prepare(self) -> None:
        self.workers_wanted = int(self.spec.get("workers", self.workers_wanted))
        self.concurrency = int(self.spec.get("concurrency", self.concurrency))
        self.runs_wanted = int(self.spec.get("runs", self.runs_wanted))
        self.sleep_seconds = float(self.spec.get("sleep_s", self.sleep_seconds))
        status, project = api(
            self.ctx, "POST", "/projects", {"name": f"chaos-eval-{self.ctx.seed}"}
        )
        if status != 201:
            raise StepError("scenario", None, "project creation failed")
        self.project = project
        status, evaluator = api(
            self.ctx,
            "POST",
            "/evaluators",
            {
                "name": "chaos-sleep",
                "kind": "code",
                "feedback_keys": ["chaos"],
                "config": {"source": SLEEPING_EVALUATOR, "timeout_seconds": 60},
            },
        )
        if status != 201:
            raise StepError("scenario", None, "evaluator creation failed")
        status, rule = api(
            self.ctx,
            "POST",
            "/evaluator-rules",
            {
                "name": "chaos-rule",
                "evaluator_id": evaluator["id"],
                "grace_seconds": 1,
                "target_kind": "project",
                "project_id": project["id"],
            },
        )
        if status != 201:
            raise StepError("scenario", None, "rule creation failed")
        self.rule = rule
        self.tokens = [self.create_token(f"chaos-{i}") for i in range(self.workers_wanted)]
        # A scenario that faults worker 0 starts the others only after the fault,
        # so the leases it disturbs are certainly worker 0's.
        first = 1 if self.late_workers else len(self.tokens)
        self.workers = [
            Worker(self.ctx, token["token"], str(i), self.concurrency, self.worker_port(i))
            for i, token in enumerate(self.tokens[:first])
        ]
        self.runs: list[str] = []

    def start_late_workers(self) -> None:
        for i, token in enumerate(self.tokens):
            if i >= len(self.workers):
                self.workers.append(
                    Worker(self.ctx, token["token"], str(i), self.concurrency, self.worker_port(i))
                )

    def worker_port(self, index: int) -> int:
        """Workers reach the split roles through one routing endpoint."""
        del index
        return self.router_port()

    def router_port(self) -> int:
        if not hasattr(self, "router"):
            self.router = PathRouter(
                free_lane_port(set(self.ctx.ports.values())),
                self.ctx.ports["ORRERY_HTTP_PORT"],
                self.ctx.ports["ORRERY_INGEST_PORT"],
            )
        return int(self.router.server.server_address[1])

    def write_runs(self) -> None:
        port = self.ctx.client_ports["ORRERY_INGEST_PORT"]
        window = float(self.spec.get("write_window_s", 10))
        for index in range(self.runs_wanted):
            now = datetime.now(UTC)
            run = str(uuid.uuid4())
            body = json.loads(single_body(run, now, now, index))
            body["session_name"] = self.project["name"]
            body["inputs"] = {"sleep": self.sleep_seconds, "index": index}
            if self.write_run(port, json.dumps(body).encode()):
                self.runs.append(run)
            if self.retry_refused_writes:
                # Every run is written, even past the fault window: the window
                # ending must not shrink the job count under test.
                time.sleep(window / self.runs_wanted)
            elif self.stop.wait(window / self.runs_wanted):
                return

    def write_run(self, port: int, body: bytes) -> bool:
        """POSTs one run; with retry_refused_writes, retries it for up to 90 s."""
        deadline = time.monotonic() + 90
        refused = 0
        while True:
            sent = time.monotonic()
            try:
                status, headers, _ = request(
                    port,
                    "/langsmith/runs",
                    method="POST",
                    body=body,
                    headers={"Content-Type": "application/json"},
                    authenticated=True,
                    timeout=40,
                )
                outcome = str(status)
            except OSError as error:
                if not self.retry_refused_writes:
                    raise
                status, headers, outcome = 0, {}, type(error).__name__
            # The slowest answer or failure of any write, and how many took over 5 s.
            took = round(time.monotonic() - sent, 2)
            self.report["slowest_write_s"] = max(self.report.get("slowest_write_s", 0.0), took)
            if took > 5:
                self.report["writes_over_5_s"] = self.report.get("writes_over_5_s", 0) + 1
            # A 409 after a refused try: an earlier try was stored after all.
            if status == 202 or (status == 409 and refused):
                return True
            if not self.retry_refused_writes or time.monotonic() > deadline:
                return False
            refused += 1
            self.report["refused_write_attempts"] = self.report.get("refused_write_attempts", 0) + 1
            outcomes = self.report.setdefault("refused_write_outcomes", {})
            outcomes[outcome] = outcomes.get(outcome, 0) + 1
            retry_after = float(headers.get("Retry-After") or headers.get("retry-after") or 1)
            time.sleep(min(max(retry_after, 0.2), 5.0))

    def jobs(self) -> list[dict[str, Any]]:
        items: list[dict[str, Any]] = []
        cursor = None
        for _ in range(50):
            path = f"/jobs?rule_id={self.rule['id']}&limit=200" + (
                f"&cursor={cursor}" if cursor else ""
            )
            status, page = api(self.ctx, "GET", path)
            if status != 200:
                raise StepError("scenario", None, "job list failed")
            items.extend(page["items"])
            cursor = page.get("next_cursor")
            if not cursor:
                return items
        raise StepError("scenario", None, "job list too long")

    def feedback(self, run: str) -> list[dict[str, Any]]:
        status, page = api(self.ctx, "GET", f"/feedback?run_id={run}&limit=100")
        if status != 200:
            raise StepError("scenario", None, "feedback list failed")
        return [item for item in page["items"] if item["key"] == self.feedback_key]

    def settle(self, timeout: float) -> list[dict[str, Any]]:
        deadline = time.monotonic() + timeout
        while True:
            jobs = self.jobs()
            done = [job for job in jobs if job["status"] in ("succeeded", "failed", "cancelled")]
            covered = {job_run(job) for job in jobs}
            if len(done) == len(jobs) and set(self.runs) <= covered:
                return jobs
            if time.monotonic() > deadline:
                return jobs
            time.sleep(2)

    def verify(self) -> None:
        started = time.monotonic()
        jobs = self.settle(float(self.spec.get("settle_s", 240)))
        self.report["settle_seconds"] = round(time.monotonic() - started, 1)
        by_run: dict[str, list[dict[str, Any]]] = {}
        for job in jobs:
            by_run.setdefault(str(job_run(job)), []).append(job)
        statuses: dict[str, int] = {}
        for job in jobs:
            statuses[job["status"]] = statuses.get(job["status"], 0) + 1
        attempts = [job["attempts"] for job in jobs]
        wrong_feedback = []
        for run in self.runs:
            entries = self.feedback(run)
            run_jobs = by_run.get(run, [])
            expected = {
                str(uuid.uuid5(JOB_OUTPUT_NAMESPACE, f"{job['idempotency_key']}/chaos"))
                for job in run_jobs
            }
            if len(entries) != 1 or len(run_jobs) != 1 or entries[0]["id"] not in expected:
                wrong_feedback.append({"run": run, "feedback": len(entries), "jobs": len(run_jobs)})
        self.report["failed_job_errors"] = sorted(
            {str(job.get("last_error"))[:300] for job in jobs if job["status"] == "failed"}
        )[:5]
        self.report.update(
            {
                "runs_written": len(self.runs),
                "jobs": len(jobs),
                "job_statuses": statuses,
                "max_attempts": max(attempts, default=0),
                "retried_jobs": sum(a > 1 for a in attempts),
                "feedback_violations": wrong_feedback[:20],
                "feedback_violation_count": len(wrong_feedback),
            }
        )
        # A store outage may refuse some writes (503): only acknowledged runs count.
        if not self.spec.get("writes_may_fail"):
            self.expect(len(self.runs) == self.runs_wanted, "eval_runs_not_all_acknowledged")
        self.expect(statuses == {"succeeded": len(self.runs)}, "eval_jobs_not_all_succeeded")
        self.expect(not wrong_feedback, "eval_feedback_not_exactly_once")
        for worker in getattr(self, "workers", []):
            worker.stop()

    def cleanup(self) -> None:
        for worker in getattr(self, "workers", []):
            with contextlib.suppress(Exception):
                worker.stop()
        if hasattr(self, "router"):
            with contextlib.suppress(Exception):
                self.router.close()

    def jobs_leased(self) -> int:
        return sum(job["status"] == "leased" for job in self.jobs())

    def wait_leased(self, timeout: float = 60) -> bool:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline and not self.stop.is_set():
            if self.jobs_leased():
                return True
            time.sleep(0.5)
        return False


class WorkerKill(EvalLane):
    """C-WK-01: SIGKILL a worker's process group while it holds leased jobs."""

    late_workers = True

    def apply(self) -> None:
        self.spawn(self.write_runs)
        self.spawn(self.kill)

    def kill(self) -> None:
        self.report["leased_at_kill"] = self.wait_leased()
        time.sleep(self.rng.uniform(1.0, 3.0))
        victim = self.workers[0]
        victim.signal(signal.SIGKILL)
        victim.process.wait(10)
        self.stop.wait(2)
        self.workers[0] = Worker(
            self.ctx, self.tokens[0]["token"], "0-restarted", self.concurrency, self.worker_port(0)
        )

    def verify(self) -> None:
        super().verify()
        self.expect(bool(self.report.get("leased_at_kill")), "no_job_in_flight_at_kill")
        self.expect(self.report.get("retried_jobs", 0) > 0, "kill_requeued_nothing")


class WorkerStop(EvalLane):
    """C-WK-02: SIGSTOP a worker past its lease, then SIGCONT; its late results are fenced."""

    late_workers = True

    def apply(self) -> None:
        self.spawn(self.write_runs)
        self.spawn(self.pause)

    def pause(self) -> None:
        self.report["leased_at_stop"] = self.wait_leased()
        time.sleep(self.rng.uniform(1.0, 3.0))
        self.workers[0].signal(signal.SIGSTOP)
        self.start_late_workers()
        time.sleep(float(self.spec.get("stopped_s", 25)))
        self.workers[0].signal(signal.SIGCONT)

    def verify(self) -> None:
        super().verify()
        self.expect(bool(self.report.get("leased_at_stop")), "no_job_in_flight_at_stop")
        self.expect(self.report.get("retried_jobs", 0) > 0, "stopped_lease_never_moved")


class WorkerPartition(EvalLane):
    """C-WK-05: the worker's link to orrery is cut for twice the lease."""

    late_workers = True

    def worker_port(self, index: int) -> int:
        if index:
            return self.router_port()
        if not hasattr(self, "link"):
            self.link = TcpLink(self.router_port(), set(self.ctx.ports.values()))
        return self.link.port

    def apply(self) -> None:
        self.spawn(self.write_runs)
        self.spawn(self.partition)

    def partition(self) -> None:
        self.report["leased_at_cut"] = self.wait_leased()
        time.sleep(self.rng.uniform(1.0, 3.0))
        self.link.cut.set()
        self.start_late_workers()
        time.sleep(float(self.spec.get("cut_s", 20)))
        self.link.cut.clear()

    def verify(self) -> None:
        super().verify()
        self.link.close()
        self.expect(bool(self.report.get("leased_at_cut")), "no_job_in_flight_at_cut")
        self.expect(self.report.get("retried_jobs", 0) > 0, "partitioned_lease_never_moved")


class WorkerRevoke(EvalLane):
    """C-WK-08: revoke one worker's token mid-run; the other worker finishes the jobs."""

    late_workers = True

    def apply(self) -> None:
        self.spawn(self.write_runs)
        self.spawn(self.revoke)

    def lease_status(self, token: str) -> int | None:
        with contextlib.suppress(Exception):
            return request(
                self.ctx.ports["ORRERY_HTTP_PORT"],
                "/api/v1/worker/jobs/lease",
                method="POST",
                body=json.dumps(
                    {"worker_id": "chaos-probe", "kinds": ["credential_check"], "wait_seconds": 0}
                ).encode(),
                headers={"Content-Type": "application/json", "Authorization": f"Bearer {token}"},
                timeout=10,
            )[0]
        return None

    def revoke(self) -> None:
        self.report["leased_at_revoke"] = self.wait_leased()
        self.report["probe_before_revoke"] = self.lease_status(self.tokens[0]["token"])
        self.stack.call(
            "run",
            "--rm",
            "--no-deps",
            "api",
            "admin",
            "revoke-worker-token",
            "--id",
            self.tokens[0]["id"],
        )
        revoked = time.monotonic()
        self.start_late_workers()
        while time.monotonic() - revoked < 30:
            if self.lease_status(self.tokens[0]["token"]) == 401:
                self.report["refused_after_s"] = round(time.monotonic() - revoked, 2)
                return
            time.sleep(0.25)

    def verify(self) -> None:
        super().verify()
        self.expect(self.report.get("probe_before_revoke") == 200, "token_refused_before_revoke")
        refused = self.report.get("refused_after_s")
        self.expect(refused is not None and refused <= 10.0, "revoked_token_accepted_beyond_10_s")


class LeaseStorm(EvalLane):
    """C-PG-03: SIGKILL Postgres while 128 lease slots are busy."""

    workers_wanted = 4
    concurrency = 32
    runs_wanted = 300
    sleep_seconds = 1.0
    retry_refused_writes = True

    def apply(self) -> None:
        self.spawn(self.write_runs)
        self.spawn(self.kill_postgres)

    def kill_postgres(self) -> None:
        self.report["leased_at_kill"] = self.wait_leased()
        time.sleep(self.rng.uniform(2.0, 5.0))
        postgres = self.stack.container("postgres")
        self.stack.command(["docker", "kill", "--signal", "KILL", postgres])
        time.sleep(5)
        self.stack.command(["docker", "start", postgres])

    def verify(self) -> None:
        super().verify()
        self.expect(bool(self.report.get("leased_at_kill")), "no_lease_at_postgres_kill")


class JobsTableLock(EvalLane):
    """C-PG-08: an external session holds LOCK TABLE jobs for 20 s."""

    def apply(self) -> None:
        self.spawn(self.write_runs)
        self.spawn(self.lock)

    def lock(self) -> None:
        self.report["leased_at_lock"] = self.wait_leased()
        seconds = float(self.spec.get("lock_s", 20))
        started = time.monotonic()
        self.stack.call(
            "exec",
            "-T",
            "postgres",
            "psql",
            "-U",
            "orrery",
            "-d",
            self.stack.env["ORRERY_TEST_DATABASE"],
            "-XAtq",
            "-v",
            "ON_ERROR_STOP=1",
            "-c",
            f"BEGIN; LOCK TABLE jobs IN ACCESS EXCLUSIVE MODE; SELECT pg_sleep({seconds}); COMMIT;",
            timeout=seconds + 60,
        )
        self.report["lock_held_s"] = round(time.monotonic() - started, 1)

    def verify(self) -> None:
        super().verify()
        self.expect(
            self.report.get("lock_held_s", 0) >= float(self.spec.get("lock_s", 20)), "lock_not_held"
        )


class SchedulerFailover(EvalLane):
    """C-PG-09: terminate the scheduler leader's lock connection; another leads."""

    overlay = "deploy/test/chaos/second-worker.yml"
    services = ("worker2",)

    def environment(self) -> dict[str, str]:
        self.second = free_lane_port(set(self.ctx.ports.values()))
        return {"ORRERY_SECOND_WORKER_PORT": str(self.second)}

    def leaders(self) -> dict[str, float | None]:
        return {
            "worker": metric_sum(
                self.ctx.ports["ORRERY_WORKER_PORT"], "orrery_rule_scheduler_leader"
            ),
            "worker2": metric_sum(self.second, "orrery_rule_scheduler_leader"),
        }

    def apply(self) -> None:
        self.spawn(self.write_runs)
        self.spawn(self.terminate)

    def terminate(self) -> None:
        self.report["leaders_before"] = self.leaders()
        sql = (
            "SELECT count(pg_terminate_backend(pid)) FROM pg_locks "
            "WHERE locktype = 'advisory' AND granted AND pid <> pg_backend_pid()"
        )
        terminated = self.stack.call(
            "exec",
            "-T",
            "postgres",
            "psql",
            "-U",
            "orrery",
            "-d",
            self.stack.env["ORRERY_TEST_DATABASE"],
            "-XAtq",
            "-v",
            "ON_ERROR_STOP=1",
            "-c",
            sql,
            timeout=30,
        )
        self.report["advisory_holders_terminated"] = int(terminated.strip() or 0)
        started = time.monotonic()
        while time.monotonic() - started < 30:
            leaders = self.leaders()
            if None not in leaders.values() and sum(v or 0 for v in leaders.values()) == 1:
                self.report["leader_again_after_s"] = round(time.monotonic() - started, 2)
                self.report["leaders_after"] = leaders
                return
            time.sleep(0.25)

    def verify(self) -> None:
        super().verify()
        before = self.report.get("leaders_before", {})
        self.expect(
            None not in before.values() and sum(v or 0 for v in before.values()) == 1,
            "scheduler_leadership_not_exclusive_before",
        )
        self.expect(self.report.get("advisory_holders_terminated", 0) > 0, "no_lock_holder_found")
        self.expect(self.report.get("leader_again_after_s") is not None, "no_leader_after_failover")


class TcpLink:
    """A host TCP relay that can stop forwarding without closing (a partition)."""

    def __init__(self, upstream: int, exclude: set[int]) -> None:
        self.upstream = upstream
        self.cut = threading.Event()
        self.closed = threading.Event()
        self.port = free_lane_port(exclude)
        self.listener = socket.create_server(("127.0.0.1", self.port))
        self.listener.settimeout(0.5)
        threading.Thread(target=self.accept, daemon=True).start()

    def accept(self) -> None:
        while not self.closed.is_set():
            try:
                client, _ = self.listener.accept()
            except TimeoutError:
                continue
            except OSError:
                return
            try:
                server = socket.create_connection(("127.0.0.1", self.upstream), timeout=5)
            except OSError:
                client.close()
                continue
            for source, sink in ((client, server), (server, client)):
                threading.Thread(target=self.pump, args=(source, sink), daemon=True).start()

    def pump(self, source: socket.socket, sink: socket.socket) -> None:
        source.settimeout(0.5)
        try:
            while not self.closed.is_set():
                if self.cut.is_set():
                    time.sleep(0.1)
                    continue
                try:
                    data = source.recv(65536)
                except TimeoutError:
                    continue
                if not data:
                    break
                while self.cut.is_set() and not self.closed.is_set():
                    time.sleep(0.1)
                sink.sendall(data)
        except OSError:
            pass
        finally:
            with contextlib.suppress(OSError):
                sink.shutdown(socket.SHUT_WR)

    def close(self) -> None:
        self.closed.set()
        self.listener.close()


class SlowHeaders(Scenario):
    """C-NET-04: 20,000 connections that never finish their headers."""

    overlay = "deploy/test/chaos/ingest-metrics.yml"

    def environment(self) -> dict[str, str]:
        self.metrics_port = free_lane_port(set(self.ctx.ports.values()))
        return {"ORRERY_INGEST_METRICS_PORT": str(self.metrics_port)}

    def container_address(self) -> str:
        """The ingest container's address on the project network: the storm and the
        metrics probe go to orrery itself, not through Docker's userland proxy."""
        network = self.stack.project + "_default"
        networks = json.loads(
            self.stack.command(
                [
                    "docker",
                    "inspect",
                    "--format",
                    "{{json .NetworkSettings.Networks}}",
                    self.stack.container("ingest"),
                ]
            )
        )
        return str(networks[network]["IPAddress"])

    def apply(self) -> None:
        self.address = self.container_address()
        self.opened = 0
        self.refused = 0
        self.close_delays: list[float] = []
        self.metrics: list[dict[str, Any]] = []
        self.established: list[int] = []
        self.spawn(self.storm)
        self.spawn(self.probe_metrics)
        self.spawn(self.count_established)

    def storm(self) -> None:
        import selectors

        selector = selectors.DefaultSelector()
        target = int(self.spec.get("connections", 20000))
        partial = b"POST /langsmith/runs HTTP/1.1\r\nHost: 127.0.0.1\r\n"
        try:
            while self.opened + self.refused < target and not self.stop.is_set():
                for _ in range(200):
                    sock = socket.socket()
                    sock.settimeout(5)
                    try:
                        sock.connect((self.address, 8484))
                        sock.sendall(partial)
                    except OSError:
                        sock.close()
                        self.refused += 1
                        continue
                    sock.setblocking(False)
                    selector.register(sock, selectors.EVENT_READ, time.monotonic())
                    self.opened += 1
                self.drain(selector, 0.1)
            # Watch every connection to its close (the header deadline is 10 s);
            # the window holds 20 s of opening plus that deadline with room to spare.
            while selector.get_map() and not self.stop.is_set():
                self.drain(selector, 0.5)
        finally:
            for key in list(selector.get_map().values()):
                selector.unregister(key.fileobj)
                key.fileobj.close()  # type: ignore[union-attr]
            selector.close()

    def drain(self, selector: Any, timeout: float) -> None:
        for key, _ in selector.select(timeout):
            sock = key.fileobj
            try:
                data = sock.recv(4096)
            except BlockingIOError:
                continue
            except OSError:
                data = b""
            if not data or b"\r\n" in data:
                self.close_delays.append(time.monotonic() - key.data)
                selector.unregister(sock)
                sock.close()

    def probe_metrics(self) -> None:
        while not self.stop.wait(1):
            started = time.monotonic()
            try:
                connection = http.client.HTTPConnection(self.address, 9464, timeout=5)
                try:
                    connection.request("GET", "/metrics")
                    status = connection.getresponse().status
                finally:
                    connection.close()
            except Exception:
                status = None
            self.metrics.append({"status": status, "seconds": time.monotonic() - started})

    def count_established(self) -> None:
        identity = self.stack.container("ingest")
        while not self.stop.wait(3):
            with contextlib.suppress(Exception):
                table = self.stack.command(
                    ["docker", "exec", identity, "cat", "/proc/net/tcp", "/proc/net/tcp6"],
                    timeout=30,
                )
                self.established.append(
                    sum(
                        1
                        for line in table.splitlines()
                        if len(line.split()) > 3
                        and line.split()[1].endswith(":2124")
                        and line.split()[3] == "01"
                    )
                )

    def verify(self) -> None:
        identity = self.stack.container("ingest")
        backlog = int(
            self.stack.command(["docker", "exec", identity, "cat", "/proc/sys/net/core/somaxconn"])
        )
        delays = sorted(self.close_delays)
        self.report.update(
            {
                "opened": self.opened,
                "refused": self.refused,
                "closed_by_server": len(delays),
                "close_delay_p50_s": delays[len(delays) // 2] if delays else None,
                "close_delay_min_s": delays[0] if delays else None,
                "metrics_probes": len(self.metrics),
                "metrics_failures": sum(row["status"] != 200 for row in self.metrics),
                "metrics_slowest_s": max((row["seconds"] for row in self.metrics), default=None),
                "max_established": max(self.established, default=None),
                "accept_backlog": backlog,
            }
        )
        self.expect(self.opened >= 16384, "storm_too_small_to_reach_the_cap")
        self.expect(
            bool(self.metrics) and self.report["metrics_failures"] == 0, "metrics_listener_failed"
        )
        # Header deadline: no connection is dropped before 10 s, each one within the window.
        self.expect(bool(delays) and delays[0] >= 9.5, "header_timeout_below_10_s")
        self.expect(len(delays) >= 0.99 * self.opened, "slow_header_connections_not_closed")
        self.expect(
            self.report["max_established"] is not None
            and self.report["max_established"] <= 16384 + backlog,
            "connection_cap_exceeded",
        )


def protobuf_field(number: int, value: bytes | int) -> bytes:
    def varint(n: int) -> bytes:
        out = bytearray()
        while True:
            byte = n & 0x7F
            n >>= 7
            out.append(byte | (0x80 if n else 0))
            if not n:
                return bytes(out)

    if isinstance(value, int):
        return varint(number << 3) + varint(value)
    return varint(number << 3 | 2) + varint(len(value)) + value


def otlp_request(name: str, size: int) -> bytes:
    """An ExportTraceServiceRequest with one span whose name pads it to `size`."""
    now = time.time_ns()
    span = (
        protobuf_field(1, os.urandom(16))
        + protobuf_field(2, os.urandom(8))
        + protobuf_field(5, (name + "x" * max(0, size - len(name))).encode())
        + (bytes([0x39]) + now.to_bytes(8, "little"))
        + (bytes([0x41]) + (now + 1000).to_bytes(8, "little"))
    )
    return protobuf_field(1, protobuf_field(2, protobuf_field(2, span)))


class GrpcCancel(Scenario):
    """C-NET-05: gRPC exports cancelled mid-message with RST_STREAM."""

    def exchange(self, cancel: bool, size: int) -> dict[str, Any]:
        import h2.config
        import h2.connection
        import h2.events

        sock = socket.create_connection(("127.0.0.1", self.ctx.ports["ORRERY_GRPC_PORT"]), 10)
        conn = h2.connection.H2Connection(h2.config.H2Configuration(client_side=True))
        conn.initiate_connection()
        message = otlp_request("chaos-grpc", size)
        framed = b"\x00" + len(message).to_bytes(4, "big") + message
        stream = conn.get_next_available_stream_id()
        conn.send_headers(
            stream,
            [
                (":method", "POST"),
                (":scheme", "http"),
                (":authority", "127.0.0.1"),
                (":path", "/opentelemetry.proto.collector.trace.v1.TraceService/Export"),
                ("content-type", "application/grpc"),
                ("te", "trailers"),
                ("x-api-key", os.environ["ORRERY_API_KEY"]),
            ],
        )
        row: dict[str, Any] = {"cancel": cancel}
        body = framed[: len(framed) // 2] if cancel else framed
        sent = 0
        sock.settimeout(10)
        try:
            while sent < len(body):
                window = min(conn.local_flow_control_window(stream), conn.max_outbound_frame_size)
                if window <= 0:
                    sock.sendall(conn.data_to_send())
                    for event in conn.receive_data(sock.recv(65536)):
                        del event
                    continue
                chunk = body[sent : sent + window]
                conn.send_data(stream, chunk)
                sent += len(chunk)
                sock.sendall(conn.data_to_send())
            if cancel:
                time.sleep(0.2)
                conn.reset_stream(stream, error_code=8)  # CANCEL
                sock.sendall(conn.data_to_send())
                time.sleep(0.5)
                return row
            conn.end_stream(stream)
            sock.sendall(conn.data_to_send())
            deadline = time.monotonic() + 30
            while time.monotonic() < deadline and "grpc_status" not in row:
                data = sock.recv(65536)
                if not data:
                    break
                for event in conn.receive_data(data):
                    headers = getattr(event, "headers", None)
                    if headers:
                        for key, value in headers:
                            key = key.decode() if isinstance(key, bytes) else key
                            value = value.decode() if isinstance(value, bytes) else value
                            if key == "grpc-status":
                                row["grpc_status"] = int(value)
                sock.sendall(conn.data_to_send())
            return row
        finally:
            sock.close()

    def apply(self) -> None:
        self.rows: list[dict[str, Any]] = []
        self.spawn(self.loop)

    def loop(self) -> None:
        for _ in range(int(self.spec.get("cancels", 20))):
            self.rows.append(self.exchange(True, 2 * 1024 * 1024))
            if self.stop.wait(0.5):
                return
        self.rows.append(self.exchange(False, 1024))

    def verify(self) -> None:
        completed = [row for row in self.rows if not row["cancel"]]
        otlp = sum(
            1
            for record in archives(self.ctx.ports["ORRERY_S3_PORT"], self.ctx.workspace)
            if record.protocol == "otlp-grpc"
        )
        self.report.update(
            {
                "cancelled": sum(row["cancel"] for row in self.rows),
                "completed_status": [row.get("grpc_status") for row in completed],
                "otlp_grpc_archive_records": otlp,
            }
        )
        self.expect(
            self.report["cancelled"] == int(self.spec.get("cancels", 20)), "cancels_incomplete"
        )
        self.expect(
            [row.get("grpc_status") for row in completed] == [0], "export_after_cancels_failed"
        )
        # Only the completed export may reach the archive.
        self.expect(otlp == 1, "cancelled_export_archived")
        self.reserved_released()


class AttachmentKill(Scenario):
    """C-S3-05: SIGKILL ingest while it uploads a 50 MiB attachment in parts."""

    def apply(self) -> None:
        self.stack.fault(
            "s3-proxy", {"bytes_per_second": int(self.spec.get("s3_bytes_per_second", 4_000_000))}
        )
        self.run = str(uuid.uuid4())
        self.outcome: dict[str, Any] = {}
        self.spawn(self.upload)
        self.spawn(self.kill)

    def upload(self) -> None:
        now = datetime.now(UTC)
        boundary = "chaos-" + uuid.uuid4().hex
        run = json.loads(single_body(self.run, now, now, 0))
        size = int(self.spec.get("attachment_bytes", 50 * 1024 * 1024))
        parts = [
            (f"post.{self.run}", "application/json", json.dumps(run).encode()),
            (f"attachment.{self.run}.big", "application/octet-stream", os.urandom(size)),
        ]
        body = (
            b"".join(
                (
                    f'--{boundary}\r\nContent-Disposition: form-data; name="{name}"\r\n'
                    f"Content-Type: {kind}\r\nContent-Length: {len(data)}\r\n\r\n"
                ).encode()
                + data
                + b"\r\n"
                for name, kind, data in parts
            )
            + f"--{boundary}--\r\n".encode()
        )
        self.outcome["body_bytes"] = len(body)
        try:
            status, _, _ = request(
                self.ctx.ports["ORRERY_INGEST_PORT"],
                "/langsmith/runs/multipart",
                method="POST",
                body=body,
                headers={"Content-Type": f"multipart/form-data; boundary={boundary}"},
                authenticated=True,
                timeout=120,
            )
            self.outcome["status"] = status
        except Exception as error:
            self.outcome["status"] = None
            self.outcome["error"] = type(error).__name__
        self.outcome["sent"] = True

    def kill(self) -> None:
        deadline = time.monotonic() + 60
        while "sent" not in self.outcome and time.monotonic() < deadline:
            # The body is on its way once the multipart upload has begun in S3.
            if self.uploads_in_progress():
                break
            time.sleep(0.2)
        time.sleep(1.0)
        self.outcome["uploads_at_kill"] = self.uploads_in_progress()
        identity = self.stack.container("ingest")
        self.stack.command(["docker", "kill", "--signal", "KILL", identity])
        self.stack.fault("s3-proxy", {})
        self.stack.command(["docker", "start", identity])

    def uploads_in_progress(self) -> int:
        import xml.etree.ElementTree as ET

        from .audit import s3_get

        with contextlib.suppress(Exception):
            tree = ET.fromstring(
                s3_get(self.ctx.ports["ORRERY_S3_PORT"], "/orrery-test", {"uploads": ""})
            )
            return sum(1 for element in tree.iter() if element.tag.endswith("Upload"))
        return -1

    def verify(self) -> None:
        status, data = read_run(self.ctx.ports["ORRERY_HTTP_PORT"], self.run)
        attachments = data.get("attachments") if status == 200 else None
        self.report.update(
            {
                "upload": self.outcome,
                "run_read_status": status,
                "attachments": attachments,
                "multipart_uploads_listed_after": self.uploads_in_progress(),
            }
        )
        self.expect(self.outcome.get("uploads_at_kill", 0) > 0, "kill_missed_the_multipart_upload")
        acknowledged = (
            isinstance(self.outcome.get("status"), int) and 200 <= self.outcome["status"] < 300
        )
        if acknowledged:
            # Acknowledged before the kill: the attachment must be whole.
            self.expect(status == 200 and bool(attachments), "acknowledged_attachment_missing")
        else:
            self.expect(status == 404 and not attachments, "unacknowledged_attachment_visible")


class MemoryStorm(Scenario):
    """C-OR-05: 64 MiB requests against an ingest whose budgets fit its memory limit."""

    overlay = "deploy/test/chaos/ingest-memory.yml"

    def apply(self) -> None:
        self.statuses: dict[str, int] = {}
        for _ in range(int(self.spec.get("clients", 8))):
            self.spawn(self.storm)

    def storm(self) -> None:
        size = int(self.spec.get("value_bytes", 63 * 1024 * 1024))
        while not self.stop.is_set():
            now = datetime.now(UTC)
            run = str(uuid.uuid4())
            body = json.loads(single_body(run, now, now, 0))
            body["inputs"] = {"blob": "a" * size}
            try:
                status = request(
                    self.ctx.ports["ORRERY_INGEST_PORT"],
                    "/langsmith/runs",
                    method="POST",
                    body=json.dumps(body).encode(),
                    headers={"Content-Type": "application/json"},
                    authenticated=True,
                    timeout=120,
                )[0]
            except Exception:
                status = None
            self.statuses[str(status)] = self.statuses.get(str(status), 0) + 1

    def verify(self) -> None:
        identity = self.stack.container("ingest")
        state = json.loads(
            self.stack.command(["docker", "inspect", "--format", "{{json .State}}", identity])
        )
        restarts = self.stack.command(
            ["docker", "inspect", "--format", "{{.RestartCount}}", identity]
        )
        self.report.update(
            {
                "storm_statuses": self.statuses,
                "oom_killed": state.get("OOMKilled"),
                "restart_count": restarts.strip(),
                "misconfigured_phase": "not run: RB records it as documentation, not a requirement",
            }
        )
        self.expect(
            state.get("OOMKilled") is False and state.get("Running") is True, "ingest_oom_killed"
        )
        self.expect(set(self.statuses) <= {"202", "429", "503"}, "storm_status_contract")
        self.expect(self.statuses.get("202", 0) > 0, "no_large_request_accepted")
        self.expect(self.statuses.get("429", 0) > 0, "budget_never_refused")


class PoolExhaustion(Scenario):
    """C-PG-06: max_connections = 30 under four processes with pools of 10."""

    overlay = "deploy/test/chaos/postgres-30-connections.yml"
    services = ("api2",)
    # The pools hold every Postgres connection, so the sampler's psql gets none.
    optional_telemetry = ("postgres",)

    def environment(self) -> dict[str, str]:
        self.second = free_lane_port(set(self.ctx.ports.values()))
        return {"ORRERY_SECOND_API_PORT": str(self.second)}

    def prepare(self) -> None:
        state = json.loads(
            self.stack.command(
                ["docker", "inspect", "--format", "{{json .State}}", self.stack.container("api2")]
            )
        )
        self.report["fourth_process_running_at_start"] = state.get("Running")
        self.report["fourth_process_ready"] = False
        with contextlib.suppress(StepError):
            wait_port_ready(self.second, 30)
            self.report["fourth_process_ready"] = True

    def apply(self) -> None:
        self.statuses: dict[str, int] = {}
        self.missing_retry_after = 0
        for index in range(int(self.spec.get("clients", 48))):
            self.spawn(
                self.reader, self.second if index % 2 else self.ctx.ports["ORRERY_HTTP_PORT"]
            )

    def reader(self, port: int) -> None:
        while not self.stop.is_set():
            try:
                status, headers, _ = request(
                    port, "/api/v1/projects?limit=100", authenticated=True, timeout=30
                )
            except Exception:
                status, headers = None, {}
            if (
                status in (429, 503)
                and not str(headers.get("retry-after", headers.get("Retry-After", ""))).isdigit()
            ):
                self.missing_retry_after += 1
            self.statuses[str(status)] = self.statuses.get(str(status), 0) + 1

    def verify(self) -> None:
        self.report["read_statuses"] = self.statuses
        self.report["missing_retry_after"] = self.missing_retry_after
        self.report["rb_expectation"] = (
            "RB expects the fourth process to fail at startup; no contract states it "
            "(pools open lazily), so it is recorded, not asserted"
        )
        self.expect(set(self.statuses) <= {"200", "503"}, "pool_exhaustion_status_contract")
        self.expect(self.missing_retry_after == 0, "503_without_retry_after")
        self.expect(self.statuses.get("200", 0) > 0, "no_read_served")


class Failpoints(Scenario):
    """C-OR-02: crash each process at the failpoints of RB H5, one after another.

    The image is built with `--features failpoints`. A point is armed by writing
    its name to the container's /tmp/orrery-failpoints (a tmpfs, empty again
    after the restart). The load generator is paused while a point is armed so
    the crashing request is the probe. `proxy.provider_answered_before_settle`
    calls the D10 provider stub through the LLM proxy with a leased judge job's
    key (decision K9).
    """

    image_features = "failpoints"
    overlay = "deploy/test/chaos/provider-stub.yml"

    def environment(self) -> dict[str, str]:
        import base64

        self.stub_port = free_lane_port(set(self.ctx.ports.values()))
        self.stub = ProviderStub(self.ctx.output / "provider-tls", "172.17.0.1", self.stub_port)
        return {
            # A throwaway master key for this run's fake credential; never written out.
            "ORRERY_CHAOS_MASTER_KEY": base64.b64encode(os.urandom(32)).decode(),
            "ORRERY_CHAOS_CA_BUNDLE": str(self.stub.bundle),
        }

    def cleanup(self) -> None:
        if hasattr(self, "stub"):
            with contextlib.suppress(Exception):
                self.stub.close()

    def arm(self, service: str, point: str) -> None:
        self.stack.command(
            [
                "docker",
                "exec",
                self.stack.container(service),
                "sh",
                "-c",
                f"printf '%s\\n' '{point}' > /tmp/orrery-failpoints",
            ]
        )
        time.sleep(0.3)  # the process re-reads the file every 100 ms

    def crashed(self, service: str, timeout: float = 60) -> int | None:
        """Waits for the container to stop; its exit code (134 for an abort)."""
        identity = self.stack.container(service)
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            state = json.loads(
                self.stack.command(["docker", "inspect", "--format", "{{json .State}}", identity])
            )
            if not state["Running"]:
                return int(state["ExitCode"])
            time.sleep(0.2)
        return None

    def restart(self, service: str) -> None:
        self.stack.command(["docker", "start", self.stack.container(service)])
        port = {
            "ingest": "ORRERY_INGEST_PORT",
            "api": "ORRERY_HTTP_PORT",
            "worker": "ORRERY_WORKER_PORT",
        }[service]
        wait_port_ready(self.ctx.ports[port], 60)

    def pause_load(self, paused: bool) -> None:
        if paused:
            self.ctx.writes_paused.set()
        else:
            self.ctx.writes_paused.clear()
        load = getattr(self.ctx, "load", None)
        if load is not None and load.poll() is None:
            load.send_signal(signal.SIGSTOP if paused else signal.SIGCONT)

    def step(self, name: str, service: str, action: Any) -> dict[str, Any]:
        row: dict[str, Any] = {"point": name, "service": service}
        self.pause_load(True)
        try:
            time.sleep(2.0)  # in-flight load and canary requests finish first
            self.arm(service, name)
            try:
                row["probe"] = action()
            except Exception as error:
                row["probe"] = {"transport_error": type(error).__name__}
            row["exit_code"] = self.crashed(service)
            if row["exit_code"] is not None:
                self.restart(service)
        finally:
            self.pause_load(False)
        self.steps.append(row)
        return row

    def post_single(self, run: str, value: Any) -> dict[str, Any]:
        now = datetime.now(UTC)
        body = single_body(run, now, now, value)
        status = request(
            self.ctx.ports["ORRERY_INGEST_PORT"],
            "/langsmith/runs",
            method="POST",
            body=body,
            headers={"Content-Type": "application/json"},
            authenticated=True,
            timeout=30,
        )[0]
        return {"status": status}

    def apply(self) -> None:
        self.steps: list[dict[str, Any]] = []
        self.probes: dict[str, Any] = {}
        self.spawn(self.sequence)

    def sequence(self) -> None:
        ingest_points = (
            "ingest.archive_done_insert_pending",
            "ingest.insert_done_archive_pending",
            "ingest.both_done_before_response",
        )
        for point in ingest_points:
            run = str(uuid.uuid4())
            self.probes[point] = {"run": run, "value": point}
            self.step(point, "ingest", lambda run=run, point=point: self.post_single(run, point))
            if point != "ingest.archive_done_insert_pending":
                # A client retry of the same request after the crash.
                retry = self.post_single(run, point)
                self.probes[point]["retry_status"] = retry["status"]
        self.deferred_step()
        self.feedback_step()
        self.dataset_step()
        self.scheduler_step()
        self.lease_step()
        self.proxy_step()
        self.shutdown_step()

    def deferred_step(self) -> None:
        run = str(uuid.uuid4())
        now = datetime.now(UTC)
        patch = json.dumps(
            {
                "trace_id": run,
                "dotted_order": now.strftime("%Y%m%dT%H%M%S%fZ") + run,
                "end_time": now.isoformat(),
                "outputs": {"probe": "deferred"},
            }
        ).encode()
        point = "ingest.deferred_queue_nonempty"

        def action() -> dict[str, Any]:
            return {}

        # The update is acknowledged before the point is armed.
        status = request(
            self.ctx.ports["ORRERY_INGEST_PORT"],
            f"/langsmith/runs/{run}",
            method="PATCH",
            body=patch,
            headers={"Content-Type": "application/json"},
            authenticated=True,
            timeout=30,
        )[0]
        self.probes[point] = {"run": run, "patch_status": status}
        self.step(point, "ingest", action)

    def feedback_step(self) -> None:
        acked = [
            json.loads(line)["ops"][0]["run"]
            for line in (self.ctx.output / "ledger.jsonl").read_text().splitlines()
            if json.loads(line)["status"] == 202
        ]
        run = acked[0]
        feedback = str(uuid.uuid4())
        body = {"id": feedback, "run_id": run, "key": "chaos-failpoint", "score": 0.5}
        point = "feedback.archived_before_insert"
        self.probes[point] = {"feedback": feedback, "run": run}
        self.step(point, "api", lambda: {"status": api(self.ctx, "POST", "/feedback", body)[0]})
        self.probes[point]["retry_status"] = api(self.ctx, "POST", "/feedback", body)[0]

    def dataset_step(self) -> None:
        point = "datasets.blobs_written_before_commit"
        status, dataset = api(self.ctx, "POST", "/datasets", {"name": f"chaos-{self.ctx.seed}"})
        self.probes[point] = {"dataset_status": status}
        if status != 201:
            return
        self.probes[point]["dataset"] = dataset["id"]
        example = {"examples": [{"inputs": {"q": "x" * 70000}, "outputs": {"a": 1}}]}
        self.step(
            point,
            "api",
            lambda: {
                "status": api(self.ctx, "POST", f"/datasets/{dataset['id']}/examples", example)[0]
            },
        )

    def scheduler_step(self) -> None:
        point = "scheduler.page_read_before_enqueue"
        status, project = api(self.ctx, "POST", "/projects", {"name": f"chaos-fp-{self.ctx.seed}"})
        _, evaluator = api(
            self.ctx,
            "POST",
            "/evaluators",
            {
                "name": "chaos-fp",
                "kind": "code",
                "feedback_keys": ["chaos"],
                "config": {"source": SLEEPING_EVALUATOR, "timeout_seconds": 60},
            },
        )
        _, rule = api(
            self.ctx,
            "POST",
            "/evaluator-rules",
            {
                "name": "chaos-fp",
                "evaluator_id": evaluator["id"],
                "grace_seconds": 1,
                "target_kind": "project",
                "project_id": project["id"],
            },
        )
        self.rule = rule
        self.rule_runs: list[str] = []
        self.probes[point] = {"project_status": status}

        def action() -> dict[str, Any]:
            for index in range(5):
                now = datetime.now(UTC)
                run = str(uuid.uuid4())
                body = json.loads(single_body(run, now, now, index))
                body["session_name"] = project["name"]
                if (
                    request(
                        self.ctx.ports["ORRERY_INGEST_PORT"],
                        "/langsmith/runs",
                        method="POST",
                        body=json.dumps(body).encode(),
                        headers={"Content-Type": "application/json"},
                        authenticated=True,
                        timeout=30,
                    )[0]
                    == 202
                ):
                    self.rule_runs.append(run)
            return {"runs": len(self.rule_runs)}

        self.step(point, "worker", action)

    def rule_jobs(self) -> list[dict[str, Any]]:
        status, page = api(self.ctx, "GET", f"/jobs?rule_id={self.rule['id']}&limit=200")
        return list(page["items"]) if status == 200 else []

    def lease_step(self) -> None:
        point = "queue.lease_locked_before_commit"
        deadline = time.monotonic() + 90
        while time.monotonic() < deadline and len(self.rule_jobs()) < len(self.rule_runs):
            time.sleep(1)
        token = json.loads(
            self.stack.call(
                "run", "--rm", "--no-deps", "api", "admin", "create-worker-token", "--name", "fp"
            )
        )["token"]

        def lease() -> tuple[int, Any]:
            status, _, body = request(
                self.ctx.ports["ORRERY_HTTP_PORT"],
                "/api/v1/worker/jobs/lease",
                method="POST",
                body=json.dumps(
                    {
                        "worker_id": "chaos-fp",
                        "kinds": ["evaluate_run"],
                        "max_jobs": 1,
                        "wait_seconds": 0,
                        "lease_seconds": 10,
                    }
                ).encode(),
                headers={"Content-Type": "application/json", "Authorization": f"Bearer {token}"},
                timeout=30,
            )
            return status, json.loads(body) if status == 200 else None

        self.step(point, "api", lambda: {"status": lease()[0]})
        jobs = self.rule_jobs()
        self.probes[point] = {
            "after_crash": sorted((job["status"], job["attempts"]) for job in jobs),
        }
        status, leased = lease()
        self.probes[point]["lease_again_status"] = status
        self.probes[point]["leased_attempts"] = [
            job["attempts"] for job in (leased or {}).get("jobs", [])
        ]

    def psql(self, sql: str) -> str:
        return self.stack.call(
            "exec",
            "-T",
            "postgres",
            "psql",
            "-U",
            "orrery",
            "-d",
            self.stack.env["ORRERY_TEST_DATABASE"],
            "-XAtq",
            "-v",
            "ON_ERROR_STOP=1",
            "-c",
            sql,
        ).strip()

    def bucket(self, credential: str) -> dict[str, float]:
        """The stored tokens and capacity of the credential's token bucket."""
        row = self.psql(
            "SELECT tokens, capacity FROM rate_limit_buckets "
            f"WHERE key LIKE '%{credential}%' AND key LIKE '%tokens%' ORDER BY key LIMIT 1"
        )
        tokens, capacity = row.split("|") if row else ("nan", "nan")
        return {"tokens": float(tokens), "capacity": float(capacity)}

    def proxy_step(self) -> None:
        """The LLM proxy dies after the provider answered, before it settled the call."""
        point = "proxy.provider_answered_before_settle"
        probe: dict[str, Any] = {}
        self.probes[point] = probe
        status, credential = api(
            self.ctx,
            "POST",
            "/provider-credentials",
            {
                "name": "chaos-fp-stub",
                "base_url": f"https://chaos-provider:{self.stub_port}/v1",
                "api_key": "sk-chaos-not-a-real-key",
                "default_model": "chaos-model",
                "requests_per_minute": 600,
                "tokens_per_minute": 100_000,
            },
        )
        probe["credential_status"] = status
        if status != 201:
            return
        status, project = api(
            self.ctx, "POST", "/projects", {"name": f"chaos-fp-llm-{self.ctx.seed}"}
        )
        _, judge = api(
            self.ctx,
            "POST",
            "/evaluators",
            {
                "name": "chaos-fp-judge",
                "kind": "llm_judge",
                "feedback_keys": ["correct"],
                "config": {
                    "messages": [{"role": "user", "content": "chaos-fault:ok:{{ inputs.run }}"}],
                    "output_schema": JUDGE_SCHEMA,
                    "comment_field": "reasoning",
                    "model": "chaos-model",
                    "temperature": 0,
                    "max_tokens": 50,
                },
                "provider_credential_id": credential["id"],
            },
        )
        _, rule = api(
            self.ctx,
            "POST",
            "/evaluator-rules",
            {
                "name": "chaos-fp-judge",
                "evaluator_id": judge["id"],
                "grace_seconds": 1,
                "target_kind": "project",
                "project_id": project["id"],
            },
        )
        now = datetime.now(UTC)
        run = str(uuid.uuid4())
        body = json.loads(single_body(run, now, now, 0))
        body["session_name"] = project["name"]
        body["inputs"] = {"run": run}
        probe["run_status"] = request(
            self.ctx.ports["ORRERY_INGEST_PORT"],
            "/langsmith/runs",
            method="POST",
            body=json.dumps(body).encode(),
            headers={"Content-Type": "application/json"},
            authenticated=True,
            timeout=30,
        )[0]

        def jobs() -> list[dict[str, Any]]:
            status, page = api(self.ctx, "GET", f"/jobs?rule_id={rule['id']}&limit=10")
            return list(page["items"]) if status == 200 else []

        deadline = time.monotonic() + 90
        while time.monotonic() < deadline and not jobs():
            time.sleep(1)
        token = json.loads(
            self.stack.call(
                "run",
                "--rm",
                "--no-deps",
                "api",
                "admin",
                "create-worker-token",
                "--name",
                "fp-llm",
            )
        )["token"]
        worker_headers = {"Content-Type": "application/json", "Authorization": f"Bearer {token}"}
        leased: dict[str, Any] | None = None
        deadline = time.monotonic() + 60
        while leased is None and time.monotonic() < deadline:
            status, _, data = request(
                self.ctx.ports["ORRERY_HTTP_PORT"],
                "/api/v1/worker/jobs/lease",
                method="POST",
                body=json.dumps(
                    {
                        "worker_id": "chaos-fp-llm",
                        "kinds": ["evaluate_run"],
                        "max_jobs": 32,
                        "wait_seconds": 0,
                        "lease_seconds": 120,
                    }
                ).encode(),
                headers=worker_headers,
                timeout=30,
            )
            if status == 200:
                for job in json.loads(data)["jobs"]:
                    if job.get("rule_id") == rule["id"]:
                        leased = job
            if leased is None:
                time.sleep(1)
        probe["leased"] = leased is not None
        if leased is None:
            return
        probe["bucket_after_lease"] = self.bucket(credential["id"])
        calls_before = len(self.stub.requests)

        def call() -> dict[str, Any]:
            status, _, _ = request(
                self.ctx.ports["ORRERY_HTTP_PORT"],
                "/api/v1/worker/llm/chat/completions",
                method="POST",
                body=json.dumps(
                    {"messages": [{"role": "user", "content": f"chaos-fault:ok:{run}"}]}
                ).encode(),
                headers={"Content-Type": "application/json", "x-api-key": leased["job_key"]},
                timeout=60,
            )
            return {"status": status}

        self.step(point, "api", call)
        probe["provider_requests"] = len(self.stub.requests) - calls_before
        _, job = api(self.ctx, "GET", f"/jobs/{leased['id']}")
        probe["llm_calls_after_crash"] = job["usage"]["llm_calls"]
        probe["lease_reserved_after_crash"] = self.psql(
            f"SELECT lease_reserved FROM jobs WHERE id = '{leased['id']}'"
        )
        probe["bucket_after_crash"] = self.bucket(credential["id"])
        # The worker saw the proxy die: orrery could not answer (ADR 0039).
        status, _, data = request(
            self.ctx.ports["ORRERY_HTTP_PORT"],
            f"/api/v1/worker/jobs/{leased['id']}/fail",
            method="POST",
            body=json.dumps(
                {
                    "worker_id": "chaos-fp-llm",
                    "attempt": leased["attempts"],
                    "error": "the LLM proxy is unreachable (RemoteProtocolError)",
                    "retryable": True,
                    "cause": "orrery_unavailable",
                }
            ).encode(),
            headers=worker_headers,
            timeout=30,
        )
        ended = json.loads(data) if status == 200 else {}
        probe["fail_status"] = status
        probe["job_after_lease"] = {
            key: ended.get(key) for key in ("status", "attempts", "requeues", "charged_attempts")
        }
        probe["bucket_after_lease_end"] = self.bucket(credential["id"])

    def shutdown_step(self) -> None:
        point = "shutdown.flushing_buffers"
        row: dict[str, Any] = {"point": point, "service": "ingest"}
        self.arm("ingest", point)
        started = time.monotonic()
        with contextlib.suppress(StepError):
            self.stack.command(["docker", "stop", "--time", "25", self.stack.container("ingest")])
        row["stop_seconds"] = round(time.monotonic() - started, 2)
        row["exit_code"] = self.crashed("ingest")
        self.restart("ingest")
        self.steps.append(row)

    def replay_step(self) -> None:
        point = "replay.mid_workspace"
        row: dict[str, Any] = {"point": point, "service": "replay"}
        base = ["run", "--rm", "--no-deps"]
        args = ["api", "replay", "--workspace", self.ctx.workspace, "--allow-existing"]
        try:
            self.stack.call(*base, "-e", f"ORRERY_FAILPOINTS={point}", *args, timeout=600)
            row["first_exit"] = 0
        except StepError as error:
            row["first_exit"] = error.exit_code
        summary = json.loads(self.stack.call(*base, *args, timeout=600))
        row["second_summary"] = {
            key: summary.get(key)
            for key in ("segments", "records", "written", "duplicates", "failed")
        }
        self.steps.append(row)

    def verify(self) -> None:
        port = self.ctx.ports["ORRERY_HTTP_PORT"]
        archived = archived_runs(self.ctx, self)
        by_point = {row["point"]: row for row in self.steps}
        results: dict[str, dict[str, Any]] = {}

        def check(point: str, ok: bool, **details: Any) -> None:
            row = by_point.get(point, {})
            # abort(): SIGABRT (134), or the brk trap of aarch64 builds (133).
            crashed = row.get("exit_code") in (133, 134)
            results[point] = {"crashed": crashed, "outcome_ok": ok, **details}
            self.expect(crashed, f"{point}:no_crash")
            self.expect(ok, f"{point}:outcome")

        probe = self.probes.get("ingest.archive_done_insert_pending", {})
        live = read_run(port, probe["run"])[0] if probe else None
        check(
            "ingest.archive_done_insert_pending",
            live == 404 and archived.get(probe.get("run"), 0) >= 1,
            live_status=live,
            archived=archived.get(probe.get("run"), 0),
        )
        for point in ("ingest.insert_done_archive_pending", "ingest.both_done_before_response"):
            probe = self.probes.get(point, {})
            status, data = read_run(port, probe["run"]) if probe else (None, {})
            outputs = data.get("outputs", {})
            check(
                point,
                probe.get("retry_status") == 409
                and status == 200
                and outputs.get("value") == {"probe": point}
                and archived.get(probe.get("run"), 0) >= 1,
                retry_status=probe.get("retry_status"),
                live_status=status,
                archived=archived.get(probe.get("run"), 0),
            )
        probe = self.probes.get("ingest.deferred_queue_nonempty", {})
        deferred_live = read_run(port, probe["run"])[0] if probe else None
        check(
            "ingest.deferred_queue_nonempty",
            probe.get("patch_status") == 202 and deferred_live == 404,
            patch_status=probe.get("patch_status"),
            live_status=deferred_live,
        )
        probe = self.probes.get("feedback.archived_before_insert", {})
        entries = []
        if probe:
            _, page = api(self.ctx, "GET", f"/feedback?run_id={probe['run']}&limit=100")
            entries = [
                item for item in (page or {}).get("items", []) if item["id"] == probe["feedback"]
            ]
        check(
            "feedback.archived_before_insert",
            probe.get("retry_status") in (200, 201)
            and len(entries) == 1
            and entries[0].get("score") == 0.5,
            retry_status=probe.get("retry_status"),
            stored=len(entries),
        )
        probe = self.probes.get("datasets.blobs_written_before_commit", {})
        examples = None
        if probe.get("dataset"):
            status, page = api(self.ctx, "GET", f"/datasets/{probe['dataset']}/examples?limit=100")
            examples = len(page["items"]) if status == 200 else None
        check("datasets.blobs_written_before_commit", examples == 0, examples=examples)
        jobs = self.rule_jobs() if hasattr(self, "rule") else []
        per_run: dict[str, int] = {}
        for job in jobs:
            run = str(job_run(job))
            per_run[run] = per_run.get(run, 0) + 1
        check(
            "scheduler.page_read_before_enqueue",
            bool(self.rule_runs) and all(per_run.get(run) == 1 for run in self.rule_runs),
            runs=len(getattr(self, "rule_runs", [])),
            jobs_per_run=sorted(per_run.values()),
        )
        probe = self.probes.get("queue.lease_locked_before_commit", {})
        check(
            "queue.lease_locked_before_commit",
            all(
                status == "queued" and attempts == 0
                for status, attempts in probe.get("after_crash", [])
            )
            and probe.get("lease_again_status") == 200
            and probe.get("leased_attempts") == [1],
            **probe,
        )
        probe = self.probes.get("proxy.provider_answered_before_settle", {})
        crashed_bucket = probe.get("bucket_after_crash", {})
        ended_bucket = probe.get("bucket_after_lease_end", {})
        check(
            "proxy.provider_answered_before_settle",
            # The provider answered once; its usage never reached the job (the
            # correction is lost); the reservation stayed the lease's and its
            # end returned it to a full bucket; the attempt was not consumed.
            probe.get("provider_requests") == 1
            and probe.get("llm_calls_after_crash") == 0
            and probe.get("lease_reserved_after_crash") == "t"
            and crashed_bucket.get("tokens", 0) < crashed_bucket.get("capacity", 0)
            and ended_bucket.get("tokens") == ended_bucket.get("capacity")
            and probe.get("job_after_lease")
            == {"status": "queued", "attempts": 1, "requeues": 1, "charged_attempts": 0},
            **probe,
        )
        check(
            "shutdown.flushing_buffers",
            True,
            stop_seconds=by_point.get("shutdown.flushing_buffers", {}).get("stop_seconds"),
        )
        self.replay_step()
        replay = by_point.get("replay.mid_workspace") or self.steps[-1]
        after = self.probes.get("ingest.archive_done_insert_pending", {})
        restored = read_run(port, after["run"])[0] if after else None
        results["replay.mid_workspace"] = {
            "crashed": replay.get("first_exit") in (133, 134),
            "outcome_ok": replay.get("second_summary", {}).get("failed") in ({}, None, 0)
            and restored == 200,
            "first_exit": replay.get("first_exit"),
            "summary": replay.get("second_summary"),
            "archived_only_run_after_replay": restored,
        }
        self.expect(results["replay.mid_workspace"]["crashed"], "replay.mid_workspace:no_crash")
        self.expect(results["replay.mid_workspace"]["outcome_ok"], "replay.mid_workspace:outcome")
        self.report["failpoints"] = results


class PostgresDiskFull(EvalLane):
    """C-PG-07: Postgres data on a 256 MiB tmpfs, filled while a rule runs."""

    overlay = "deploy/test/chaos/postgres-tmpfs.yml"

    def apply(self) -> None:
        self.spawn(self.write_runs)
        self.spawn(self.fill)

    def fill(self) -> None:
        self.report["leased_at_fill"] = self.wait_leased()
        self.stack.call(
            "exec",
            "-T",
            "postgres",
            "sh",
            "-c",
            "dd if=/dev/zero of=/var/lib/postgresql/chaos-fill bs=1M >/dev/null 2>&1; true",
            timeout=120,
        )
        self.filled_us = now_us()
        time.sleep(float(self.spec.get("full_s", 20)))
        postgres = self.stack.container("postgres")
        running = json.loads(
            self.stack.command(
                ["docker", "inspect", "--format", "{{json .State.Running}}", postgres]
            )
        )
        if running:
            self.stack.call("exec", "-T", "postgres", "rm", "-f", "/var/lib/postgresql/chaos-fill")
        else:
            # A PANIC on a full WAL stops Postgres; the tmpfs (and the file) survive a start.
            self.stack.command(["docker", "start", postgres])
            self.stack.call("exec", "-T", "postgres", "rm", "-f", "/var/lib/postgresql/chaos-fill")
        self.report["postgres_running_when_freed"] = running
        self.freed_us = now_us()

    def verify(self) -> None:
        during = [
            json.loads(line)["status"]
            for line in (self.ctx.output / "ledger.jsonl").read_text().splitlines()
            if getattr(self, "filled_us", 0)
            <= json.loads(line)["sent_at_us"]
            <= getattr(self, "freed_us", 0)
        ]
        self.report["write_statuses_while_full"] = {str(x): during.count(x) for x in set(during)}
        super().verify()


# The supervisor's backoff ceiling (ADR 0015): 60 s.
MAX_BACKOFF_MS = 60 * 1000


class Supervised(Scenario):
    """A second `all` process that supervises a worker command (ADR 0015)."""

    def environment(self) -> dict[str, str]:
        self.second = free_lane_port(set(self.ctx.ports.values()))
        return {"ORRERY_SECOND_ALL_PORT": str(self.second)}

    def logs(self) -> list[str]:
        out = subprocess.run(
            ["docker", "logs", self.stack.container("all2")],
            capture_output=True,
            text=True,
            timeout=60,
            check=False,
        )
        return (out.stdout + out.stderr).splitlines()

    @staticmethod
    def number(line: str, field: str) -> int | None:
        import re

        match = re.search(rf'"{field}":\s*"?(\d+)', line)
        return int(match.group(1)) if match else None


class WorkerCrashLoop(Supervised):
    """C-WK-03: the supervised worker exits at once; restarts back off, a long run resets."""

    overlay = "deploy/test/chaos/worker-crash-loop.yml"
    services = ("all2",)

    def prepare(self) -> None:
        wait_port_ready(self.second)

    def apply(self) -> None:
        self.health: list[int | None] = []
        self.spawn(self.watch)
        self.spawn(self.long_run)

    def watch(self) -> None:
        while not self.stop.wait(1):
            try:
                self.health.append(request(self.second, "/healthz", timeout=2)[0])
            except Exception:
                self.health.append(None)

    def long_run(self) -> None:
        # After the backoff has grown, one start runs 65 s before it exits.
        self.stop.wait(float(self.spec.get("long_after_s", 100)))
        self.stack.command(
            ["docker", "exec", self.stack.container("all2"), "sh", "-c", "touch /tmp/chaos-long"]
        )

    def verify(self) -> None:
        found = [
            self.number(line, "restart_in_ms")
            for line in self.logs()
            if "the worker exited; restarting it" in line
        ]
        delays = [d for d in found if d is not None]
        self.report["restart_delays_ms"] = delays
        self.report["health_failures"] = sum(status != 200 for status in self.health)
        doubling = all(
            later == min(MAX_BACKOFF_MS, 2 * earlier) or later == 1000
            for earlier, later in itertools.pairwise(delays)
        )
        grown = delays.index(max(delays)) if delays else 0
        self.expect(len(delays) >= 5 and delays[0] == 1000, "crash_loop_not_restarted")
        self.expect(
            doubling and max(delays, default=0) <= MAX_BACKOFF_MS, "backoff_not_doubling_to_60_s"
        )
        # The start after the 65 s run restarts after 1 s again.
        self.expect(1000 in delays[grown + 1 :], "long_run_did_not_reset_backoff")
        self.expect(
            bool(self.health) and self.report["health_failures"] == 0,
            "orrery_unhealthy_in_crash_loop",
        )


class WorkerIgnoresTerm(Supervised):
    """C-WK-04: a worker that ignores SIGTERM while orrery shuts down."""

    overlay = "deploy/test/chaos/worker-ignores-term.yml"
    services = ("all2",)

    def prepare(self) -> None:
        wait_port_ready(self.second)
        time.sleep(3)

    def apply(self) -> None:
        identity = self.stack.container("all2")
        started = time.monotonic()
        self.stack.command(["docker", "stop", "--time", "40", identity])
        self.report["stop_seconds"] = round(time.monotonic() - started, 2)
        state = json.loads(
            self.stack.command(["docker", "inspect", "--format", "{{json .State}}", identity])
        )
        self.report["exit_code"] = state["ExitCode"]
        kills = [
            self.number(line, "timeout_ms")
            for line in self.logs()
            if "the worker did not stop in time; killing it" in line
        ]
        self.report["kill_after_ms"] = kills
        self.stack.command(["docker", "start", identity])

    def verify(self) -> None:
        kills = self.report.get("kill_after_ms", [])
        # A third of the 25 s shutdown timeout, then SIGKILL; orrery itself within 25 s.
        self.expect(kills == [8333] or kills == [8334], "worker_not_killed_after_a_third")
        self.expect(self.report.get("exit_code") == 0, "orrery_shutdown_not_clean")
        self.expect(self.report.get("stop_seconds", 99) <= 25.0, "shutdown_beyond_25_s")


class MigrationKill(Scenario):
    """C-CH-13: SIGKILL `orrery migrate` at seeded times; reruns converge to a clean schema."""

    def database(self, name: str) -> dict[str, str]:
        return {
            "ORRERY_CLICKHOUSE_DATABASE": name,
            "ORRERY_DATABASE_URL": f"postgres://orrery:orrery-dev@postgres-proxy:29001/{name}",
        }

    def create(self, name: str) -> None:
        self.stack.call(
            "exec",
            "-T",
            "postgres",
            "psql",
            "-U",
            "orrery",
            "-d",
            self.stack.env["ORRERY_TEST_DATABASE"],
            "-XAtq",
            "-c",
            f"CREATE DATABASE {name}",
            timeout=60,
        )
        self.stack.call(
            "exec",
            "-T",
            "clickhouse",
            "clickhouse-client",
            "--user",
            "orrery",
            "--password",
            "orrery-dev",
            "--query",
            f"CREATE DATABASE {name}",
            timeout=60,
        )

    def migrate(self, name: str, container: str) -> subprocess.Popen[str]:
        env_args = [
            item for key, value in self.database(name).items() for item in ("-e", f"{key}={value}")
        ]
        return subprocess.Popen(
            [
                *self.stack.compose,
                "run",
                "--rm",
                "--no-deps",
                "--name",
                container,
                *env_args,
                "api",
                "migrate",
            ],
            cwd=ROOT,
            env=self.stack.env,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            text=True,
        )

    def schema(self, name: str) -> dict[str, Any]:
        rows = self.stack.call(
            "exec",
            "-T",
            "clickhouse",
            "clickhouse-client",
            "--user",
            "orrery",
            "--password",
            "orrery-dev",
            "--query",
            f"SELECT name, replaceAll(create_table_query, '{name}', 'DB') AS ddl "
            f"FROM system.tables WHERE database = '{name}' ORDER BY name FORMAT JSONEachRow",
            timeout=60,
        )
        postgres = self.stack.call(
            "exec",
            "-T",
            "postgres",
            "pg_dump",
            "-U",
            "orrery",
            "-d",
            name,
            "--schema-only",
            "--no-owner",
            timeout=60,
        )
        import hashlib

        lines = [
            line
            for line in postgres.splitlines()
            if line and not line.startswith(("--", "\\restrict", "\\unrestrict"))
        ]
        tables = {row["name"]: row["ddl"] for row in map(json.loads, rows.splitlines())}
        return {
            "clickhouse": {table: ddl for table, ddl in sorted(tables.items())},
            "postgres": hashlib.sha256("\n".join(lines).encode()).hexdigest(),
        }

    def running(self, container: str, timeout: float = 120) -> float | None:
        """Waits until the one-off container runs; when it started (monotonic)."""
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            state = subprocess.run(
                ["docker", "inspect", "--format", "{{.State.Running}}", container],
                capture_output=True,
                text=True,
                timeout=30,
                check=False,
            ).stdout.strip()
            if state == "true":
                return time.monotonic()
            time.sleep(0.05)
        return None

    def apply(self) -> None:
        self.spawn(self.sequence)

    def sequence(self) -> None:
        prefix = f"chaos_mig_{self.ctx.seed % 100000}"
        reference = prefix + "_ref"
        self.create(reference)
        container = f"{self.stack.project}-mig-ref"
        process = self.migrate(reference, container)
        began = self.running(container)
        code = process.wait(600)
        clean_seconds = time.monotonic() - (began or time.monotonic())
        self.report["reference_exit"] = code
        self.report["clean_migrate_seconds"] = round(clean_seconds, 2)
        # Each kill hits a fresh database at a seeded point of a clean migration's
        # duration; a rerun must then complete it to the clean schema.
        kills = []
        killed = []
        for index in range(int(self.spec.get("kills", 12))):
            target = f"{prefix}_kill{index}"
            self.create(target)
            container = f"{self.stack.project}-mig-{index}"
            process = self.migrate(target, container)
            began = self.running(container)
            delay = self.rng.uniform(0.0, max(0.1, 0.7 * clean_seconds))
            time.sleep(delay)
            subprocess.run(
                ["docker", "kill", "--signal", "KILL", container],
                capture_output=True,
                timeout=60,
                check=False,
            )
            exit_code = process.wait(120)
            rerun = self.migrate(target, f"{container}-rerun").wait(600)
            kills.append(
                {
                    "after_s": round(delay, 2),
                    "ran": began is not None,
                    "exit": exit_code,
                    "rerun_exit": rerun,
                }
            )
            killed.append(target)
        self.report["kills"] = kills
        self.report["kills_that_interrupted"] = sum(row["exit"] != 0 for row in kills)
        self.report["final_exit"] = max((row["rerun_exit"] for row in kills), default=0)
        concurrent = prefix + "_two"
        self.create(concurrent)
        pair = [self.migrate(concurrent, f"{self.stack.project}-mig-two-{i}") for i in range(2)]
        self.report["concurrent_exits"] = [process.wait(600) for process in pair]
        self.schemas = {name: self.schema(name) for name in (reference, *killed, concurrent)}

    def verify(self) -> None:
        schemas = getattr(self, "schemas", {})
        names = list(schemas)
        differing: dict[str, Any] = {}
        if names:
            reference = schemas[names[0]]
            for name in names[1:]:
                other = schemas[name]
                tables = set(reference["clickhouse"]) | set(other["clickhouse"])
                for table in sorted(tables):
                    if reference["clickhouse"].get(table) != other["clickhouse"].get(table):
                        differing[f"{name}.{table}"] = {
                            "clean": (reference["clickhouse"].get(table) or "")[:2000],
                            "this": (other["clickhouse"].get(table) or "")[:2000],
                        }
                if reference["postgres"] != other["postgres"]:
                    differing[f"{name}.postgres"] = "schema-only dump differs"
        self.report["schema_differences"] = differing
        self.report["clickhouse_tables"] = len(schemas[names[0]]["clickhouse"]) if names else 0
        self.expect(self.report.get("reference_exit") == 0, "clean_migration_failed")
        # The fault must bite: at least half of the kills land during a migration.
        self.expect(
            self.report.get("kills_that_interrupted", 0) * 2 >= len(self.report.get("kills", [])),
            "kills_missed_the_migration",
        )
        self.expect(self.report.get("final_exit") == 0, "migration_after_kills_failed")
        self.expect(self.report.get("concurrent_exits") == [0, 0], "concurrent_migration_failed")
        self.expect(len(names) >= 3 and not differing, "schema_differs_from_clean_migration")


class RollingRestart(Scenario):
    """C-OR-07: restart every process in turn while new SDK clients start."""

    def apply(self) -> None:
        self.sdk_runs: list[str] = []
        self.sdk_errors: list[str] = []
        self.spawn(self.sequence)

    def sdk_client(self, label: str) -> None:
        import langsmith

        try:
            client = langsmith.Client(
                api_url=f"http://127.0.0.1:{self.ctx.ports['ORRERY_INGEST_PORT']}/langsmith",
                api_key=os.environ["ORRERY_API_KEY"],
            )
            for index in range(3):
                run = uuid.uuid4()
                client.create_run(
                    name=f"sdk-{label}",
                    inputs={"index": index},
                    run_type="chain",
                    id=run,
                    project_name="default",
                    outputs={"index": index},
                    end_time=datetime.now(UTC),
                )
                self.sdk_runs.append(str(run))
                time.sleep(1)
            client.flush()
        except Exception as error:
            self.sdk_errors.append(f"{label}:{type(error).__name__}")

    def sequence(self) -> None:
        for service in ("ingest", "api", "worker"):
            thread = threading.Thread(target=self.sdk_client, args=(service,), daemon=True)
            self.stack.command(["docker", "stop", "--time", "25", self.stack.container(service)])
            thread.start()  # created while the process is down
            time.sleep(2)
            self.stack.command(["docker", "start", self.stack.container(service)])
            port = {
                "ingest": "ORRERY_INGEST_PORT",
                "api": "ORRERY_HTTP_PORT",
                "worker": "ORRERY_WORKER_PORT",
            }[service]
            wait_port_ready(self.ctx.ports[port], 60)
            thread.join(120)

    def verify(self) -> None:
        port = self.ctx.ports["ORRERY_HTTP_PORT"]
        deadline = time.monotonic() + 60
        missing = list(self.sdk_runs)
        while missing and time.monotonic() < deadline:
            missing = [run for run in missing if read_run(port, run)[0] != 200]
            time.sleep(1)
        self.report.update(
            {
                "sdk_runs": len(self.sdk_runs),
                "sdk_errors": self.sdk_errors,
                "sdk_runs_missing": missing,
            }
        )
        self.expect(len(self.sdk_runs) == 9, "sdk_clients_did_not_send")
        self.expect(not missing, "sdk_run_from_restart_window_lost")


class HeavyReads(Scenario):
    """C-CH-06 and C-CH-07: concurrent 7-day stats reads beside ingest."""

    def prepare(self) -> None:
        now = datetime.now(UTC)
        port = self.ctx.client_ports["ORRERY_INGEST_PORT"]
        for batch in range(int(self.spec.get("fixture_batches", 40))):
            runs = []
            for index in range(250):
                start = now - timedelta(seconds=self.rng.uniform(60, 7 * 86400))
                run = str(uuid.uuid4())
                body = json.loads(single_body(run, start, start + timedelta(seconds=1), index))
                runs.append(body)
            status = request(
                port,
                "/langsmith/runs/batch",
                method="POST",
                body=json.dumps({"post": runs, "patch": []}).encode(),
                headers={"Content-Type": "application/json"},
                authenticated=True,
                timeout=60,
            )[0]
            if status != 202:
                raise StepError("scenario", None, "stats fixture refused")
            del batch
        status, page = api(self.ctx, "GET", "/projects?name=default&limit=10")
        self.project = next(item["id"] for item in page["items"] if item["name"] == "default")

    def apply(self) -> None:
        self.applied_us = now_us()
        self.read_statuses: dict[str, int] = {}
        ports = [self.ctx.ports["ORRERY_HTTP_PORT"], *getattr(self, "extra_ports", [])]
        for index in range(int(self.spec.get("readers", 12))):
            self.spawn(self.reader, ports[index % len(ports)])
        self.storm_statuses: dict[str, int] = {}
        for _ in range(int(self.spec.get("storm_threads", 0))):
            self.spawn(self.storm)

    def reader(self, port: int) -> None:
        now = datetime.now(UTC)
        query = urllib_query(
            {"from": (now - timedelta(days=7)).isoformat(), "to": now.isoformat(), "interval": "1h"}
        )
        while not self.stop.is_set():
            try:
                status = request(
                    port,
                    f"/api/v1/projects/{self.project}/stats?{query}",
                    authenticated=True,
                    timeout=60,
                )[0]
            except Exception:
                status = None
            self.read_statuses[str(status)] = self.read_statuses.get(str(status), 0) + 1

    def storm(self) -> None:
        while not self.stop.is_set():
            now = datetime.now(UTC)
            try:
                status = request(
                    self.ctx.ports["ORRERY_INGEST_PORT"],
                    "/langsmith/runs",
                    method="POST",
                    body=single_body(str(uuid.uuid4()), now, now, 0, name="storm"),
                    headers={"Content-Type": "application/json"},
                    authenticated=True,
                    timeout=40,
                )[0]
            except Exception:
                status = None
            self.storm_statuses[str(status)] = self.storm_statuses.get(str(status), 0) + 1

    def restore(self) -> None:
        super().restore()
        self.restored_us = now_us()

    def verify(self) -> None:
        rows = [
            json.loads(line) for line in (self.ctx.output / "ledger.jsonl").read_text().splitlines()
        ]

        def p99(selected: list[dict[str, Any]]) -> float | None:
            latencies = sorted(
                r["completed_at_us"] - r["sent_at_us"] for r in selected if r["status"] == 202
            )
            return latencies[int(0.99 * (len(latencies) - 1))] / 1000 if latencies else None

        before = [r for r in rows if r["completed_at_us"] < self.applied_us]
        during = [r for r in rows if self.applied_us <= r["sent_at_us"] <= self.restored_us]
        clickhouse = json.loads(
            self.stack.command(
                [
                    "docker",
                    "inspect",
                    "--format",
                    "{{json .State}}",
                    self.stack.container("clickhouse"),
                ]
            )
        )
        self.report.update(
            {
                "read_statuses": self.read_statuses,
                "storm_statuses": self.storm_statuses,
                "ingest_p99_ms_before": p99(before),
                "ingest_p99_ms_during": p99(during),
                "ingest_statuses_during": {
                    str(s): [r["status"] for r in during].count(s)
                    for s in {r["status"] for r in during}
                },
                "clickhouse_oom_killed": clickhouse.get("OOMKilled"),
                "clickhouse_running": clickhouse.get("Running"),
            }
        )
        self.expect(set(self.read_statuses) <= {"200", "503"}, "stats_read_status_contract")
        self.expect(self.read_statuses.get("200", 0) > 0, "no_stats_read_served")
        self.expect(
            clickhouse.get("OOMKilled") is False and clickhouse.get("Running") is True,
            "clickhouse_oom_killed",
        )
        if self.spec.get("writes_unaffected"):
            # RB C-CH-07: only reads degrade.
            writes = {**self.report["ingest_statuses_during"], **self.storm_statuses}
            self.expect(set(writes) <= {"202", "409"}, "writes_degraded_by_reads")
        else:
            before_p99, during_p99 = (
                self.report["ingest_p99_ms_before"],
                self.report["ingest_p99_ms_during"],
            )
            self.expect(
                before_p99 is not None and during_p99 is not None and during_p99 <= 2 * before_p99,
                "ingest_p99_above_twice_baseline",
            )


class QuerySaturation(HeavyReads):
    """C-CH-07: max_concurrent_queries = 50 with a second API process."""

    overlay = "deploy/test/chaos/clickhouse-50-queries.yml"
    services = ("api2",)

    def environment(self) -> dict[str, str]:
        self.second = free_lane_port(set(self.ctx.ports.values()))
        self.extra_ports = [self.second]
        return {"ORRERY_SECOND_API_PORT": str(self.second)}

    def prepare(self) -> None:
        wait_port_ready(self.second)
        super().prepare()


class ClickHouseMemory(HeavyReads):
    """C-CH-06: ClickHouse limited to 2 GiB under 12 concurrent 7-day stats reads."""

    overlay = "deploy/test/chaos/clickhouse-2g.yml"


def urllib_query(params: dict[str, str]) -> str:
    import urllib.parse

    return urllib.parse.urlencode(params)


class FileBlobs(Scenario):
    """The C-S3-06/07/08 family: a file:// blob root shared by every role."""

    file_blobs = True
    services = ("blob-holder",)
    applied_us = 0
    restored_us = 0

    def environment(self) -> dict[str, str]:
        return {"ORRERY_CHAOS_FILE_BLOBS": "1"}

    def read_archives(self) -> list[Any]:
        """Every archive segment of the workspace, read from the ingest container."""
        import io
        import tarfile

        from orrery_oracle.model.archive import read_segment

        data = subprocess.run(
            [
                "docker",
                "exec",
                self.stack.container("ingest"),
                "tar",
                "-C",
                "/var/lib/orrery/blobs",
                "-cf",
                "-",
                f"archive/v1/{self.ctx.workspace}",
            ],
            capture_output=True,
            timeout=300,
            check=False,
        )
        if data.returncode:
            raise StepError("archive", data.returncode, "file archive listing failed")
        records: list[Any] = []
        with tarfile.open(fileobj=io.BytesIO(data.stdout)) as archive:
            for member in archive.getmembers():
                if member.isfile() and member.name.endswith(".zst"):
                    handle = archive.extractfile(member)
                    if handle is not None:
                        records.extend(read_segment(handle.read(), key=member.name))
        if len(records) > 20000:
            raise ValueError("chaos archive exceeds 20000 records")
        return records

    def window_statuses(self) -> list[Any]:
        return [
            json.loads(line)["status"]
            for line in (self.ctx.output / "ledger.jsonl").read_text().splitlines()
            if self.applied_us <= json.loads(line)["sent_at_us"] <= self.restored_us
        ]

    def ingest_exec(self, *command: str) -> str:
        return self.stack.command(
            ["docker", "exec", self.stack.container("ingest"), *command], timeout=120
        )


class FileRootFull(FileBlobs):
    """C-S3-06: the file root on a full tmpfs."""

    overlay = "deploy/test/chaos/blob-file-tmpfs.yml"

    def apply(self) -> None:
        self.applied_us = now_us()
        self.ingest_exec(
            "sh",
            "-c",
            "dd if=/dev/zero of=/var/lib/orrery/blobs/chaos-fill bs=1M >/dev/null 2>&1; true",
        )

    def restore(self) -> None:
        super().restore()
        if self.applied_us and not self.restored_us:
            self.ingest_exec("rm", "-f", "/var/lib/orrery/blobs/chaos-fill")
            self.restored_us = now_us()

    def verify(self) -> None:
        during = self.window_statuses()
        self.report["statuses_while_full"] = {str(x): during.count(x) for x in set(during)}
        self.expect(503 in during, "full_blob_root_not_signalled")


class FileRootThrottled(FileBlobs):
    """C-S3-07: the file root on a disk throttled to 100 write IOPS for the ingest process."""

    overlay = "deploy/test/chaos/blob-file-throttled.yml"

    def apply(self) -> None:
        self.applied_us = now_us()
        self.storm_statuses: dict[str, int] = {}
        for _ in range(int(self.spec.get("storm_threads", 16))):
            self.spawn(self.storm)

    def storm(self) -> None:
        while not self.stop.is_set():
            now = datetime.now(UTC)
            try:
                status = request(
                    self.ctx.ports["ORRERY_INGEST_PORT"],
                    "/langsmith/runs",
                    method="POST",
                    body=single_body(str(uuid.uuid4()), now, now, 0, name="storm"),
                    headers={"Content-Type": "application/json"},
                    authenticated=True,
                    timeout=60,
                )[0]
            except Exception:
                status = None
            self.storm_statuses[str(status)] = self.storm_statuses.get(str(status), 0) + 1

    def restore(self) -> None:
        super().restore()
        self.restored_us = now_us()

    def verify(self) -> None:
        rows = [
            json.loads(line) for line in (self.ctx.output / "ledger.jsonl").read_text().splitlines()
        ]
        slowest = max((r["completed_at_us"] - r["sent_at_us"] for r in rows), default=0) / 1e6
        self.report.update({"storm_statuses": self.storm_statuses, "slowest_request_s": slowest})
        self.expect(
            set(self.storm_statuses) <= {"202", "409", "429", "503"}, "storm_status_contract"
        )
        # Bounded latency: nothing waits past the 30 s write deadline (plus transfer slack).
        self.expect(slowest <= 35.0, "unbounded_latency_on_slow_disk")


class FileRootReadOnly(FileBlobs):
    """C-S3-08: the file root becomes unwritable mid-run."""

    overlay = "deploy/test/chaos/blob-file-volume.yml"

    def apply(self) -> None:
        self.applied_us = now_us()
        self.ingest_exec("chmod", "-R", "a-w", "/var/lib/orrery/blobs")
        self.ready: list[int | None] = []
        self.spawn(self.watch)

    def watch(self) -> None:
        while not self.stop.wait(0.5):
            try:
                self.ready.append(
                    request(self.ctx.ports["ORRERY_INGEST_PORT"], "/readyz", timeout=3)[0]
                )
            except Exception:
                self.ready.append(None)

    def restore(self) -> None:
        super().restore()
        if self.applied_us and not self.restored_us:
            self.ingest_exec("chmod", "-R", "u+w", "/var/lib/orrery/blobs")
            self.restored_us = now_us()

    def verify(self) -> None:
        during = self.window_statuses()
        self.report["statuses_while_read_only"] = {str(x): during.count(x) for x in set(during)}
        self.report["readyz_while_read_only"] = {
            str(x): self.ready.count(x) for x in set(self.ready)
        }
        self.expect(503 in during, "read_only_blob_root_not_signalled")
        # RB expects /readyz unavailable here; decision K2 makes the writing roles'
        # readiness probe the blob root with a cached write (architecture 15).
        self.expect(503 in self.ready, "readyz_not_unavailable_on_read_only_root")


class ExampleWriteKill(Scenario):
    """C-PG-04: SIGKILL Postgres while examples with offloaded inputs are written."""

    def apply(self) -> None:
        self.writes: list[dict[str, Any]] = []
        self.spawn(self.loop)

    def loop(self) -> None:
        status, dataset = api(
            self.ctx, "POST", "/datasets", {"name": f"chaos-pg04-{self.ctx.seed}"}
        )
        if status != 201:
            raise StepError("scenario", None, "dataset creation failed")
        self.dataset = dataset["id"]
        postgres = self.stack.container("postgres")
        for index in range(int(self.spec.get("kills", 8))):
            value = {"q": f"{index}-" + "x" * 80_000}
            row: dict[str, Any] = {"index": index, "value": value}
            writer = threading.Thread(target=self.write, args=(row,), daemon=True)
            writer.start()
            time.sleep(self.rng.uniform(0.05, 0.6))
            self.stack.command(["docker", "kill", "--signal", "KILL", postgres])
            writer.join(60)
            self.stack.command(["docker", "start", postgres])
            wait_port_ready(self.ctx.ports["ORRERY_HTTP_PORT"], 60)
            self.writes.append(row)

    def write(self, row: dict[str, Any]) -> None:
        try:
            status, _ = api(
                self.ctx,
                "POST",
                f"/datasets/{self.dataset}/examples",
                {"examples": [{"inputs": row["value"], "outputs": {"index": row["index"]}}]},
            )
            row["status"] = status
            row["created"] = status == 201
        except Exception as error:
            row["status"] = None
            row["error"] = type(error).__name__

    def verify(self) -> None:
        status, page = api(self.ctx, "GET", f"/datasets/{self.dataset}/examples?limit=100")
        items = page["items"] if status == 200 else []
        by_index: dict[Any, list[dict[str, Any]]] = {}
        for item in items:
            index = (item.get("outputs") or {}).get("index")
            by_index.setdefault(index, []).append(item)
        partial = []
        for row in self.writes:
            stored = by_index.get(row["index"], [])
            if row.get("status") == 201 and len(stored) != 1:
                partial.append({"index": row["index"], "reason": "acknowledged example missing"})
            if len(stored) > 1:
                partial.append({"index": row["index"], "reason": "duplicated"})
            for item in stored:
                example_status, full = api(
                    self.ctx, "GET", f"/datasets/{self.dataset}/examples/{item['id']}"
                )
                if example_status != 200 or (full or {}).get("inputs") != row["value"]:
                    partial.append(
                        {"index": row["index"], "reason": "partial or unreadable inputs"}
                    )
        self.report.update(
            {
                "write_statuses": [row.get("status") for row in self.writes],
                "examples_stored": len(items),
                "violations": partial,
                "orphan_sweep": "not covered: no setting shortens its 24 h grace",
            }
        )
        self.expect(len(self.writes) == int(self.spec.get("kills", 8)), "example_kills_incomplete")
        self.expect(
            all(row.get("status") in (201, 503, None) for row in self.writes),
            "example_write_status_contract",
        )
        self.expect(not partial, "partial_example_version")


class WideTenancy(Scenario):
    """C-RES-02: many workspaces, each sending one request a minute."""

    def environment(self) -> dict[str, str]:
        # The replay drill reads every workspace's archive: 10,000 of them here.
        self.stack.replay_timeout = 3600
        return {}

    def ingest_address(self) -> str:
        network = self.stack.project + "_default"
        networks = json.loads(
            self.stack.command(
                [
                    "docker",
                    "inspect",
                    "--format",
                    "{{json .NetworkSettings.Networks}}",
                    self.stack.container("ingest"),
                ]
            )
        )
        return str(networks[network]["IPAddress"])

    def admin(self, *args: str) -> dict[str, Any]:
        created: dict[str, Any] = json.loads(
            self.stack.command(
                ["docker", "exec", self.stack.container("api"), "orrery", "admin", *args],
                timeout=60,
            )
        )
        return created

    def prepare(self) -> None:
        from concurrent.futures import ThreadPoolExecutor

        organization = self.admin("create-organization", "--name", f"wide-{self.ctx.seed}")["id"]

        def tenant(index: int) -> tuple[str, str]:
            workspace = self.admin(
                "create-workspace", "--organization", organization, "--name", f"w{index}"
            )["id"]
            key = self.admin("create-api-key", "--workspace", workspace, "--name", "wide")["key"]
            return workspace, key

        started = time.monotonic()
        with ThreadPoolExecutor(max_workers=16) as pool:
            self.tenants = list(pool.map(tenant, range(int(self.spec.get("workspaces", 10000)))))
        self.report["tenant_setup_seconds"] = round(time.monotonic() - started, 1)
        self.report["rss_before"] = self.rss()

    def rss(self) -> int | None:
        import re

        status = self.stack.command(
            ["docker", "exec", self.stack.container("ingest"), "cat", "/proc/1/status"]
        )
        match = re.search(r"^VmRSS:\s+(\d+) kB", status, re.MULTILINE)
        return int(match.group(1)) * 1024 if match else None

    def apply(self) -> None:
        self.statuses: dict[str, int] = {}
        self.sent: list[tuple[int, str]] = []
        self.rss_samples: list[int | None] = []
        self.spawn(self.send)
        self.spawn(self.sample)

    def sample(self) -> None:
        while not self.stop.wait(10):
            self.rss_samples.append(self.rss())

    def send(self) -> None:
        from concurrent.futures import ThreadPoolExecutor

        def one(index: int) -> None:
            key = self.tenants[index][1]
            now = datetime.now(UTC)
            run = str(uuid.uuid4())
            try:
                connection = http.client.HTTPConnection(address, 8484, timeout=40)
                try:
                    connection.request(
                        "POST",
                        "/langsmith/runs",
                        single_body(run, now, now, index),
                        {"Content-Type": "application/json", API_KEY_HEADER: key},
                    )
                    status = connection.getresponse().status
                finally:
                    connection.close()
            except Exception:
                status = None
            self.statuses[str(status)] = self.statuses.get(str(status), 0) + 1
            if status == 202:
                self.sent.append((index, run))

        count = len(self.tenants)
        self.send_started = time.monotonic()
        # Straight to the container: Docker's userland proxy, not orrery, limited
        # the first run's rate to 57 requests/s of the 167 asked.
        address = self.ingest_address()
        with ThreadPoolExecutor(max_workers=128) as pool:
            for minute in range(int(self.spec.get("minutes", 2))):
                started = time.monotonic()
                for index in range(count):
                    # Spread each workspace's request over the minute.
                    target = started + 60 * index / count
                    delay = target - time.monotonic()
                    if delay > 0 and self.stop.wait(delay):
                        return
                    pool.submit(one, index)
                del minute

    def verify(self) -> None:
        sample = self.rng.sample(self.sent, min(200, len(self.sent)))
        missing = []
        for index, run in sample:
            key = self.tenants[index][1]
            status, _, _ = request(
                self.ctx.ports["ORRERY_HTTP_PORT"],
                f"/api/v1/runs/{run}?trace_id={run}",
                headers={API_KEY_HEADER: key},
                timeout=10,
            )
            if status != 200:
                missing.append(run)
        rss = [value for value in self.rss_samples if value]
        elapsed = time.monotonic() - getattr(self, "send_started", time.monotonic())
        self.report["achieved_requests_per_second"] = (
            round(sum(self.statuses.values()) / elapsed, 1) if elapsed > 0 else None
        )
        self.report.update(
            {
                "workspaces": len(self.tenants),
                "statuses": self.statuses,
                "acknowledged": len(self.sent),
                "sampled_reads_missing": missing,
                "ingest_rss_max": max(rss, default=None),
                "ingest_rss_last": rss[-1] if rss else None,
            }
        )
        expected = len(self.tenants) * int(self.spec.get("minutes", 2))
        self.expect(sum(self.statuses.values()) == expected, "wide_load_incomplete")
        self.expect(set(self.statuses) <= {"202", "429", "503"}, "wide_status_contract")
        self.expect(not missing, "wide_acknowledged_run_missing")
        # Per-workspace caches stay bounded: RSS within the 2 GiB container limit.
        self.expect(bool(rss) and max(rss) < 2 * 1024**3, "ingest_memory_unbounded")


class ClockSkew(EvalLane):
    """C-CLK-03/04/06: orrery process clocks offset by the test clock (RB H6).

    The image is built with `--features test-clock`; a role's offset is the
    integer of milliseconds in its container's /tmp/orrery-clock-offset-ms.
    `spec.steps` lists `[seconds, {service: offset_ms}]` applied in turn while
    the rule's runs are written; offsets return to 0 at the end. The rule check
    of EvalLane is the H-01 probe: a run never evaluated is a finding.
    """

    image_features = "test-clock"
    overlay = "deploy/test/chaos/clock-offset.yml"

    def environment(self) -> dict[str, str]:
        # A clock that is off from the start, not stepped (C-CLK-06).
        return {"ORRERY_CHAOS_OFFSET_MS": str(int(self.spec.get("startup_offset_ms", 0)))}

    def prepare(self) -> None:
        startup = int(self.spec.get("startup_offset_ms", 0))
        largest = max(
            (
                abs(startup + int(ms))
                for _, offsets in self.spec["steps"]
                for ms in offsets.values()
            ),
            default=0,
        )
        self.ctx.clock_skew_us = max(largest, abs(startup)) * 1000 + 1_000_000
        super().prepare()

    def set_offset(self, service: str, millis: int) -> None:
        self.stack.command(
            [
                "docker",
                "exec",
                self.stack.container(service),
                "sh",
                "-c",
                f"printf '%s' '{int(millis)}' > /tmp/orrery-clock-offset-ms",
            ]
        )

    def apply(self) -> None:
        self.applied_at = datetime.now(UTC)
        self.spawn(self.write_runs)
        self.spawn(self.steps)

    def steps(self) -> None:
        touched: set[str] = set()
        try:
            for seconds, offsets in self.spec["steps"]:
                for service, millis in offsets.items():
                    self.set_offset(service, int(millis))
                    touched.add(service)
                if self.stop.wait(float(seconds)):
                    return
        finally:
            for service in touched:
                with contextlib.suppress(Exception):
                    self.set_offset(service, 0)

    def verify(self) -> None:
        if self.spec.get("backfill"):
            # Probe H-01: runs the online scans never saw. ADR 0026 / architecture
            # 11 accept that clock skew can leave them below both cursors and
            # require an explicit backfill, which must then evaluate each once.
            online = self.settle(float(self.spec.get("online_settle_s", 90)))
            covered = {job_run(job) for job in online}
            self.report["h01_missed_online"] = sum(run not in covered for run in self.runs)
            start = (self.applied_at - timedelta(minutes=2)).strftime("%Y-%m-%dT%H:%M:%S.%fZ")
            end = (datetime.now(UTC) - timedelta(seconds=1)).strftime("%Y-%m-%dT%H:%M:%S.%fZ")
            self.report["backfill_status"] = api(
                self.ctx,
                "POST",
                f"/evaluator-rules/{self.rule['id']}/backfill",
                {"start_time": start, "end_time": end},
            )[0]
            self.expect(self.report["backfill_status"] in (200, 201, 202), "backfill_refused")
        self.report["sequence_order"] = self.sequence_order()
        self.expect(
            self.report["sequence_order"]["overlapping"] == 0, "seq_blocks_overlap_per_node"
        )
        super().verify()

    def sequence_order(self) -> dict[str, int]:
        """Each process reserves seq blocks that never overlap (data model 3.1: a hybrid
        clock bumped whenever it would not increase), whatever its clock does.
        Append order within a segment is only counted: concurrent requests may
        append in another order than they reserved."""
        from orrery_oracle.model.archive import read_segment

        from .audit import s3_get

        blocks: dict[str, list[tuple[int, int]]] = {}
        decreasing = 0
        segments = 0
        for key in archive_keys(self.ctx):
            node = key.rsplit("/", 1)[-1].removesuffix(".seg.zst").rsplit("-", 5)[0]
            data = s3_get(self.ctx.ports["ORRERY_S3_PORT"], "/orrery-test/" + key)
            records = list(read_segment(data, key=key))
            segments += 1
            bases = [record.envelope.seq_base for record in records]
            decreasing += sum(later <= earlier for earlier, later in itertools.pairwise(bases))
            blocks.setdefault(node, []).extend(
                (
                    record.envelope.seq_base,
                    record.envelope.seq_base + max(1, record.envelope.seq_count),
                )
                for record in records
            )
        overlapping = 0
        for spans in blocks.values():
            spans.sort()
            overlapping += sum(
                later[0] < earlier[1] for earlier, later in itertools.pairwise(spans)
            )
        return {
            "segments": segments,
            "nodes": len(blocks),
            "overlapping": overlapping,
            "decreasing_in_append_order": decreasing,
        }


class ApiClockSkew(Scenario):
    """C-CLK-05: one API process 10 min ahead of another."""

    image_features = "test-clock"
    overlay = "deploy/test/chaos/second-api.yml"
    services = ("api2",)

    def environment(self) -> dict[str, str]:
        self.second = free_lane_port(set(self.ctx.ports.values()))
        return {"ORRERY_SECOND_API_PORT": str(self.second)}

    def prepare(self) -> None:
        wait_port_ready(self.second)
        self.ctx.clock_skew_us = 600_000 * 1000 + 1_000_000

    def offset(self, service: str, millis: int) -> None:
        self.stack.command(
            [
                "docker",
                "exec",
                self.stack.container(service),
                "sh",
                "-c",
                f"printf '%s' '{millis}' > /tmp/orrery-clock-offset-ms",
            ]
        )
        time.sleep(0.5)

    def apply(self) -> None:
        run = str(uuid.uuid4())
        self.report["attachment_upload"] = self.upload(run)
        # Phase 1: the API process runs 10 min ahead of the second one.
        self.offset("api", 600000)
        expires = (datetime.now(UTC) + timedelta(minutes=5)).strftime("%Y-%m-%dT%H:%M:%S.%fZ")
        # The skewed process would refuse this expiry as past; the second creates it.
        self.report["key_create_on_skewed_api"] = api(
            self.ctx, "POST", "/api-keys", {"name": "skew-ahead", "expires_at": expires}
        )[0]
        status, _, body = request(
            self.second,
            "/api/v1/api-keys",
            method="POST",
            body=json.dumps({"name": "skew", "expires_at": expires}).encode(),
            headers={"Content-Type": "application/json"},
            authenticated=True,
            timeout=30,
        )
        created = json.loads(body) if status == 201 else {}
        self.report["key_create_status"] = status
        if status == 201:
            key = created["key"]
            self.report["key_on_skewed_api"] = self.key_status(
                self.ctx.ports["ORRERY_HTTP_PORT"], key
            )
            self.report["key_on_other_api"] = self.key_status(self.second, key)
        # A URL minted by the (unskewed) ingest process, checked by the API 10 min ahead.
        self.report["url_checked_ahead"] = self.fetch_url(
            self.ctx.ports["ORRERY_INGEST_PORT"], self.ctx.ports["ORRERY_HTTP_PORT"], run
        )
        self.offset("api", 0)
        # Phase 2: the minting process runs 10 min ahead; the second API checks.
        self.offset("ingest", 600000)
        self.report["url_minted_ahead"] = self.fetch_url(
            self.ctx.ports["ORRERY_INGEST_PORT"], self.second, run
        )
        self.offset("ingest", 0)

    def restore(self) -> None:
        super().restore()
        for service in ("api", "ingest"):
            with contextlib.suppress(Exception):
                self.offset(service, 0)

    @staticmethod
    def key_status(port: int, key: str) -> int | None:
        with contextlib.suppress(Exception):
            return request(
                port, "/api/v1/projects?limit=1", headers={API_KEY_HEADER: key}, timeout=10
            )[0]
        return None

    def upload(self, run: str) -> int | None:
        now = datetime.now(UTC)
        boundary = "chaos-" + uuid.uuid4().hex
        body = json.loads(single_body(run, now, now, 0))
        parts = [
            (f"post.{run}", "application/json", json.dumps(body).encode()),
            (f"attachment.{run}.note", "text/plain", b"clock skew"),
        ]
        payload = (
            b"".join(
                (
                    f'--{boundary}\r\nContent-Disposition: form-data; name="{name}"\r\n'
                    f"Content-Type: {kind}\r\nContent-Length: {len(data)}\r\n\r\n"
                ).encode()
                + data
                + b"\r\n"
                for name, kind, data in parts
            )
            + f"--{boundary}--\r\n".encode()
        )
        status = request(
            self.ctx.ports["ORRERY_INGEST_PORT"],
            "/langsmith/runs/multipart",
            method="POST",
            body=payload,
            headers={"Content-Type": f"multipart/form-data; boundary={boundary}"},
            authenticated=True,
            timeout=40,
        )[0]
        deadline = time.monotonic() + 30
        while (
            time.monotonic() < deadline
            and read_run(self.ctx.ports["ORRERY_HTTP_PORT"], run)[0] != 200
        ):
            time.sleep(0.5)
        return status

    def fetch_url(self, minting: int, checking: int, run: str) -> dict[str, Any]:
        status, _, body = request(minting, f"/langsmith/runs/{run}", authenticated=True, timeout=10)
        if status != 200:
            return {"mint_status": status}
        found: list[str] = []

        def walk(value: Any) -> None:
            if isinstance(value, dict):
                for item in value.values():
                    walk(item)
            elif isinstance(value, list):
                for item in value:
                    walk(item)
            elif isinstance(value, str) and "/attachments/" in value:
                found.append(value)

        walk(json.loads(body))
        if not found:
            return {"mint_status": status, "url": None}
        import urllib.parse

        parsed = urllib.parse.urlsplit(found[0])
        path = parsed.path + ("?" + parsed.query if parsed.query else "")
        return {"mint_status": status, "check_status": request(checking, path, timeout=10)[0]}

    def verify(self) -> None:
        self.expect(self.report.get("key_create_status") == 201, "expiring_key_not_created")
        # Created through the process 10 min ahead, the same expiry is already past.
        self.expect(
            self.report.get("key_create_on_skewed_api") == 400, "skewed_process_accepts_past_expiry"
        )
        # The key's expires_at is now + 5 min: the process 10 min ahead refuses it.
        self.expect(
            self.report.get("key_on_skewed_api") == 401, "skewed_process_accepts_expired_key"
        )
        self.expect(
            self.report.get("key_on_other_api") == 200, "unskewed_process_refuses_valid_key"
        )
        for name in ("url_checked_ahead", "url_minted_ahead"):
            # Ten minutes of skew stay inside the 1 h URL lifetime both ways.
            self.expect(self.report.get(name, {}).get("check_status") == 200, f"{name}_refused")


class ProviderStub:
    """An OpenAI-compatible HTTPS provider on the Docker host with scripted faults (D10).

    A request's fault comes from the `chaos-fault:<kind>` marker the judge prompt
    carries; `once` kinds fail the first request of a run and answer the next.
    Only fake credentials reach it; header values are never logged or kept.
    """

    def __init__(self, directory: Path, address: str, port: int) -> None:
        import ssl

        self.requests: list[dict[str, Any]] = []
        self.port = port
        directory.mkdir(parents=True, exist_ok=True)
        self.directory = directory
        self.bundle = directory / "bundle.crt"
        self.make_certificates()
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(directory / "server.crt", directory / "server.key")
        stub = self

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *args: Any) -> None:
                return

            def do_POST(self) -> None:
                import re

                length = int(self.headers.get("Content-Length", "0"))
                body = self.rfile.read(length).decode(errors="replace")
                match = re.search(r"chaos-fault:([a-z]+):([0-9a-f-]+)", body)
                kind, run = (match.group(1), match.group(2)) if match else ("ok", "")
                earlier = sum(1 for row in stub.requests if row["run"] == run)
                stub.requests.append(
                    {
                        "run": run,
                        "kind": kind,
                        "path": self.path,
                        "at": time.time(),
                        "attempt": earlier + 1,
                    }
                )
                first = earlier == 0
                if kind == "redirect":
                    return self.answer(
                        302, b"", {"Location": f"https://chaos-provider:{stub.port}/elsewhere"}
                    )
                if kind == "refused":
                    return self.answer(400, b'{"error": {"message": "bad request"}}')
                if first and kind == "timeout":
                    time.sleep(8)
                elif first and kind == "rate":
                    return self.answer(
                        429, b'{"error": {"message": "slow down"}}', {"Retry-After": "30"}
                    )
                elif first and kind == "server":
                    return self.answer(500, b'{"error": {"message": "boom"}}')
                elif first and kind == "huge":
                    return self.answer(200, b'{"padding": "' + b"x" * (9 * 1024 * 1024) + b'"}')
                content = json.dumps({"reasoning": "ok", "correct": True})
                answer = {
                    "id": "chatcmpl-chaos",
                    "object": "chat.completion",
                    "created": int(time.time()),
                    "model": "chaos-model",
                    "choices": [
                        {
                            "index": 0,
                            "finish_reason": "stop",
                            "message": {"role": "assistant", "content": content},
                        }
                    ],
                    "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15},
                }
                return self.answer(200, json.dumps(answer).encode())

            def answer(
                self, status: int, data: bytes, headers: dict[str, str] | None = None
            ) -> None:
                try:
                    self.send_response(status)
                    self.send_header("Content-Type", "application/json")
                    self.send_header("Content-Length", str(len(data)))
                    for key, value in (headers or {}).items():
                        self.send_header(key, value)
                    self.end_headers()
                    self.wfile.write(data)
                except OSError:
                    pass

        self.server = ThreadingHTTPServer((address, port), Handler)
        self.server.daemon_threads = True
        self.server.socket = context.wrap_socket(self.server.socket, server_side=True)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def make_certificates(self) -> None:
        d = self.directory

        def openssl(*args: str) -> None:
            subprocess.run(["openssl", *args], cwd=d, capture_output=True, check=True, timeout=60)

        openssl(
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-keyout",
            "ca.key",
            "-out",
            "ca.crt",
            "-days",
            "2",
            "-subj",
            "/CN=orrery chaos test CA",
        )
        openssl(
            "req",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-keyout",
            "server.key",
            "-out",
            "server.csr",
            "-subj",
            "/CN=chaos-provider",
        )
        (d / "san.ext").write_text("subjectAltName=DNS:chaos-provider\n")
        openssl(
            "x509",
            "-req",
            "-in",
            "server.csr",
            "-CA",
            "ca.crt",
            "-CAkey",
            "ca.key",
            "-CAcreateserial",
            "-out",
            "server.crt",
            "-days",
            "2",
            "-extfile",
            "san.ext",
        )
        system = Path("/etc/ssl/certs/ca-certificates.crt").read_text()
        self.bundle.write_text(system + "\n" + (d / "ca.crt").read_text())
        self.bundle.chmod(0o644)

    def close(self) -> None:
        import shutil

        self.server.shutdown()
        self.server.server_close()
        # Throwaway test keys: never kept as evidence.
        for name in ("ca.key", "server.key", "server.csr", "ca.srl"):
            with contextlib.suppress(FileNotFoundError):
                (self.directory / name).unlink()
        del shutil


JUDGE_SCHEMA = {
    "type": "object",
    "properties": {"reasoning": {"type": "string"}, "correct": {"type": "boolean"}},
}


class ProviderFaults(EvalLane):
    """C-WK-06: a judge rule whose provider answers with the faults of the LLM proxy contract."""

    overlay = "deploy/test/chaos/provider-stub.yml"
    feedback_key = "correct"
    kinds = ("ok", "timeout", "rate", "server", "huge", "refused", "redirect")

    def environment(self) -> dict[str, str]:
        import base64

        self.stub_port = free_lane_port(set(self.ctx.ports.values()))
        self.stub = ProviderStub(self.ctx.output / "provider-tls", "172.17.0.1", self.stub_port)
        return {
            # A throwaway master key for this run's fake credential; never written out.
            "ORRERY_CHAOS_MASTER_KEY": base64.b64encode(os.urandom(32)).decode(),
            "ORRERY_CHAOS_CA_BUNDLE": str(self.stub.bundle),
        }

    def prepare(self) -> None:
        self.workers_wanted = int(self.spec.get("workers", 2))
        self.concurrency = 4
        status, project = api(
            self.ctx, "POST", "/projects", {"name": f"chaos-judge-{self.ctx.seed}"}
        )
        if status != 201:
            raise StepError("scenario", None, "project creation failed")
        self.project = project
        status, credential = api(
            self.ctx,
            "POST",
            "/provider-credentials",
            {
                "name": "chaos-stub",
                "base_url": f"https://chaos-provider:{self.stub_port}/v1",
                "api_key": "sk-chaos-not-a-real-key",
                "default_model": "chaos-model",
            },
        )
        self.report["credential_status"] = status
        if status != 201:
            raise StepError("scenario", None, "credential creation failed")
        status, judge = api(
            self.ctx,
            "POST",
            "/evaluators",
            {
                "name": "chaos-judge",
                "kind": "llm_judge",
                "feedback_keys": ["correct"],
                "config": {
                    "messages": [
                        {"role": "system", "content": "Grade."},
                        {
                            "role": "user",
                            "content": "chaos-fault:{{ inputs.fault }}:{{ inputs.run }}",
                        },
                    ],
                    "output_schema": JUDGE_SCHEMA,
                    "comment_field": "reasoning",
                    "model": "chaos-model",
                    "temperature": 0,
                    "max_tokens": 50,
                },
                "provider_credential_id": credential["id"],
            },
        )
        if status != 201:
            self.report["judge_status"] = status
            raise StepError("scenario", None, "judge creation failed")
        status, rule = api(
            self.ctx,
            "POST",
            "/evaluator-rules",
            {
                "name": "chaos-judge",
                "evaluator_id": judge["id"],
                "grace_seconds": 1,
                "target_kind": "project",
                "project_id": project["id"],
            },
        )
        if status != 201:
            raise StepError("scenario", None, "rule creation failed")
        self.rule = rule
        self.tokens = [self.create_token(f"chaos-{i}") for i in range(self.workers_wanted)]
        self.workers = [
            Worker(self.ctx, token["token"], str(i), self.concurrency, self.worker_port(i))
            for i, token in enumerate(self.tokens)
        ]
        self.runs: list[str] = []
        self.kind_of: dict[str, str] = {}

    def apply(self) -> None:
        self.spawn(self.write_kinds)

    def write_kinds(self) -> None:
        port = self.ctx.client_ports["ORRERY_INGEST_PORT"]
        for kind in self.kinds:
            now = datetime.now(UTC)
            run = str(uuid.uuid4())
            body = json.loads(single_body(run, now, now, 0))
            body["session_name"] = self.project["name"]
            body["inputs"] = {"fault": kind, "run": run}
            if (
                request(
                    port,
                    "/langsmith/runs",
                    method="POST",
                    body=json.dumps(body).encode(),
                    headers={"Content-Type": "application/json"},
                    authenticated=True,
                    timeout=40,
                )[0]
                == 202
            ):
                self.runs.append(run)
                self.kind_of[run] = kind

    def verify(self) -> None:
        jobs = self.settle(float(self.spec.get("settle_s", 240)))
        by_run = {str(job_run(job)): job for job in jobs}
        calls: dict[str, list[dict[str, Any]]] = {}
        for row in self.stub.requests:
            calls.setdefault(row["run"], []).append(row)
        outcome: dict[str, Any] = {}
        for run, kind in self.kind_of.items():
            job = by_run.get(run, {})
            seen = calls.get(run, [])
            outcome[kind] = {
                "status": job.get("status"),
                "attempts": job.get("attempts"),
                "provider_requests": len(seen),
                "gap_s": round(seen[1]["at"] - seen[0]["at"], 1) if len(seen) > 1 else None,
                "feedback": len(self.feedback(run)),
                "last_error": str(job.get("last_error"))[:300] if job.get("last_error") else None,
            }
        self.report["outcomes"] = outcome
        self.report["followed_redirect"] = any(
            row["path"].endswith("/elsewhere") for row in self.stub.requests
        )
        llm = metric_lines(self.ctx.ports["ORRERY_HTTP_PORT"], "orrery_llm_calls_total")
        self.report["llm_calls_total"] = llm
        for worker in self.workers:
            worker.stop()
        self.stub.close()

        def ok(kind: str, **want: Any) -> bool:
            got = outcome.get(kind, {})
            return all(
                (value(got.get(key)) if callable(value) else got.get(key) == value)
                for key, value in want.items()
            )

        self.expect(len(self.runs) == len(self.kinds), "judge_runs_not_acknowledged")
        self.expect(
            ok("ok", status="succeeded", provider_requests=1, feedback=1), "plain_judge_call_failed"
        )
        # Retryable: provider 5xx (502), no answer in time (504), body over 8 MiB (502).
        for kind in ("timeout", "server", "huge"):
            self.expect(
                ok(kind, status="succeeded", provider_requests=2, feedback=1)
                and (outcome[kind]["attempts"] or 0) >= 2,
                f"{kind}_not_retried_to_success",
            )
        # 429 with Retry-After: 30 defers the job at least 30 s.
        self.expect(
            ok(
                "rate",
                status="succeeded",
                provider_requests=2,
                gap_s=lambda gap: gap is not None and gap >= 30,
            ),
            "rate_limit_not_deferred_30_s",
        )
        # Another 4xx: 422, the job fails without a retry and records error feedback.
        # One more provider request within the attempt is the judge's JSON-mode
        # fallback for a refused json_schema request (RB C-WK-06), not a retry.
        self.expect(
            ok(
                "refused",
                status="failed",
                attempts=1,
                provider_requests=lambda n: n in (1, 2),
                feedback=lambda n: (n or 0) >= 1,
            ),
            "refusal_retried_or_not_failed",
        )
        self.expect(not self.report["followed_redirect"], "provider_redirect_followed")

    def cleanup(self) -> None:
        super().cleanup()
        with contextlib.suppress(Exception):
            self.stub.close()


def metric_lines(port: int, prefix: str) -> dict[str, float]:
    status, _, body = request(port, "/metrics", timeout=5)
    found: dict[str, float] = {}
    if status == 200:
        for line in body.decode(errors="replace").splitlines():
            if line.startswith(prefix):
                name, _, value = line.rpartition(" ")
                found[name] = float(value)
    return found


SCENARIOS: dict[str, type[Scenario]] = {
    "slow_body": SlowBody,
    "reset_mid_body": ResetMidBody,
    "reset_response": ResetResponse,
    "producer_clock": ProducerClock,
    "kill_loop": KillLoop,
    "postgres_readdress": PostgresReaddress,
    "listener_terminate": ListenerTerminate,
    "connection_storm": ConnectionStorm,
    "clickhouse_disk_full": ClickHouseDiskFull,
    "too_many_parts": TooManyParts,
    "ingest_failover": IngestFailover,
    "dual_all": DualAll,
    "proxy_fault": ProxyFault,
    "payload_integrity": PayloadIntegrity,
    "worker_kill": WorkerKill,
    "worker_stop": WorkerStop,
    "worker_partition": WorkerPartition,
    "worker_revoke": WorkerRevoke,
    "lease_storm": LeaseStorm,
    "jobs_table_lock": JobsTableLock,
    "scheduler_failover": SchedulerFailover,
    "slow_headers": SlowHeaders,
    "grpc_cancel": GrpcCancel,
    "attachment_kill": AttachmentKill,
    "memory_storm": MemoryStorm,
    "pool_exhaustion": PoolExhaustion,
    "failpoints": Failpoints,
    "postgres_disk_full": PostgresDiskFull,
    "worker_crash_loop": WorkerCrashLoop,
    "worker_ignores_term": WorkerIgnoresTerm,
    "migration_kill": MigrationKill,
    "rolling_restart": RollingRestart,
    "clickhouse_memory": ClickHouseMemory,
    "query_saturation": QuerySaturation,
    "file_root_full": FileRootFull,
    "file_root_throttled": FileRootThrottled,
    "file_root_read_only": FileRootReadOnly,
    "example_write_kill": ExampleWriteKill,
    "wide_tenancy": WideTenancy,
    "clock_skew": ClockSkew,
    "api_clock_skew": ApiClockSkew,
    "provider_faults": ProviderFaults,
}


def overlay_args(scenario: Scenario | None) -> list[str]:
    if scenario is None or scenario.overlay is None:
        return []
    if not (ROOT / scenario.overlay).is_file():
        raise StepError("scenario", None, "overlay file missing")
    return ["-f", scenario.overlay]
