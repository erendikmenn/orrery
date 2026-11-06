"""OFF-010, by substitution: blob writes reach fsync, seen at the system call.

A killed process keeps the page cache, so only a power cut proves durability,
and this host offers neither a VM nor dm-log-writes. What can be observed here
is that the local backend asks the kernel: the file and its directory are
synced before the write is acknowledged. strace watches the real binary.
"""

from __future__ import annotations

import json
import os
import re
import shutil
import signal
import time
from collections.abc import Iterator
from pathlib import Path

import pytest

from security.test_limits import run_body
from security.topology import Topology, headers


@pytest.fixture
def topology(request: pytest.FixtureRequest) -> Iterator[Topology]:
    if not request.config.getoption("--security-live"):
        pytest.skip("live security lane: just security live")
    if shutil.which("strace") is None:
        pytest.skip("strace is not installed")
    service = Topology(port_offset=470)
    try:
        service.create_stores()
        yield service
    finally:
        service.close()


CALL = re.compile(r"^(?P<pid>\d+)\s+(?P<name>\w+)\((?P<args>.*)\)\s+=\s+(?P<result>-?\d+)")


def synced_paths(trace: str) -> set[str]:
    """Paths whose descriptor was fsynced, following open and close per process."""
    open_files: dict[tuple[str, int], str] = {}
    synced = set()
    for line in trace.splitlines():
        call = CALL.match(line)
        if not call:
            continue
        name, args, result = call["name"], call["args"], int(call["result"])
        descriptor = re.match(r"(\d+)", args)
        if name == "openat" and result >= 0:
            path = re.search(r'"([^"]+)"', args)
            if path:
                open_files[call["pid"], result] = path[1]
        elif name in ("fsync", "fdatasync") and descriptor and result == 0:
            path_of = open_files.get((call["pid"], int(descriptor[1])))
            if path_of:
                synced.add(path_of)
    return synced


def test_off010_the_filesystem_backend_syncs_files_and_directories(topology: Topology) -> None:
    trace = topology.directory / "strace.txt"
    topology.spawn("api", migrate=True)
    tenant = topology.tenant("fsync")
    ingest = topology.spawn(
        "ingest",
        prefix=[
            "strace",
            "-f",
            "-qq",
            "-s",
            "512",
            "-e",
            "trace=openat,fsync,fdatasync,renameat,renameat2,close",
            "-o",
            str(trace),
        ],
    )
    run = run_body()
    identifier = run["id"]
    run["outputs"] = {"text": "x" * 70000}
    answer = topology.http.post(
        ingest.url + "/langsmith/runs/multipart",
        headers=headers(tenant),
        files=[
            (f"post.{identifier}", (None, json.dumps(run), "application/json")),
            (f"attachment.{identifier}.file", (None, b"bytes", "text/plain")),
        ],
    )
    assert answer.status_code == 202
    time.sleep(0.5)
    # strace handles a signal sent to it; the traced server is its only child.
    tracer = ingest.popen.pid
    child = Path(f"/proc/{tracer}/task/{tracer}/children").read_text().split()
    os.kill(int(child[0]), signal.SIGTERM)
    assert ingest.popen.wait(timeout=40) == 0
    root = str(topology.blobs) + "/"
    stored = [str(p) for p in topology.blobs.rglob("*") if p.is_file()]
    written = [path for path in stored if "/health/" not in path]
    assert {path.removeprefix(root).split("/")[0] for path in written} == {
        "archive",
        "attachments",
        "payloads",
    }
    synced = synced_paths(trace.read_text())
    # A file is synced under its temporary name, its directory after the rename.
    for kind in ("archive", "attachments", "payloads"):
        assert any(path.removeprefix(root).startswith(kind) for path in synced), kind
    parents = {path.rsplit("/", 1)[0] for path in written}
    assert parents <= synced, sorted(parents - synced)[:4]
