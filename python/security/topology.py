"""Real orrery processes of chosen roles on fresh stores, for process-level tests.

``Stack`` runs one fixed pair of ``all`` processes. These tests need to choose
the roles, start them together, signal one and restart it. Every process
listens on its own port above the stack's range and is reaped by ``close``.
"""

from __future__ import annotations

import io
import json
import signal
import struct
import subprocess
import time
from collections.abc import Mapping, Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import httpx
import zstandard

from security.stack import Stack, Tenant, uid


@dataclass
class Process:
    role: str
    port: int
    grpc: int
    log: Path
    popen: subprocess.Popen[bytes]

    @property
    def url(self) -> str:
        return f"http://127.0.0.1:{self.port}"


class Topology(Stack):
    def __init__(self, port_offset: int = 100, *, settings: dict[str, str] | None = None) -> None:
        super().__init__(port_offset, settings=settings)
        self.next_port = int(self.env["ORRERY_E2E_PORT"]) + 1

    def spawn(
        self,
        role: str,
        *,
        migrate: bool = False,
        env: Mapping[str, str] | None = None,
        port: int | None = None,
        wait: bool = True,
        prefix: Sequence[str] = (),
        auth: str = "api-key",
    ) -> Process:
        """Start one process; ``port`` reuses a stopped process's listener."""
        if port is None:
            port = self.next_port
            self.next_port += 2
        log = self.directory / f"{role}-{port}.jsonl"
        with log.open("ab") as output:
            popen = subprocess.Popen(
                [
                    *prefix,
                    str(self.binary),
                    "--role",
                    role,
                    "--auth",
                    auth,
                    "--migrate",
                    "true" if migrate else "false",
                    "--listen",
                    f"127.0.0.1:{port}",
                    "--otlp-grpc-listen",
                    f"127.0.0.1:{port + 1}",
                ],
                env={**self.env, **(env or {})},
                cwd=self.binary.parents[2],
                stdout=output,
                stderr=output,
            )
        self.processes.append(popen)
        process = Process(role, port, port + 1, log, popen)
        if wait:
            self.wait_ready(process)
        return process

    def wait_ready(self, process: Process, deadline_seconds: float = 90) -> None:
        deadline = time.monotonic() + deadline_seconds
        while time.monotonic() < deadline:
            if process.popen.poll() is not None:
                raise AssertionError(
                    f"{process.role} exited with {process.popen.returncode} before it was ready"
                )
            try:
                if self.http.get(process.url + "/readyz").status_code == 200:
                    return
            except httpx.TransportError:
                pass
            time.sleep(0.05)
        raise AssertionError(f"{process.role} was not ready within {deadline_seconds} s")

    def stop(self, process: Process, how: signal.Signals) -> int:
        process.popen.send_signal(how)
        return process.popen.wait(timeout=40)

    def restart(self, process: Process, *, env: Mapping[str, str] | None = None) -> Process:
        return self.spawn(process.role, env=env, port=process.port)

    def wait_archived(self, marker: str, deadline_seconds: float = 5) -> None:
        """Until an archive group holding ``marker`` reached the blob store."""
        deadline = time.monotonic() + deadline_seconds
        while not any(marker.encode() in body for _, body in self.archive_bodies()):
            assert time.monotonic() < deadline, "the request never reached the archive"
            time.sleep(0.05)

    def tenant(self, label: str) -> Tenant:
        """A workspace and a key: enough to write, without the full ``seed`` fixture."""
        organization = self.admin("create-organization", "--name", "topology-" + uid())["id"]
        workspace = self.admin("create-workspace", "--organization", organization, "--name", label)
        key = self.admin("create-api-key", "--workspace", workspace["id"], "--name", label)
        return Tenant(label, {"workspace_id": workspace["id"]}, {"valid": key["key"]})

    def archive_bodies(self) -> list[tuple[dict[str, Any], bytes]]:
        """Every archived record of this run's blob directory, decoded on its own."""
        records = []
        for segment in sorted(self.blobs.glob("archive/**/*.zst")):
            with (
                segment.open("rb") as source,
                zstandard.ZstdDecompressor().stream_reader(source) as decoded,
            ):
                stream = io.BytesIO(decoded.read())
            while prefix := stream.read(4):
                (size,) = struct.unpack(">I", prefix)
                envelope = json.loads(stream.read(size))
                (size,) = struct.unpack(">Q", stream.read(8))
                records.append((envelope, stream.read(size)))
        return records


def headers(tenant: Tenant) -> dict[str, str]:
    return {"x-api-key": tenant.keys["valid"]}
