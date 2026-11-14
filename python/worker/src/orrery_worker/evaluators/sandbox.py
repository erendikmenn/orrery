"""Code evaluators in a separate process (docs/architecture.md section 10).

``evaluate(run, example)`` runs in a fresh ``python -I`` interpreter (no
``PYTHON*`` variables, no user site, no script directory on the path)
with an empty environment, so no credential can leak through it, in a
temporary working directory removed afterwards, in a session of its own.
Before the evaluator's source runs, the child lowers its own limits, soft
and hard alike (so the source cannot raise them): CPU seconds (the
timeout), address space (the memory limit, where the platform enforces
it: Linux), file size, open files, core dumps and, where ``/proc`` shows
its user's processes, the processes and threads it may start
(:data:`MAX_TASKS` beyond those its user has: a fork bomb stops there;
root is exempt; in the empty network namespace below, exactly
:data:`MAX_TASKS`, however many of its user's other processes end). On
Linux with Landlock (5.13 and later) it then enters a Landlock domain of its own (with
``no_new_privs``), so the kernel refuses it the environments, memory and
descriptors of every process outside: the worker's token and orrery's
keys in their ``/proc/<pid>/environ`` included. The parent kills the
whole session after the wall-clock limit. The run and example go in as
JSON on stdin; the result comes back as JSON on stdout, at most
:data:`MAX_OUTPUT_BYTES` (the source's own prints go to stderr, of which
the last :data:`MAX_STDERR_BYTES` are kept for the error message).

Network (ADR 0043): where the kernel offers Landlock ABI 4 (Linux 6.7 and
later) on an architecture the filter below knows, the same domain refuses
the child every TCP ``connect`` and ``bind``, and a seccomp filter closes
what those rules leave open: sockets other than netlink, TCP and UDP
(MPTCP, SCTP, SMC, Unix sockets, which reach services such as Docker's,
and the rest; connected Unix stream and seqpacket pairs stay), TCP Fast Open (``MSG_FASTOPEN``,
which connects without ``connect``), ``listen`` (whose automatic bind
would accept connections) and io_uring (which would make sockets past the
filter). Where the host lets an unprivileged process make a user namespace
(:func:`empty_network_gap`, probed as the worker starts), the child first
enters an empty network namespace too, whose only interface is a loopback
that is down, so UDP and every other route out end in ``ENETUNREACH``, and
drops the capabilities the new user namespace gave it; UDP stays open
where the host refuses it. A child that cannot enter all of it
runs no source. Where the
kernel lacks it, the worker refuses code evaluators
(:func:`configure`) unless ``ORRERY_WORKER_ALLOW_WEAK_CODE_SANDBOX``
allows the weaker sandbox, which leaves the network open.

This prevents accidents (credential leaks through the environment,
runaway loops, memory blowups, fork bombs, TCP connections), not attacks:
it is not a security boundary (the file system stays reachable, UDP too
where the host refuses the namespace, and the source can signal the
worker's process tree).
"""

from __future__ import annotations

import asyncio
import contextlib
import json
import os
import signal
import subprocess
import sys
import tempfile
from dataclasses import dataclass
from functools import cache
from typing import Any

from orrery_worker.evaluators.results import EvaluatorError, cut

#: The largest result (JSON) read back.
MAX_OUTPUT_BYTES = 1024 * 1024
#: The end of the evaluator's stderr kept for error messages.
MAX_STDERR_BYTES = 16 * 1024
#: The largest input (the run and example as JSON).
MAX_INPUT_BYTES = 32 * 1024 * 1024
#: The largest file the evaluator may write.
MAX_FILE_BYTES = 16 * 1024 * 1024
#: The most processes and threads the evaluator may add to those its user
#: already has (RLIMIT_NPROC counts them per user; Linux, not for root).
MAX_TASKS = 128
#: Seconds the wall clock allows beyond the CPU limit (start-up, I/O).
WALL_SLACK_SECONDS = 2.0
#: The Landlock ABI whose rules cover TCP connect and bind (Linux 6.7).
LANDLOCK_NETWORK_ABI = 4
#: ``unshare`` flags of the empty network namespace: CLONE_NEWUSER (which an
#: unprivileged process needs for the other) and CLONE_NEWNET.
EMPTY_NETWORK_FLAGS = 0x10000000 | 0x40000000
#: The setting that lets a worker whose kernel cannot isolate the network
#: run code evaluators anyway.
ALLOW_WEAK_SETTING = "ORRERY_WORKER_ALLOW_WEAK_CODE_SANDBOX"
#: The seccomp filter's audit architecture and system call numbers, by
#: machine: socket, socketpair, listen, sendto, sendmsg, sendmmsg, io_uring_setup.
SECCOMP_ARCHES: dict[str, dict[str, int]] = {
    "x86_64": {
        "arch": 0xC000003E,
        "socket": 41,
        "socketpair": 53,
        "listen": 50,
        "sendto": 44,
        "sendmsg": 46,
        "sendmmsg": 307,
        "io_uring_setup": 425,
        "x32": 1,
    },
    "aarch64": {
        "arch": 0xC00000B7,
        "socket": 198,
        "socketpair": 199,
        "listen": 201,
        "sendto": 206,
        "sendmsg": 211,
        "sendmmsg": 269,
        "io_uring_setup": 425,
        "x32": 0,
    },
}

# Runs in the child. It sets its limits first, then reads its input, then
# runs the source with print() going to stderr, and writes one JSON object
# to the real stdout. Kept free of imports beyond the standard library.
BOOTSTRAP = r"""
import json, os, resource, sys, traceback

def _limit(name, value):
    which = getattr(resource, name, None)
    if which is None:
        return
    try:
        resource.setrlimit(which, (value, value))
    except (ValueError, OSError):
        pass

def _seccomp(libc, ctypes, calls):
    # A filter for what Landlock's TCP rules leave open: sockets other than
    # netlink, TCP and UDP (MPTCP and SCTP connect past the rules; a Unix
    # socket reaches local services that connect for it, such as Docker's;
    # connected Unix stream/seqpacket pairs stay), TCP Fast Open (sendto/sendmsg with MSG_FASTOPEN
    # connects without connect), listen (its automatic bind accepts
    # connections) and io_uring (it makes sockets the filter never sees). A
    # system call of another architecture ends the process. Refusals are
    # EACCES, like Landlock's.
    allow, deny, kill = 0x7FFF0000, 0x00050000 | 13, 0x80000000
    load, equal, test, above, ret, mask = 0x20, 0x15, 0x45, 0x35, 0x06, 0x54
    fastopen = 0x20000000
    code, labels = [], {}

    def op(kind, k=0, yes=None, no=None):
        code.append([kind, yes, no, k])

    def at(name):
        labels[name] = len(code)

    def arg(i):
        return 16 + 8 * i  # the low half of argument i (little-endian)

    op(load, 4)
    op(equal, calls["arch"], None, "kill")
    op(load, 0)
    if calls["x32"]:
        op(above, 0x40000000, "deny")
    op(equal, calls["socket"], "socket")
    op(equal, calls["socketpair"], "pair")
    op(equal, calls["listen"], "deny")
    op(equal, calls["io_uring_setup"], "deny")
    op(equal, calls["sendto"], "flags3")
    op(equal, calls["sendmmsg"], "flags3")
    op(equal, calls["sendmsg"], "flags2")
    op(ret, allow)
    at("flags3")
    op(load, arg(3))
    op(test, fastopen, "deny", "allow")
    at("flags2")
    op(load, arg(2))
    op(test, fastopen, "deny", "allow")
    at("socket")
    op(load, arg(0))
    op(equal, 16, "allow")  # AF_NETLINK
    op(equal, 2, "inet")  # AF_INET
    op(equal, 10, "inet")  # AF_INET6
    op(ret, deny)
    at("inet")
    op(load, arg(1))
    op(mask, 0xF)  # the type without SOCK_NONBLOCK and SOCK_CLOEXEC
    op(equal, 1, "stream")
    op(equal, 2, "datagram")
    op(ret, deny)
    at("stream")
    op(load, arg(2))
    op(equal, 0, "allow")
    op(equal, 6, "allow", "deny")  # IPPROTO_TCP
    at("datagram")
    op(load, arg(2))
    op(equal, 0, "allow")
    op(equal, 17, "allow", "deny")  # IPPROTO_UDP
    at("pair")
    op(load, arg(0))
    op(equal, 1, "pair-type", "deny")  # AF_UNIX; other families can reach outside peers
    at("pair-type")
    op(load, arg(1))
    op(mask, 0xF)  # preserve SOCK_NONBLOCK and SOCK_CLOEXEC
    op(equal, 1, "pair-protocol")  # SOCK_STREAM: fixed peer
    op(equal, 5, "pair-protocol", "deny")  # SOCK_SEQPACKET: fixed peer
    # SOCK_DGRAM (and Linux's SOCK_RAW alias) can send or connect to an
    # external pathname socket even inside an empty network namespace.
    at("pair-protocol")
    op(load, arg(2))
    op(equal, 0, "allow")
    op(equal, 1, "allow", "deny")  # PF_UNIX
    at("allow")
    op(ret, allow)
    at("deny")
    op(ret, deny)
    at("kill")
    op(ret, kill)

    class Instruction(ctypes.Structure):
        _fields_ = [("code", ctypes.c_ushort), ("jt", ctypes.c_ubyte),
                    ("jf", ctypes.c_ubyte), ("k", ctypes.c_uint32)]

    class Program(ctypes.Structure):
        _fields_ = [("len", ctypes.c_ushort), ("filter", ctypes.POINTER(Instruction))]

    def jump(index, label):
        return 0 if label is None else labels[label] - index - 1

    rows = [Instruction(kind, jump(i, yes), jump(i, no), k)
            for i, (kind, yes, no, k) in enumerate(code)]
    table = (Instruction * len(rows))(*rows)
    program = Program(len(rows), table)
    word = ctypes.c_ulong
    if libc.prctl(ctypes.c_int(22), word(2), ctypes.byref(program), word(0), word(0)) != 0:
        return "the seccomp filter was refused (errno %d)" % ctypes.get_errno()
    return None

def _scope(network, tasks):
    # A Landlock domain of its own (Linux 5.13 and later): the kernel then
    # refuses this process and its children access to every process outside
    # the domain, so the environments, memory and descriptors of the worker,
    # orrery and the user's other processes are out of reach
    # (/proc/<pid>/environ, ptrace, process_vm_readv). The ruleset handles
    # making block devices, which needs CAP_MKNOD anyway, so file access is
    # unchanged, and, when the network is isolated, TCP bind and connect
    # (ABI 4) with no rule allowing any port, plus the seccomp filter above.
    # Without Landlock this is a no-op unless the network must be isolated;
    # then it returns why it could not be, and the source does not run.
    isolate = network is not None
    if not sys.platform.startswith("linux"):
        return "Landlock is Linux's" if isolate else None
    try:
        import ctypes
        libc = ctypes.CDLL(None, use_errno=True)
    except (ImportError, OSError):
        return "libc does not load" if isolate else None
    word = ctypes.c_ulong
    libc.syscall.restype = ctypes.c_long
    if isolate:
        abi = libc.syscall(word(444), None, word(0), word(1))
        if abi < network["abi"]:
            return "this kernel's Landlock ABI is %d; TCP rules need %d" % (max(abi, 0),
                                                                            network["abi"])
        if network["namespace"]:
            # An empty network namespace (its loopback down): UDP and every
            # other route out end in ENETUNREACH. The user namespace it
            # needs grants capabilities only over namespaces of its own.
            try:
                os.unshare(network["namespace"])
            except OSError as error:
                return "an empty network namespace failed (errno %d)" % error.errno
            # In a user namespace of its own the kernel also counts the
            # processes and threads of this namespace against RLIMIT_NPROC:
            # this process and exactly ``tasks`` more, whatever its user's
            # other processes do (the limit set before, relative to their
            # count when it was taken, still bounds the user's).
            _limit("RLIMIT_NPROC", tasks + 1)
            # The new user namespace hands this process every capability
            # over it (AppArmor's restriction of unprivileged namespaces
            # merely refuses their use on some hosts); dropped here, so the
            # source cannot configure its namespace (bring its loopback up,
            # reach netfilter); with no_new_privs nothing regains them.
            header = (ctypes.c_uint32 * 2)(0x20080522, 0)  # _LINUX_CAPABILITY_VERSION_3
            data = (ctypes.c_uint32 * 6)()
            if libc.capset(header, data) != 0:
                return "dropping capabilities failed (errno %d)" % ctypes.get_errno()

    def failed(what):
        return "%s failed (errno %d)" % (what, ctypes.get_errno()) if isolate else None

    # LANDLOCK_ACCESS_FS_MAKE_BLOCK; LANDLOCK_ACCESS_NET_BIND_TCP | _CONNECT_TCP
    handled = (ctypes.c_uint64 * 2)(1 << 11, 3)
    ruleset = libc.syscall(word(444), handled, word(16 if isolate else 8), word(0))
    if ruleset < 0:
        return failed("landlock_create_ruleset")
    try:
        if libc.prctl(ctypes.c_int(38), word(1), word(0), word(0), word(0)) != 0:
            return failed("no_new_privs")
        if libc.syscall(word(446), word(ruleset), word(0)) != 0:
            return failed("landlock_restrict_self")
    finally:
        os.close(ruleset)
    return _seccomp(libc, ctypes, network) if isolate else None

def _tasks():
    # The processes and threads of this real user, which RLIMIT_NPROC
    # counts (0 without /proc).
    try:
        names = os.listdir("/proc")
    except OSError:
        return 0
    uid, count = os.getuid(), 0
    for name in names:
        if not name.isdigit():
            continue
        owner = threads = None
        try:
            with open("/proc/" + name + "/status") as status:
                for line in status:
                    if line.startswith("Uid:"):
                        owner = int(line.split()[1])
                    elif line.startswith("Threads:"):
                        threads = int(line.split()[1])
                        break
        except (OSError, ValueError, IndexError):
            continue
        if owner == uid:
            count += threads or 1
    return count

def _main():
    limits = json.loads(sys.argv[1])
    _limit("RLIMIT_CPU", limits["cpu_seconds"])
    _limit("RLIMIT_AS", limits["memory_bytes"])
    _limit("RLIMIT_FSIZE", limits["file_bytes"])
    _limit("RLIMIT_NOFILE", 64)
    _limit("RLIMIT_CORE", 0)
    tasks = _tasks()
    if tasks:
        _limit("RLIMIT_NPROC", tasks + limits["tasks"])
    unavailable = _scope(limits["network"], limits["tasks"])
    if unavailable is not None:
        sys.stdout.write(json.dumps({"ok": False, "type": "SandboxUnavailable",
                                     "error": unavailable, "traceback": ""}))
        sys.stdout.flush()
        return
    data = json.loads(sys.stdin.buffer.read())
    out = sys.stdout
    sys.stdout = sys.stderr
    try:
        namespace = {"__name__": "orrery_evaluator"}
        exec(compile(data["source"], "<evaluator>", "exec"), namespace)
        evaluate = namespace.get("evaluate")
        if not callable(evaluate):
            raise TypeError("the source defines no function evaluate(run, example)")
        result = evaluate(data["run"], data["example"])
        try:
            text = json.dumps({"ok": True, "result": result}, allow_nan=False)
        except (TypeError, ValueError) as error:
            text = json.dumps({"ok": False, "type": "InvalidResult",
                               "error": "the result is not JSON: " + str(error)[:500],
                               "traceback": ""})
    except BaseException as error:
        text = json.dumps({"ok": False, "type": type(error).__name__,
                           "error": str(error)[:2000],
                           "traceback": traceback.format_exc()[-6000:]})
    out.write(text)
    out.flush()

_main()
"""


def landlock_abi() -> int:
    """This kernel's Landlock ABI (0 without Landlock or off Linux)."""
    if not sys.platform.startswith("linux"):
        return 0
    import ctypes

    try:
        libc = ctypes.CDLL(None, use_errno=True)
    except OSError:
        return 0
    libc.syscall.restype = ctypes.c_long
    word = ctypes.c_ulong
    # landlock_create_ruleset(NULL, 0, LANDLOCK_CREATE_RULESET_VERSION)
    return max(0, int(libc.syscall(word(444), None, word(0), word(1))))


@cache
def network_gap() -> str | None:
    """Why this host cannot isolate a code evaluator's network, or None
    when it can (Landlock ABI 4 and a seccomp filter for its machine)."""
    if not sys.platform.startswith("linux"):
        return f"this worker runs on {sys.platform}, and the network isolation is Linux's"
    machine = os.uname().machine
    if machine not in SECCOMP_ARCHES:
        return f"the network isolation's seccomp filter does not know {machine} machines"
    abi = landlock_abi()
    if abi < LANDLOCK_NETWORK_ABI:
        offered = f"Landlock ABI {abi}" if abi else "no Landlock"
        return (
            f"this kernel offers {offered}; Landlock's TCP rules need ABI "
            f"{LANDLOCK_NETWORK_ABI} (Linux 6.7 or later)"
        )
    return None


#: Run by :func:`empty_network_gap` in a fresh interpreter: exit status 0
#: when the empty network namespace can be made, else its error.
NAMESPACE_PROBE = """
import os, sys
try:
    os.unshare(int(sys.argv[1]))
except OSError as error:
    sys.exit(error.strerror or "errno %d" % error.errno)
"""


@cache
def empty_network_gap() -> str | None:
    """Why this host cannot put a code evaluator in an empty network
    namespace (closing UDP), or None when it can: an unprivileged process
    may make a user namespace and a network namespace in it (refused, for
    example, by a container's seccomp profile, an AppArmor profile that
    confines the worker or ``user.max_user_namespaces=0``)."""
    if not sys.platform.startswith("linux"):
        return f"this worker runs on {sys.platform}"
    try:
        done = subprocess.run(
            [sys.executable, "-I", "-c", NAMESPACE_PROBE, str(EMPTY_NETWORK_FLAGS)],
            env={},
            capture_output=True,
            text=True,
            timeout=30,
            check=False,
        )
    except (OSError, subprocess.SubprocessError) as error:
        return f"the namespace probe did not run ({type(error).__name__})"
    if done.returncode == 0:
        return None
    why = done.stderr.strip()[-200:] or f"exit status {done.returncode}"
    return f"an unprivileged user and network namespace was refused ({why})"


@dataclass(frozen=True)
class SandboxPolicy:
    """How this worker runs code evaluators, decided once as it starts."""

    isolate_network: bool
    """Whether the child must enter the network isolation or run nothing."""
    refusal: str | None = None
    """Why code evaluators are refused here (None: they run)."""
    empty_network: bool = False
    """Whether the isolated child also enters an empty network namespace,
    which closes UDP (where the host allows it)."""

    @property
    def state(self) -> str:
        """``network-isolated``, ``weak`` (allowed without it) or
        ``refused``."""
        if self.refusal is not None:
            return "refused"
        return "network-isolated" if self.isolate_network else "weak"


def policy_for(allow_weak: bool) -> SandboxPolicy:
    """The policy on this host: network isolation where the kernel offers
    it; elsewhere the weaker sandbox if ``allow_weak``, else refusal."""
    gap = network_gap()
    if gap is None:
        return SandboxPolicy(isolate_network=True, empty_network=empty_network_gap() is None)
    if allow_weak:
        return SandboxPolicy(isolate_network=False)
    return SandboxPolicy(
        isolate_network=False,
        refusal=(
            f"Code evaluators are refused on this worker: {gap}, so a code evaluator "
            f"could open TCP connections. Run the worker on such a kernel, or set "
            f"{ALLOW_WEAK_SETTING}=true to run code evaluators without network isolation."
        ),
    )


_configured: SandboxPolicy | None = None


def configure(allow_weak: bool) -> SandboxPolicy:
    """Decides this process's policy (the worker does as it starts)."""
    global _configured
    _configured = policy_for(allow_weak)
    return _configured


def current_policy() -> SandboxPolicy:
    """The configured policy; isolation or refusal before :func:`configure`."""
    return _configured if _configured is not None else policy_for(False)


async def _read_capped(stream: asyncio.StreamReader, cap: int) -> tuple[bytes, bool]:
    """Everything from ``stream`` up to ``cap`` bytes, and whether there
    was more (which is drained and dropped)."""
    data = bytearray()
    over = False
    while chunk := await stream.read(65536):
        if len(data) + len(chunk) > cap:
            over = True
            data.extend(chunk[: max(0, cap - len(data))])
        else:
            data.extend(chunk)
    return bytes(data), over


async def _read_tail(stream: asyncio.StreamReader, keep: int) -> bytes:
    """The last ``keep`` bytes of ``stream``."""
    tail = b""
    while chunk := await stream.read(65536):
        tail = (tail + chunk)[-keep:]
    return tail


def _kill(process: asyncio.subprocess.Process) -> None:
    with contextlib.suppress(ProcessLookupError, PermissionError):
        os.killpg(process.pid, signal.SIGKILL)


async def run_code(
    source: str,
    run: dict[str, Any],
    example: dict[str, Any] | None,
    *,
    timeout_seconds: int,
    memory_mb: int,
    policy: SandboxPolicy | None = None,
) -> Any:
    """``evaluate(run, example)`` of ``source``, run in a separate
    process within the limits; its return value (parsed JSON). ``policy``
    defaults to :func:`current_policy`; a refusal is an evaluator error."""
    policy = policy or current_policy()
    if policy.refusal is not None:
        raise EvaluatorError("code evaluators are refused on this worker", policy.refusal)
    payload = json.dumps(
        {"source": source, "run": run, "example": example}, ensure_ascii=False
    ).encode()
    if len(payload) > MAX_INPUT_BYTES:
        raise EvaluatorError(
            "the run is too large for a code evaluator",
            f"The run and example are larger than {MAX_INPUT_BYTES // (1024 * 1024)} MiB.",
        )
    limits = json.dumps(
        {
            "cpu_seconds": timeout_seconds,
            "memory_bytes": memory_mb * 1024 * 1024,
            "file_bytes": MAX_FILE_BYTES,
            "tasks": MAX_TASKS,
            "network": {
                **SECCOMP_ARCHES[os.uname().machine],
                "abi": LANDLOCK_NETWORK_ABI,
                "namespace": EMPTY_NETWORK_FLAGS if policy.empty_network else 0,
            }
            if policy.isolate_network
            else None,
        }
    )
    with tempfile.TemporaryDirectory(prefix="orrery-eval-") as workdir:
        process = await asyncio.create_subprocess_exec(
            sys.executable,
            "-I",
            "-c",
            BOOTSTRAP,
            limits,
            stdin=asyncio.subprocess.PIPE,
            stdout=asyncio.subprocess.PIPE,
            stderr=asyncio.subprocess.PIPE,
            cwd=workdir,
            env={},
            start_new_session=True,
        )
        assert process.stdin is not None
        assert process.stdout is not None
        assert process.stderr is not None

        async def feed() -> None:
            assert process.stdin is not None
            with contextlib.suppress(BrokenPipeError, ConnectionResetError):
                process.stdin.write(payload)
                await process.stdin.drain()
                process.stdin.close()

        work = asyncio.gather(
            feed(),
            _read_capped(process.stdout, MAX_OUTPUT_BYTES),
            _read_tail(process.stderr, MAX_STDERR_BYTES),
            process.wait(),
        )
        try:
            _, (stdout, over), stderr, code = await asyncio.wait_for(
                work, timeout=timeout_seconds + WALL_SLACK_SECONDS
            )
        except TimeoutError:
            _kill(process)
            with contextlib.suppress(Exception):
                await process.wait()
            raise EvaluatorError(
                "the code evaluator timed out",
                f"The code evaluator did not finish within {timeout_seconds} s.",
            ) from None
        except asyncio.CancelledError:
            _kill(process)
            raise
        finally:
            # A source that started its own processes in the session.
            _kill(process)
    tail = stderr.decode(errors="replace")
    if over:
        raise EvaluatorError(
            "the code evaluator's result is too large",
            f"The result is larger than {MAX_OUTPUT_BYTES // 1024} KiB.",
        )
    if code != 0 or not stdout:
        reason = f"signal {-code}" if code < 0 else f"exit status {code}"
        cpu = code in (-signal.SIGXCPU, -signal.SIGKILL)
        raise EvaluatorError(
            "the code evaluator exceeded its CPU limit"
            if cpu
            else "the code evaluator's process failed",
            f"The code evaluator's process ended with {reason}."
            + (f"\n{cut(tail, 4_000)}" if tail else ""),
        )
    try:
        answer = json.loads(stdout)
    except (ValueError, RecursionError):
        # Nesting past the parser's recursion limit is no result either,
        # not a failure of the worker (CWE-674).
        answer = None
    if not isinstance(answer, dict):
        raise EvaluatorError(
            "the code evaluator wrote something else than its result to stdout",
            "The code evaluator's output is not its JSON result (did it write to file "
            "descriptor 1?).",
        )
    if not answer.get("ok"):
        kind = str(answer.get("type", "Exception"))
        message = str(answer.get("error", ""))
        trace = str(answer.get("traceback", ""))
        public = (
            "the code evaluator's result is not JSON"
            if kind == "InvalidResult"
            else f"the code evaluator raised {cut(kind, 100)}"
        )
        if kind == "MemoryError":
            public = "the code evaluator exceeded its memory limit"
        if kind == "SandboxUnavailable":
            public = "the code sandbox could not isolate the network"
            trace = trace or f"The code sandbox could not isolate the network: {message}"
        raise EvaluatorError(public, cut(trace or f"{kind}: {message}", 6_000))
    return answer.get("result")
