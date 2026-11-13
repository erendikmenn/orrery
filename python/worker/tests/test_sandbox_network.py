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
    landlock_abi,
    network_gap,
    policy_for,
    run_code,
)
from orrery_worker.settings import Settings, SettingsError

pytestmark = pytest.mark.anyio

TOKEN = "orrw_abcdefghijkl_" + "s" * 43

ISOLATING = (
    sys.platform.startswith("linux")
    and landlock_abi() >= LANDLOCK_NETWORK_ABI
    and network_gap() is None
)
needs_isolation = pytest.mark.skipif(
    not ISOLATING, reason="this kernel cannot isolate the network (Landlock ABI 4)"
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
    socket by path and an abstract one."""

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
    abstract = socket.socket(socket.AF_UNIX)
    name = f"\0orrery-sandbox-test-{uuid.uuid4().hex}"
    abstract.bind(name)
    sockets = [four, six, unix, abstract]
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
async def test_udp_and_socket_pairs_stay_open_as_documented(listeners: Listeners) -> None:
    # What the isolation leaves (docs/architecture.md section 10): UDP, in
    # and out, and socket pairs. A change that closes them updates the
    # documentation.
    datagrams = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    datagrams.bind(("127.0.0.1", 0))
    datagrams.settimeout(5)
    try:
        body = (
            "u = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)\n"
            f"u.sendto(b'udp', ('127.0.0.1', {datagrams.getsockname()[1]}))\n"
            "socket.socket(socket.AF_INET, socket.SOCK_DGRAM).bind(('127.0.0.1', 0))\n"
            "a, b = socket.socketpair()\n"
            "a.send(b'pair')\n"
            "assert b.recv(4) == b'pair'"
        )
        assert await escape(body, listeners) == 0
        assert datagrams.recv(16) == b"udp"
    finally:
        datagrams.close()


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
