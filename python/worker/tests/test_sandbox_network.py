"""A code evaluator's network (ADR 0043): no TCP connect or bind where the
kernel offers Landlock ABI 4, and refusal elsewhere unless the weaker
sandbox is allowed."""

from __future__ import annotations

import asyncio
import errno
import logging
import os
import socket
import subprocess
import sys
import uuid
from collections.abc import Iterator
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import pytest

import orrery_worker.__main__ as entry
from orrery_worker.evaluators import sandbox
from orrery_worker.evaluators.results import EvaluatorError
from orrery_worker.evaluators.sandbox import (
    ALLOW_WEAK_SETTING,
    LANDLOCK_NETWORK_ABI,
    SandboxPolicy,
    empty_network_gap,
    landlock_abi,
    network_gap,
    policy_for,
    run_code,
)
from orrery_worker.settings import Settings, SettingsError

pytestmark = pytest.mark.anyio

TOKEN = "orrw_abcdefghijkl_" + "s" * 43
# Linux socket flags; spelling them here keeps collection portable to macOS,
# whose socket module does not expose these Linux-only constants.
SOCK_CLOEXEC = 0x80000
SOCK_NONBLOCK = 0x800

ISOLATING = (
    sys.platform.startswith("linux")
    and landlock_abi() >= LANDLOCK_NETWORK_ABI
    and network_gap() is None
)
needs_isolation = pytest.mark.skipif(
    not ISOLATING, reason="this kernel cannot isolate the network (Landlock ABI 4)"
)
needs_empty_network = pytest.mark.skipif(
    not ISOLATING or empty_network_gap() is not None,
    reason="this host refuses an unprivileged user and network namespace",
)

# Each probe tries one way out and returns the errno it met (0: it got out).
# None of them sends a byte to an address outside this host: a refused
# connect sends no SYN.
PROBE = """
import errno, socket

def tcp(address, family=socket.AF_INET, protocol=0):
    s = socket.socket(family, socket.SOCK_STREAM, protocol)
    s.settimeout(3)
    try:
        s.connect(address)
    finally:
        s.close()

def evaluate(run, example):
    port, port6, unix, abstract = run["port"], run["port6"], run["unix"], run["abstract"]
    try:
{body}
    except OSError as error:
        return {{"score": 1, "value": error.errno or -1}}
    return {{"score": 1, "value": 0}}
"""

ESCAPES = {
    # orrery's own listeners are TCP on 127.0.0.1 (and ::1).
    "tcp-to-a-loopback-listener": "tcp(('127.0.0.1', port))",
    "tcp-to-an-ipv6-loopback-listener": "tcp(('::1', port6), socket.AF_INET6)",
    "tcp-to-an-ipv4-mapped-listener": "tcp(('::ffff:127.0.0.1', port6), socket.AF_INET6)",
    # MPTCP falls back to plain TCP on the wire; Landlock's TCP rules miss it.
    "mptcp-to-a-loopback-listener": "tcp(('127.0.0.1', port), protocol=262)",
    "sctp-to-a-loopback-address": "tcp(('127.0.0.1', port), protocol=132)",
    # TCP Fast Open connects in sendto/sendmsg, without connect.
    "fast-open-sendto": "socket.socket().sendto(b'x', 0x20000000, ('127.0.0.1', port))",
    "fast-open-sendmsg": "socket.socket().sendmsg([b'x'], [], 0x20000000, ('127.0.0.1', port))",
    "fast-open-connect-option": (
        "s = socket.socket()\n"
        "s.setsockopt(socket.IPPROTO_TCP, 30, 1)\n"
        "s.connect(('127.0.0.1', port))\n"
        "s.send(b'x')"
    ),
    # An outside address (TEST-NET-1, RFC 5737: nothing answers there).
    "tcp-to-an-outside-address": "tcp(('192.0.2.1', 443))",
    # The cloud instance metadata service, over TCP.
    "tcp-to-the-instance-metadata-address": "tcp(('169.254.169.254', 80))",
    "tcp-bind": "socket.socket().bind(('127.0.0.1', 0))",
    # listen() binds an unbound socket to an ephemeral port by itself.
    "listen-without-bind": "socket.socket().listen()",
    "smc-socket": "socket.socket(43, socket.SOCK_STREAM, 0)",
    # A Unix socket reaches local services that open TCP for their caller
    # (Docker's, a proxy's), so none is made; socketpair stays.
    "unix-socket-to-a-listener": "socket.socket(socket.AF_UNIX).connect(unix)",
    "abstract-unix-socket-to-a-listener": "socket.socket(socket.AF_UNIX).connect(abstract)",
    "inet-socket-pair": "socket.socketpair(socket.AF_INET)",
    "tipc-socket-pair": "socket.socketpair(30)",
    "io-uring": (
        "import ctypes\n"
        "libc = ctypes.CDLL(None, use_errno=True)\n"
        "libc.syscall.restype = ctypes.c_long\n"
        "params = ctypes.create_string_buffer(120)\n"
        "if libc.syscall(ctypes.c_ulong(425), ctypes.c_ulong(4), params) < 0:\n"
        "    raise OSError(ctypes.get_errno(), 'io_uring_setup')"
    ),
}


def probe(body: str) -> str:
    return PROBE.format(body="".join(f"        {line}\n" for line in body.splitlines()))


@dataclass
class Listeners:
    """Listeners outside the evaluator: TCP on 127.0.0.1 and ::1, a Unix
    socket by path and, on Linux, an abstract one."""

    port: int
    port6: int
    unix: str
    abstract: str
    sockets: list[socket.socket]

    def accepted(self) -> int:
        """Connections accepted since the last call."""
        count = 0
        for sock in self.sockets:
            while True:
                try:
                    conn, _ = sock.accept()
                except BlockingIOError:
                    break
                conn.close()
                count += 1
        return count


@pytest.fixture
def listeners(tmp_path: Path) -> Iterator[Listeners]:
    four = socket.socket()
    four.bind(("127.0.0.1", 0))
    six = socket.socket(socket.AF_INET6)
    six.bind(("::1", 0))
    unix = socket.socket(socket.AF_UNIX)
    path = str(tmp_path / "listener.sock")
    unix.bind(path)
    sockets = [four, six, unix]
    name = ""
    if sys.platform.startswith("linux"):
        abstract = socket.socket(socket.AF_UNIX)
        name = f"\0orrery-sandbox-test-{uuid.uuid4().hex}"
        abstract.bind(name)
        sockets.append(abstract)
    for sock in sockets:
        sock.listen(16)
        sock.setblocking(False)
    yield Listeners(four.getsockname()[1], six.getsockname()[1], path, name, sockets)
    for sock in sockets:
        sock.close()


async def escape(body: str, at: Listeners, policy: SandboxPolicy | None = None) -> int:
    """The errno the probe ``body`` met inside the evaluator (0: none)."""
    result = await run_code(
        probe(body),
        {"port": at.port, "port6": at.port6, "unix": at.unix, "abstract": at.abstract},
        None,
        timeout_seconds=10,
        memory_mb=512,
        policy=policy,
    )
    return int(result["value"])


@needs_isolation
@pytest.mark.parametrize("name", list(ESCAPES))
async def test_a_code_evaluator_opens_no_tcp_connection_or_listener(
    name: str, listeners: Listeners
) -> None:
    # Decision K8 / open question 12: a code evaluator reached orrery's
    # listeners, other hosts and, on a cloud host, the instance metadata
    # service over TCP. Each way out now ends in EACCES before a byte is
    # sent, and the listeners accept nothing.
    started = asyncio.get_running_loop().time()
    found = await escape(ESCAPES[name], listeners)
    assert found == errno.EACCES, f"{name}: {errno.errorcode.get(found, found)}"
    assert asyncio.get_running_loop().time() - started < 8
    await asyncio.sleep(0.2)
    assert listeners.accepted() == 0


@needs_isolation
@pytest.mark.parametrize("namespace", [False, True], ids=["tcp-only", "empty-network"])
@pytest.mark.parametrize("method", ["sendto", "sendmsg", "connect"])
@pytest.mark.parametrize(
    ("kind", "protocol"),
    [
        (socket.SOCK_DGRAM, 0),
        (socket.SOCK_RAW, 0),
        (socket.SOCK_DGRAM | SOCK_NONBLOCK, 1),
        (socket.SOCK_RAW | SOCK_CLOEXEC, 1),
    ],
    ids=["datagram", "raw-alias", "nonblocking-datagram", "cloexec-raw-alias"],
)
async def test_a_socket_pair_cannot_send_to_an_external_unix_socket(
    tmp_path: Path, namespace: bool, method: str, kind: int, protocol: int
) -> None:
    # Regression (CWE-653): Unix datagram pairs can address a pathname peer
    # outside their pair and network namespace. SOCK_RAW aliases SOCK_DGRAM.
    if namespace and empty_network_gap() is not None:
        pytest.skip("this host refuses an unprivileged user and network namespace")
    source = """
import socket
def evaluate(run, example):
    try:
        a, b = socket.socketpair(socket.AF_UNIX, run["kind"], run["protocol"])
        if run["method"] == "sendto":
            a.sendto(b"pair-probe", run["path"])
        elif run["method"] == "sendmsg":
            a.sendmsg([b"pair-probe"], [], 0, run["path"])
        else:
            a.connect(run["path"])
            a.send(b"pair-probe")
    except OSError as error:
        return {"score": 1, "value": error.errno}
    return {"score": 1, "value": 0}
"""
    with socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as receiver:
        path = str(tmp_path / "datagram.sock")
        receiver.bind(path)
        receiver.setblocking(False)
        result = await run_code(
            source,
            {"path": path, "kind": kind, "protocol": protocol, "method": method},
            None,
            timeout_seconds=5,
            memory_mb=256,
            policy=SandboxPolicy(isolate_network=True, empty_network=namespace),
        )
        assert result["value"] == errno.EACCES
        with pytest.raises(BlockingIOError):
            receiver.recv(16)


@needs_isolation
@pytest.mark.parametrize("kind", [socket.SOCK_STREAM, socket.SOCK_SEQPACKET])
@pytest.mark.parametrize("flags", [0, SOCK_CLOEXEC | SOCK_NONBLOCK])
@pytest.mark.parametrize("protocol", [0, 1])
async def test_connected_socket_pairs_keep_their_in_process_messages(
    kind: int, flags: int, protocol: int
) -> None:
    source = """
import socket
def evaluate(run, example):
    a, b = socket.socketpair(socket.AF_UNIX, run["kind"], run["protocol"])
    a.send(b"pair-control")
    return {"score": int(b.recv(12) == b"pair-control")}
"""
    result = await run_code(
        source,
        {"kind": kind | flags, "protocol": protocol},
        None,
        timeout_seconds=5,
        memory_mb=256,
    )
    assert result["score"] == 1


@needs_isolation
async def test_a_duplex_multiprocessing_pipe_still_works() -> None:
    source = """
from multiprocessing.connection import Pipe
def evaluate(run, example):
    a, b = Pipe(duplex=True)
    a.send({"answer": 42})
    return {"score": int(b.recv() == {"answer": 42})}
"""
    result = await run_code(source, {}, None, timeout_seconds=5, memory_mb=256)
    assert result["score"] == 1


@pytest.fixture
def datagrams() -> Iterator[socket.socket]:
    """A UDP port outside the evaluator."""
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    sock.bind(("127.0.0.1", 0))
    sock.settimeout(1)
    yield sock
    sock.close()


def udp_body(*addresses: tuple[str, int]) -> str:
    # A datagram to each address, then a port of its own and a socket pair;
    # the errno of each send, in order, as one number (0: all were sent).
    return (
        "u = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)\n"
        "found = 0\n"
        f"for address in {list(addresses)!r}:\n"
        "    try:\n"
        "        u.sendto(b'udp', address)\n"
        "        found *= 1000\n"
        "    except OSError as error:\n"
        "        found = found * 1000 + error.errno\n"
        "socket.socket(socket.AF_INET, socket.SOCK_DGRAM).bind(('0.0.0.0', 0))\n"
        "a, b = socket.socketpair()\n"
        "a.send(b'pair')\n"
        "assert b.recv(4) == b'pair'\n"
        "if found:\n"
        "    raise OSError(found, 'udp')"
    )


def received(sock: socket.socket) -> list[bytes]:
    got = []
    try:
        while True:
            got.append(sock.recv(16))
    except TimeoutError:
        return got


@needs_empty_network
async def test_an_empty_network_namespace_closes_udp(
    listeners: Listeners, datagrams: socket.socket
) -> None:
    # Review of ADR 0043: UDP stayed open, in and out (a datagram to any
    # address, a port of its own), on the premise that unprivileged user
    # namespaces are refused here; they are not. In its empty network
    # namespace every datagram now ends in ENETUNREACH and none arrives, and
    # a port of its own is reachable from no other namespace; socket pairs
    # stay.
    # TEST-NET-1 (RFC 5737): even an unrefused datagram there reaches nobody.
    body = udp_body(("127.0.0.1", datagrams.getsockname()[1]), ("192.0.2.1", 53))
    found = await escape(body, listeners)
    assert divmod(found, 1000) == (errno.ENETUNREACH, errno.ENETUNREACH)
    assert received(datagrams) == []


@needs_empty_network
async def test_the_source_holds_no_capability_over_its_namespace(listeners: Listeners) -> None:
    # The user namespace hands the child every capability over it; were they
    # kept, the source could configure its network namespace (bring its
    # loopback up, reach netfilter). It holds none, and bringing the
    # loopback up is refused.
    body = (
        "with open('/proc/self/status') as status:\n"
        "    held = {l.split(':')[0]: int(l.split()[1], 16) for l in status\n"
        "            if l.startswith(('CapEff', 'CapPrm', 'CapInh', 'CapAmb'))}\n"
        "if any(held.values()):\n"
        "    raise OSError(1000, repr(held))\n"
        "import fcntl, struct\n"
        "flags = struct.pack('16sH14s', b'lo', 0x1 | 0x40, b'')  # IFF_UP | IFF_RUNNING\n"
        "u = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)\n"
        "fcntl.ioctl(u.fileno(), 0x8914, flags)  # SIOCSIFFLAGS"
    )
    assert await escape(body, listeners) == errno.EPERM


@needs_empty_network
async def test_the_fork_limit_does_not_grow_when_the_users_other_processes_end(
    tmp_path: Path,
) -> None:
    # Red-team round 7 counted 129 forks of a burst of 200 (MAX_TASKS is 128):
    # RLIMIT_NPROC counts every process of the worker's user, so the room the
    # child measured as it started grew by each of its user's processes that
    # ended during the job. In its own user namespace it is now bounded by
    # what it started itself. Here 40 processes of this user end after the
    # child started and before its burst.
    ready, go = tmp_path / "ready", tmp_path / "go"
    source = (
        "import os, time\n"
        "def evaluate(run, example):\n"
        "    open(run['ready'], 'w').close()\n"
        "    deadline = time.monotonic() + 15\n"
        "    while not os.path.exists(run['go']) and time.monotonic() < deadline:\n"
        "        time.sleep(0.05)\n"
        "    made, pids = 0, []\n"
        "    for _ in range(200):\n"
        "        try:\n"
        "            pid = os.fork()\n"
        "        except OSError:\n"
        "            break\n"
        "        if pid == 0:\n"
        "            time.sleep(0.5)\n"
        "            os._exit(0)\n"
        "        pids.append(pid)\n"
        "        made += 1\n"
        "    for pid in pids:\n"
        "        os.waitpid(pid, 0)\n"
        "    return {'score': 1, 'value': made}\n"
    )
    helpers = [subprocess.Popen(["sleep", "60"]) for _ in range(40)]
    try:
        job = asyncio.ensure_future(
            run_code(
                source,
                {"ready": str(ready), "go": str(go)},
                None,
                timeout_seconds=20,
                memory_mb=256,
            )
        )
        for _ in range(200):
            if ready.exists() or job.done():
                break
            await asyncio.sleep(0.05)
        assert ready.exists()
    finally:
        for helper in helpers:
            helper.kill()  # exact PIDs this test started
            helper.wait()
    go.touch()
    result = await job
    assert result["value"] == sandbox.MAX_TASKS


@needs_isolation
async def test_udp_stays_open_where_the_host_refuses_the_namespace(
    listeners: Listeners, datagrams: socket.socket
) -> None:
    # What the isolation leaves where unprivileged user namespaces are
    # refused (docs/architecture.md section 10): UDP, in and out, and socket
    # pairs. A change that closes them updates the documentation.
    tcp_only = SandboxPolicy(isolate_network=True, empty_network=False)
    body = udp_body(("127.0.0.1", datagrams.getsockname()[1]))
    assert await escape(body, listeners, tcp_only) == 0
    assert received(datagrams) == [b"udp"]


def namespace_refusal_errno(flags: int) -> int:
    """The current host's refusal, observed in an empty interpreter."""
    source = """
import os, sys
try:
    os.unshare(int(sys.argv[1]))
except OSError as error:
    sys.exit(error.errno)
"""
    done = subprocess.run(
        [sys.executable, "-I", "-c", source, str(flags)],
        env={},
        capture_output=True,
        timeout=30,
        check=False,
    )
    assert done.stdout == b""
    assert done.stderr == b""
    assert done.returncode != 0
    return done.returncode


@needs_empty_network
async def test_a_child_that_cannot_enter_the_empty_network_runs_no_source(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    # The worker probed the namespace as it started; a child refused it later
    # fails closed instead of running with UDP open (here, flags no kernel
    # accepts).
    # A policy may refuse unshare before the kernel validates its flags.
    # Preserve the real kernel check and compare with its observed refusal.
    refusal = namespace_refusal_errno(0x1)
    monkeypatch.setattr(sandbox, "EMPTY_NETWORK_FLAGS", 0x1)
    mark = tmp_path / "ran"
    source = f"open({str(mark)!r}, 'w').close()\ndef evaluate(run, example):\n    return 1\n"
    with pytest.raises(EvaluatorError) as raised:
        await run_code(
            source,
            {},
            None,
            timeout_seconds=5,
            memory_mb=256,
            policy=SandboxPolicy(isolate_network=True, empty_network=True),
        )
    if refusal < 0:
        assert raised.value.public == "the code evaluator's process failed"
        assert f"signal {-refusal}" in raised.value.detail
    else:
        assert raised.value.public == "the code sandbox could not isolate the network"
        assert f"an empty network namespace failed (errno {refusal})" in raised.value.detail
    assert not mark.exists()


async def test_the_weaker_sandbox_leaves_tcp_and_unix_sockets_open(listeners: Listeners) -> None:
    # What ORRERY_WORKER_ALLOW_WEAK_CODE_SANDBOX gives up where the kernel
    # lacks the isolation: the child enters no network rules.
    weak = SandboxPolicy(isolate_network=False)
    for name in ("tcp-to-a-loopback-listener", "unix-socket-to-a-listener"):
        assert await escape(ESCAPES[name], listeners, weak) == 0
    await asyncio.sleep(0.2)
    assert listeners.accepted() == 2


@needs_isolation
async def test_a_child_that_cannot_isolate_the_network_runs_no_source(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    # The child checks the ABI itself and fails closed: a kernel older than
    # the parent assumed (here, an ABI no kernel has) runs nothing.
    monkeypatch.setattr(sandbox, "LANDLOCK_NETWORK_ABI", 10_000)
    mark = tmp_path / "ran"
    source = f"open({str(mark)!r}, 'w').close()\ndef evaluate(run, example):\n    return 1\n"
    with pytest.raises(EvaluatorError) as raised:
        await run_code(
            source,
            {},
            None,
            timeout_seconds=5,
            memory_mb=256,
            policy=SandboxPolicy(isolate_network=True),
        )
    assert raised.value.public == "the code sandbox could not isolate the network"
    assert "TCP rules need 10000" in raised.value.detail
    assert not mark.exists()


async def test_a_refused_worker_starts_no_process(monkeypatch: pytest.MonkeyPatch) -> None:
    async def never(*args: Any, **kwargs: Any) -> Any:
        raise AssertionError("a refused code evaluator started a process")

    monkeypatch.setattr(asyncio, "create_subprocess_exec", never)
    refused = SandboxPolicy(isolate_network=False, refusal="refused: why")
    with pytest.raises(EvaluatorError) as raised:
        await run_code("x", {}, None, timeout_seconds=5, memory_mb=256, policy=refused)
    assert raised.value.public == "code evaluators are refused on this worker"
    assert raised.value.detail == "refused: why"


@pytest.mark.parametrize(
    ("gap", "allow_weak", "state"),
    [
        (None, False, "network-isolated"),
        (None, True, "network-isolated"),
        ("this kernel offers Landlock ABI 3", False, "refused"),
        ("this kernel offers Landlock ABI 3", True, "weak"),
    ],
    ids=["capable", "capable-allowing-weak", "incapable", "incapable-allowing-weak"],
)
def test_the_policy_isolates_where_it_can_and_refuses_unless_allowed(
    monkeypatch: pytest.MonkeyPatch, gap: str | None, allow_weak: bool, state: str
) -> None:
    monkeypatch.setattr(sandbox, "network_gap", lambda: gap)
    policy = policy_for(allow_weak)
    assert policy.state == state
    assert policy.isolate_network is (gap is None)
    if state == "refused":
        assert policy.refusal is not None
        assert gap is not None
        assert gap in policy.refusal
        assert f"{ALLOW_WEAK_SETTING}=true" in policy.refusal
    else:
        assert policy.refusal is None


@pytest.mark.parametrize(
    ("gap", "namespace_gap", "empty"),
    [
        (None, None, True),
        (None, "an unprivileged user and network namespace was refused (x)", False),
        ("this kernel offers Landlock ABI 3", None, False),
    ],
    ids=["namespace", "no-namespace", "no-isolation"],
)
@pytest.mark.parametrize("allow_weak", [False, True], ids=["strict", "allowing-weak"])
def test_the_empty_network_comes_with_the_isolation_where_the_host_allows_it(
    monkeypatch: pytest.MonkeyPatch,
    gap: str | None,
    namespace_gap: str | None,
    empty: bool,
    allow_weak: bool,
) -> None:
    monkeypatch.setattr(sandbox, "network_gap", lambda: gap)
    monkeypatch.setattr(sandbox, "empty_network_gap", lambda: namespace_gap)
    policy = policy_for(allow_weak)
    assert policy.empty_network is empty
    assert policy.isolate_network is (gap is None)


@pytest.mark.parametrize(
    "refusal", ["Invalid argument", "Operation not permitted"], ids=["einval", "eperm"]
)
def test_the_namespace_probe_says_why_the_host_refuses_it(
    monkeypatch: pytest.MonkeyPatch, refusal: str
) -> None:
    empty_network_gap.cache_clear()
    try:

        def refused(args: list[str], **kwargs: Any) -> subprocess.CompletedProcess[str]:
            assert kwargs["env"] == {}
            return subprocess.CompletedProcess(args, 1, "", refusal + "\n")

        monkeypatch.setattr(sys, "platform", "linux")
        monkeypatch.setattr(sandbox.subprocess, "run", refused)
        assert empty_network_gap() == (
            f"an unprivileged user and network namespace was refused ({refusal})"
        )
        empty_network_gap.cache_clear()
        monkeypatch.setattr(sys, "platform", "darwin")
        assert empty_network_gap() == "this worker runs on darwin"
    finally:
        empty_network_gap.cache_clear()


@pytest.mark.skipif(not sys.platform.startswith("linux"), reason="Linux unshare probe")
def test_the_namespace_probe_rejects_invalid_flags_on_this_host(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    empty_network_gap.cache_clear()
    try:
        monkeypatch.setattr(sandbox, "EMPTY_NETWORK_FLAGS", 0x1)
        gap = empty_network_gap()
        assert gap is not None
        assert gap.startswith("an unprivileged user and network namespace was refused (")
    finally:
        empty_network_gap.cache_clear()


@pytest.mark.parametrize(
    ("platform", "machine", "abi", "expected"),
    [
        ("darwin", "arm64", 0, "this worker runs on darwin"),
        ("linux", "riscv64", 6, "does not know riscv64 machines"),
        ("linux", "x86_64", 0, "this kernel offers no Landlock"),
        ("linux", "aarch64", 3, "this kernel offers Landlock ABI 3"),
        ("linux", "x86_64", 4, None),
        ("linux", "aarch64", 8, None),
    ],
    ids=["darwin", "riscv64", "no-landlock", "abi-3", "x86_64-abi-4", "aarch64-abi-8"],
)
def test_the_gap_names_what_the_host_lacks(
    monkeypatch: pytest.MonkeyPatch, platform: str, machine: str, abi: int, expected: str | None
) -> None:
    class Uname:
        pass

    uname = Uname()
    uname.machine = machine  # type: ignore[attr-defined]
    monkeypatch.setattr(sys, "platform", platform)
    monkeypatch.setattr(sandbox.os, "uname", lambda: uname)
    monkeypatch.setattr(sandbox, "landlock_abi", lambda: abi)
    network_gap.cache_clear()
    try:
        gap = network_gap()
    finally:
        network_gap.cache_clear()
    if expected is None:
        assert gap is None
    else:
        assert gap is not None
        assert expected in gap


@pytest.mark.parametrize(
    ("namespace_gap", "message"),
    [
        (None, "code evaluators run network-isolated, UDP closed"),
        ("refused here", "code evaluators run network-isolated, UDP open"),
    ],
    ids=["udp-closed", "udp-open"],
)
def test_the_worker_says_whether_udp_is_closed_as_it_starts(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
    namespace_gap: str | None,
    message: str,
) -> None:
    monkeypatch.setattr(sandbox, "network_gap", lambda: None)
    monkeypatch.setattr(sandbox, "empty_network_gap", lambda: namespace_gap)
    settings = Settings(url="http://x", token=TOKEN, worker_id="w")
    with caplog.at_level(logging.INFO, logger="orrery_worker"):
        entry._code_sandbox(settings)
    [line] = [r for r in caplog.records if r.name == "orrery_worker"]
    assert line.levelno == logging.INFO
    assert line.getMessage() == message
    assert getattr(line, "error", None) == namespace_gap


def test_the_setting_is_a_boolean_off_by_default() -> None:
    assert Settings.from_env({"ORRERY_WORKER_TOKEN": TOKEN}).allow_weak_code_sandbox is False
    for text, value in [("true", True), ("1", True), ("YES", True), ("false", False), ("0", False)]:
        env = {"ORRERY_WORKER_TOKEN": TOKEN, ALLOW_WEAK_SETTING: text}
        assert Settings.from_env(env).allow_weak_code_sandbox is value
    with pytest.raises(SettingsError, match=ALLOW_WEAK_SETTING):
        Settings.from_env({"ORRERY_WORKER_TOKEN": TOKEN, ALLOW_WEAK_SETTING: "maybe"})


@pytest.mark.parametrize(
    ("gap", "allow_weak", "message"),
    [
        ("no Landlock here", False, "code evaluators are refused"),
        ("no Landlock here", True, "code evaluators run without network isolation"),
        (None, False, None),
    ],
    ids=["refused", "weak", "network-isolated"],
)
def test_the_worker_says_how_code_evaluators_run_as_it_starts(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
    gap: str | None,
    allow_weak: bool,
    message: str | None,
) -> None:
    monkeypatch.setattr(sandbox, "network_gap", lambda: gap)
    monkeypatch.setattr(sandbox, "_configured", None)
    settings = Settings(
        url="http://x", token=TOKEN, worker_id="w", allow_weak_code_sandbox=allow_weak
    )
    with caplog.at_level(logging.WARNING, logger="orrery_worker"):
        entry._code_sandbox(settings)
    assert sandbox.current_policy() == policy_for(allow_weak)
    lines = [r for r in caplog.records if r.name == "orrery_worker"]
    if message is None:
        assert lines == []
    else:
        [line] = lines
        assert line.getMessage().startswith(message)
        assert "no Landlock here" in str(line.error)  # type: ignore[attr-defined]


def test_the_sandbox_tests_run_where_the_kernel_cannot_isolate_the_network() -> None:
    # Review of ADR 0043: run_code refuses by default where the kernel cannot
    # isolate the network, so the sandbox's other tests failed on macOS and
    # on Linux before 6.7 (52 of them). Under a simulated old kernel they
    # run the weaker sandbox, as conftest.py's policy allows, and pass.
    tests = Path(__file__).parent
    done = subprocess.run(
        [
            sys.executable,
            "-m",
            "pytest",
            "-q",
            "-p",
            "old_kernel",
            "-p",
            "no:cacheprovider",
            # Leaves out the three that wait seconds for a limit.
            "-k",
            "not runaway_code and not slack_past and not fork_burst",
            str(tests / "test_sandbox_contract.py"),
            str(tests / "test_evaluators.py"),
        ],
        cwd=tests.parents[1],
        env={**os.environ, "PYTHONPATH": str(tests)},
        capture_output=True,
        text=True,
        timeout=600,
        check=False,
    )
    assert done.returncode == 0, done.stdout[-4000:]
    assert "refused on this worker" not in done.stdout
    assert " passed" in done.stdout
