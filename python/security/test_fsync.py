"""OFF-010, by substitution: blob writes reach fsync, seen at the system call.

A killed process keeps the page cache, so only a power cut proves durability,
and this host offers neither a VM nor dm-log-writes. What can be observed here
is that the local backend asks the kernel. strace watches the real binary:
every stored file is fsynced as a file before it is moved into place, and its
directory after that, all before the 202 reaches the socket.
"""

from __future__ import annotations

import json
import os
import re
import shutil
import signal
import time
from collections.abc import Iterator
from dataclasses import dataclass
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


ENTERED = re.compile(r"^(?P<pid>\d+)\s+(?P<name>\w+)\((?P<args>.*)$")
UNFINISHED = " <unfinished ...>"
RESUMED = re.compile(r"^(?P<pid>\d+)\s+<\.\.\. (?P<name>\w+) resumed>(?P<rest>.*)$")
RESULT = re.compile(r"\)\s+=\s+(?P<result>-?\d+)")


@dataclass
class Call:
    """One system call. `entered` and `finished` order calls across all threads."""

    name: str
    args: str
    entered: int
    finished: int = -1
    result: int | None = None


def traced_calls(trace: str) -> list[Call]:
    """The calls of a trace; a call that other threads interrupted is joined up again."""
    calls = []
    open_calls: dict[tuple[str, str], Call] = {}
    for position, line in enumerate(trace.splitlines()):
        if resumed := RESUMED.match(line):
            call = open_calls.pop((resumed["pid"], resumed["name"]))
            result = RESULT.search(resumed["rest"])
            call.finished, call.result = position, int(result["result"]) if result else None
        elif entered := ENTERED.match(line):
            call = Call(entered["name"], entered["args"], position)
            calls.append(call)
            if line.endswith(UNFINISHED):
                open_calls[entered["pid"], entered["name"]] = call
            else:
                result = RESULT.search(entered["args"])
                call.finished, call.result = position, int(result["result"]) if result else None
    return calls


def synced(calls: list[Call]) -> dict[str, list[int]]:
    """When each path's descriptor finished an fsync; `strace -y` names the path."""
    found: dict[str, list[int]] = {}
    for call in calls:
        path = re.match(r"\d+<(.+?)>", call.args)
        if call.name in ("fsync", "fdatasync") and call.result == 0 and path:
            found.setdefault(path[1], []).append(call.finished)
    return found


def published(calls: list[Call]) -> dict[str, tuple[str, Call]]:
    """Each final path with the staged file it came from and the call that moved it."""
    found = {}
    for call in calls:
        if call.name in ("rename", "renameat", "renameat2", "link", "linkat") and call.result == 0:
            source, target = re.findall(r'"([^"]+)"', call.args)
            found[target] = (source, call)
    return found


@pytest.mark.parametrize(
    "publication",
    [
        'rename("/b/c#1", "/b/c")',
        'renameat(AT_FDCWD</>, "/b/c#1", AT_FDCWD</>, "/b/c")',
        'renameat2(AT_FDCWD</>, "/b/c#1", AT_FDCWD</>, "/b/c", 0)',
        'link("/b/c#1", "/b/c")',
        'linkat(AT_FDCWD</>, "/b/c#1", AT_FDCWD</>, "/b/c", 0)',
    ],
    ids=["rename", "renameat", "renameat2", "link", "linkat"],
)
def test_traced_calls_join_interrupted_calls_and_keep_their_order(publication: str) -> None:
    calls = traced_calls(
        "7 fsync(5</b/a#1> <unfinished ...>\n"
        "8 fsync(6</b/c#1>)  = 0\n"
        "7 <... fsync resumed>)  = 0\n"
        f"8 {publication} = 0\n"
        "9 fsync(7</b/d#1>)  = -1 EIO (Input/output error)\n"
    )
    assert [(call.name, call.entered, call.finished) for call in calls[:2]] == [
        ("fsync", 0, 2),
        ("fsync", 1, 1),
    ]
    assert synced(calls) == {"/b/a#1": [2], "/b/c#1": [1]}
    assert list(published(calls)) == ["/b/c"]
    assert published(calls)["/b/c"][0] == "/b/c#1"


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
            "-y",
            "-s",
            "512",
            "-e",
            "trace=fsync,fdatasync,rename,renameat,renameat2,link,linkat,write,writev,sendto,sendmsg",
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
    calls = traced_calls(trace.read_text())
    [answered] = [call.entered for call in calls if '"HTTP/1.1 202' in call.args]
    syncs, moves = synced(calls), published(calls)
    for path in written:
        # Synced under the staged name, moved into place, the directory synced after
        # that, and all of it before the answer's first byte goes to the socket.
        assert path in moves, path
        staged, move = moves[path]
        assert staged.startswith(path + "#"), staged
        assert staged in syncs, f"{staged} was never fsynced"
        assert min(syncs[staged]) < move.entered, path
        directory = syncs.get(path.rsplit("/", 1)[0], [])
        assert any(move.finished < done < answered for done in directory), path
