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
root is exempt). On Linux with Landlock
(5.13 and later) it then enters a Landlock domain of its own (with
``no_new_privs``), so the kernel refuses it the environments, memory and
descriptors of every process outside: the worker's token and orrery's
keys in their ``/proc/<pid>/environ`` included. The parent kills the
whole session after the wall-clock limit. The run and example go in as
JSON on stdin; the result comes back as JSON on stdout, at most
:data:`MAX_OUTPUT_BYTES` (the source's own prints go to stderr, of which
the last :data:`MAX_STDERR_BYTES` are kept for the error message).

This prevents accidents (credential leaks through the environment,
runaway loops, memory blowups, fork bombs), not attacks: it is not a security
boundary (network access and the file system stay reachable, and the
source can signal the worker's process tree).
"""

from __future__ import annotations

import asyncio
import contextlib
import json
import os
import signal
import sys
import tempfile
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

def _scope():
    # A Landlock domain of its own (Linux 5.13 and later): the kernel then
    # refuses this process and its children access to every process outside
    # the domain, so the environments, memory and descriptors of the worker,
    # orrery and the user's other processes are out of reach
    # (/proc/<pid>/environ, ptrace, process_vm_readv). The ruleset handles
    # only making block devices, which needs CAP_MKNOD anyway, so file access
    # is unchanged. Without Landlock this is a no-op.
    if not sys.platform.startswith("linux"):
        return
    try:
        import ctypes
        libc = ctypes.CDLL(None, use_errno=True)
    except (ImportError, OSError):
        return
    word = ctypes.c_ulong
    libc.syscall.restype = ctypes.c_long
    handled = ctypes.c_uint64(1 << 11)  # LANDLOCK_ACCESS_FS_MAKE_BLOCK
    ruleset = libc.syscall(word(444), ctypes.byref(handled), word(8), word(0))
    if ruleset < 0:
        return
    try:
        if libc.prctl(ctypes.c_int(38), word(1), word(0), word(0), word(0)) == 0:
            libc.syscall(word(446), word(ruleset), word(0))
    finally:
        os.close(ruleset)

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
    _scope()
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
) -> Any:
    """``evaluate(run, example)`` of ``source``, run in a separate
    process within the limits; its return value (parsed JSON)."""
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
        raise EvaluatorError(public, cut(trace or f"{kind}: {message}", 6_000))
    return answer.get("result")
