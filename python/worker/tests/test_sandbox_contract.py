"""The code sandbox's boundary, seen from inside the child and at each limit."""

from __future__ import annotations

import asyncio
import errno
import json
import os
import signal
import sys
import time
from pathlib import Path
from typing import Any

import pytest

from orrery_worker.evaluators import sandbox
from orrery_worker.evaluators.results import EvaluatorError
from orrery_worker.evaluators.sandbox import (
    MAX_FILE_BYTES,
    MAX_INPUT_BYTES,
    MAX_OUTPUT_BYTES,
    MAX_STDERR_BYTES,
    MAX_TASKS,
    _kill,
    _read_capped,
    _read_tail,
    run_code,
)

pytestmark = pytest.mark.anyio

RUN: dict[str, Any] = {"id": "r"}


async def result_of(body: str, **options: Any) -> Any:
    source = "def evaluate(run, example):\n" + "".join(
        f"    {line}\n" for line in body.splitlines()
    )
    return await run_code(
        source, RUN, options.pop("example", None), timeout_seconds=30, memory_mb=512, **options
    )


async def evaluator_error(body: str, **limits: Any) -> EvaluatorError:
    source = "def evaluate(run, example):\n" + "".join(
        f"    {line}\n" for line in body.splitlines()
    )
    options: dict[str, Any] = {"timeout_seconds": 30, "memory_mb": 512, **limits}
    with pytest.raises(EvaluatorError) as raised:
        await run_code(source, RUN, None, **options)
    return raised.value


def stream_of(*chunks: bytes) -> asyncio.StreamReader:
    reader = asyncio.StreamReader()
    for chunk in chunks:
        reader.feed_data(chunk)
    reader.feed_eof()
    return reader


class Chunks:
    """A stream that returns exactly the given chunks, one per read."""

    def __init__(self, *chunks: bytes) -> None:
        self.chunks = list(chunks)

    async def read(self, _size: int) -> bytes:
        return self.chunks.pop(0) if self.chunks else b""


async def test_read_capped_cuts_a_chunk_at_the_cap() -> None:
    assert await _read_capped(Chunks(b"abc", b"def"), 4) == (b"abcd", True)  # type: ignore[arg-type]


async def test_read_capped_keeps_no_byte_past_a_full_cap() -> None:
    assert await _read_capped(Chunks(b"ab", b"c"), 2) == (b"ab", True)  # type: ignore[arg-type]


async def test_read_capped_keeps_what_fits() -> None:
    assert await _read_capped(stream_of(b"abc", b"def"), 6) == (b"abcdef", False)


async def test_read_capped_keeps_a_prefix_and_drains_the_rest() -> None:
    assert await _read_capped(stream_of(b"abc", b"def", b"gh"), 4) == (b"abcd", True)


async def test_read_capped_at_the_exact_limit_is_not_over() -> None:
    assert await _read_capped(stream_of(b"ab"), 2) == (b"ab", False)


async def test_read_capped_keeps_nothing_more_once_full() -> None:
    assert await _read_capped(stream_of(b"ab", b"c"), 2) == (b"ab", True)


async def test_read_tail_keeps_the_end() -> None:
    assert await _read_tail(stream_of(b"abc", b"def"), 4) == b"cdef"
    assert await _read_tail(stream_of(b"ab"), 5) == b"ab"


async def test_the_read_helpers_read_large_chunks_at_once() -> None:
    sizes: list[int] = []

    class Reader:
        def __init__(self) -> None:
            self.chunks = [b"x"]

        async def read(self, size: int) -> bytes:
            sizes.append(size)
            return self.chunks.pop() if self.chunks else b""

    await _read_capped(Reader(), 10)  # type: ignore[arg-type]
    await _read_tail(Reader(), 10)  # type: ignore[arg-type]
    assert sizes == [65536, 65536, 65536, 65536]


def test_killing_a_gone_session_is_silent(monkeypatch: pytest.MonkeyPatch) -> None:
    calls: list[tuple[int, int]] = []

    def lost(pid: int, signum: int) -> None:
        calls.append((pid, signum))
        raise ProcessLookupError

    monkeypatch.setattr(os, "killpg", lost)

    class Process:
        pid = 4242

    _kill(Process())  # type: ignore[arg-type]
    assert calls == [(4242, signal.SIGKILL)]


def test_killing_a_session_owned_by_another_user_is_silent(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    def denied(_pid: int, _signum: int) -> None:
        raise PermissionError

    monkeypatch.setattr(os, "killpg", denied)

    class Process:
        pid = 1

    _kill(Process())  # type: ignore[arg-type]


async def test_the_child_starts_clean_in_its_own_session_and_directory(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("ORRERY_SANDBOX_PROBE", "leak")
    seen = await result_of(
        "import os, sys, resource\n"
        "return {'env': os.environ.get('ORRERY_SANDBOX_PROBE'),\n"
        "        'isolated': sys.flags.isolated,\n"
        "        'sid': os.getsid(0) == os.getpid(),\n"
        "        'cwd': os.getcwd(),\n"
        "        'nofile': resource.getrlimit(resource.RLIMIT_NOFILE),\n"
        "        'core': resource.getrlimit(resource.RLIMIT_CORE),\n"
        "        'fsize': resource.getrlimit(resource.RLIMIT_FSIZE),\n"
        "        'cpu': resource.getrlimit(resource.RLIMIT_CPU),\n"
        "        'as': resource.getrlimit(resource.RLIMIT_AS)}"
    )
    assert seen["env"] is None
    assert seen["isolated"] == 1
    assert seen["sid"] is True
    assert Path(seen["cwd"]).name.startswith("orrery-eval-")
    assert Path(seen["cwd"]) != Path.cwd()
    assert seen["nofile"] == [64, 64]
    assert seen["core"] == [0, 0]
    assert seen["fsize"] == [MAX_FILE_BYTES, MAX_FILE_BYTES]
    assert seen["cpu"] == [30, 30]
    assert seen["as"] == [512 * 1024 * 1024, 512 * 1024 * 1024]


def test_the_limits_are_their_documented_sizes() -> None:
    assert MAX_OUTPUT_BYTES == 1024 * 1024
    assert MAX_STDERR_BYTES == 16 * 1024
    assert MAX_INPUT_BYTES == 32 * 1024 * 1024
    assert MAX_FILE_BYTES == 16 * 1024 * 1024
    assert sandbox.WALL_SLACK_SECONDS == 2.0


async def test_the_working_directory_is_removed_afterwards() -> None:
    seen = await result_of("import os\nreturn os.getcwd()")
    assert not Path(seen).exists()


async def test_the_run_and_example_reach_evaluate() -> None:
    assert await result_of("return [run, example]", example={"e": 1}) == [{"id": "r"}, {"e": 1}]


async def test_a_session_child_is_killed_with_the_evaluator() -> None:
    pid = await result_of(
        "import subprocess, sys\n"
        "p = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(60)'],\n"
        "                     stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,\n"
        "                     stderr=subprocess.DEVNULL)\n"
        "return p.pid"
    )
    async with asyncio.timeout(10):
        while True:
            try:
                os.kill(pid, 0)
            except ProcessLookupError:
                break
            await asyncio.sleep(0.05)


async def test_unicode_input_is_measured_by_its_real_size() -> None:
    # 12 MiB of four-byte characters is 36 MiB if it were JSON-escaped, and
    # below the limit as UTF-8.
    text = "😀" * (3 * 1024 * 1024)
    source = "def evaluate(run, example):\n    return len(run['text'])\n"
    assert await run_code(source, {"text": text}, None, timeout_seconds=30, memory_mb=512) == len(
        text
    )


async def test_input_of_exactly_the_limit_is_accepted() -> None:
    source = "def evaluate(run, example):\n    return len(run['text'])\n"
    overhead = len(json.dumps({"source": source, "run": {"text": ""}, "example": None}))
    size = MAX_INPUT_BYTES - overhead
    assert (
        await run_code(source, {"text": "x" * size}, None, timeout_seconds=60, memory_mb=512)
        == size
    )


async def test_input_past_the_limit_is_refused_before_starting() -> None:
    source = "def evaluate(run, example):\n    return 1\n"
    run = {"text": "x" * MAX_INPUT_BYTES}
    with pytest.raises(EvaluatorError) as raised:
        await run_code(source, run, None, timeout_seconds=30, memory_mb=512)
    assert raised.value.public == "the run is too large for a code evaluator"
    assert raised.value.detail == "The run and example are larger than 32 MiB."


async def test_a_result_past_the_limit_is_refused() -> None:
    error = await evaluator_error(f"return 'x' * {MAX_OUTPUT_BYTES}")
    assert error.public == "the code evaluator's result is too large"
    assert error.detail == "The result is larger than 1024 KiB."


async def test_a_result_of_exactly_the_limit_is_read() -> None:
    # {"ok": true, "result": "..."} around the text is exactly the limit.
    frame = len(json.dumps({"ok": True, "result": ""}))
    size = MAX_OUTPUT_BYTES - frame
    assert len(await result_of(f"return 'x' * {size}")) == size


async def test_a_crash_says_how_the_process_ended_with_the_tail_of_stderr() -> None:
    error = await evaluator_error(
        "import os, sys\nprint('careful', file=sys.stderr)\nsys.stderr.flush()\nos._exit(7)"
    )
    assert error.public == "the code evaluator's process failed"
    assert error.detail == "The code evaluator's process ended with exit status 7.\ncareful\n"


async def test_stderr_in_the_failure_is_limited_to_4000_characters() -> None:
    error = await evaluator_error("import os\nos.write(2, b'x' * 6000)\nos._exit(1)")
    assert error.detail == (
        "The code evaluator's process ended with exit status 1.\n" + "x" * 3999 + "…"
    )


async def test_a_failure_without_stderr_does_not_end_with_a_blank_line() -> None:
    error = await evaluator_error("import os\nos._exit(9)")
    assert error.detail == "The code evaluator's process ended with exit status 9."


async def test_exiting_cleanly_without_a_result_is_a_process_failure() -> None:
    error = await evaluator_error("import os\nos._exit(0)")
    assert error.public == "the code evaluator's process failed"
    assert error.detail == "The code evaluator's process ended with exit status 0."


async def test_being_killed_by_a_signal_names_the_signal() -> None:
    error = await evaluator_error("import os, signal\nos.kill(os.getpid(), signal.SIGSEGV)")
    assert error.public == "the code evaluator's process failed"
    assert error.detail.startswith(
        f"The code evaluator's process ended with signal {int(signal.SIGSEGV)}."
    )


@pytest.mark.parametrize("signum", [signal.SIGXCPU, signal.SIGKILL])
async def test_the_cpu_limit_is_reported_as_such(signum: signal.Signals) -> None:
    error = await evaluator_error(f"import os\nos.kill(os.getpid(), {int(signum)})")
    assert error.public == "the code evaluator exceeded its CPU limit"
    assert error.detail == f"The code evaluator's process ended with signal {int(signum)}."


async def test_something_else_on_stdout_is_named() -> None:
    error = await evaluator_error("import os\nos.write(1, b'not json')\nos._exit(0)")
    assert error.public == "the code evaluator wrote something else than its result to stdout"
    assert error.detail == (
        "The code evaluator's output is not its JSON result (did it write to file descriptor 1?)."
    )


async def test_a_result_that_is_not_json_says_so() -> None:
    error = await evaluator_error("return {'x': float('nan')}")
    assert error.public == "the code evaluator's result is not JSON"
    assert "the result is not JSON" in error.detail


async def test_an_exception_is_named_with_its_traceback() -> None:
    error = await evaluator_error("raise ValueError('nope')")
    assert error.public == "the code evaluator raised ValueError"
    assert error.detail.startswith("Traceback (most recent call last):")
    assert error.detail.endswith("ValueError: nope\n")


async def test_a_very_long_exception_name_is_cut_in_the_public_message() -> None:
    name = "E" * 200
    error = await evaluator_error(
        f"class {name}(Exception): pass\nraise {name}('x')",
    )
    assert error.public == f"the code evaluator raised {'E' * 99}…"


async def test_a_source_without_evaluate_is_a_type_error() -> None:
    source = "x = 1\n"
    with pytest.raises(EvaluatorError) as raised:
        await run_code(source, RUN, None, timeout_seconds=30, memory_mb=512)
    assert raised.value.public == "the code evaluator raised TypeError"
    assert "the source defines no function evaluate(run, example)" in raised.value.detail


async def test_stderr_that_is_not_utf8_is_replaced_not_fatal() -> None:
    error = await evaluator_error("import os\nos.write(2, bytes([255]))\nos._exit(1)")
    assert error.detail == "The code evaluator's process ended with exit status 1.\n\ufffd"


class Writer:
    def __init__(self, error: type[Exception] | None) -> None:
        self.error = error

    def write(self, _data: bytes) -> None:
        if self.error is not None:
            raise self.error

    async def drain(self) -> None:
        return None

    def close(self) -> None:
        return None


class FakeProcess:
    """A child that answers ``stdout`` and exits, and may misbehave."""

    pid = 0

    def __init__(self, stdin_error: type[Exception] | None = None) -> None:
        self.stdin = Writer(stdin_error)
        self.stdout = Chunks(b'{"ok": true, "result": 1}')
        self.stderr = Chunks()

    async def wait(self) -> int:
        return 0


@pytest.mark.parametrize("error", [BrokenPipeError, ConnectionResetError])
async def test_a_child_that_stops_reading_input_does_not_fail_the_run(
    monkeypatch: pytest.MonkeyPatch, error: type[Exception]
) -> None:
    async def spawn(*_args: Any, **_kwargs: Any) -> FakeProcess:
        return FakeProcess(error)

    monkeypatch.setattr(sandbox.asyncio, "create_subprocess_exec", spawn)
    monkeypatch.setattr(sandbox, "_kill", lambda _process: None)
    assert await run_code("x", RUN, None, timeout_seconds=1, memory_mb=1) == 1


async def test_a_wait_that_fails_after_a_timeout_is_still_a_timeout(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    class Stuck(FakeProcess):
        def __init__(self) -> None:
            super().__init__()
            self.stdout = Chunks()
            self.waits = 0

        async def wait(self) -> int:
            self.waits += 1
            if self.waits == 1:
                await asyncio.sleep(3600)
            raise OSError("cannot wait")

    async def spawn(*_args: Any, **_kwargs: Any) -> Stuck:
        return Stuck()

    monkeypatch.setattr(sandbox.asyncio, "create_subprocess_exec", spawn)
    monkeypatch.setattr(sandbox, "_kill", lambda _process: None)
    monkeypatch.setattr(sandbox, "WALL_SLACK_SECONDS", 0.01)
    with pytest.raises(EvaluatorError) as raised:
        await run_code("x", RUN, None, timeout_seconds=0, memory_mb=1)
    assert raised.value.public == "the code evaluator timed out"


async def test_a_memory_error_is_named() -> None:
    error = await evaluator_error("x = bytearray(2 * 1024 * 1024 * 1024)")
    assert error.public == "the code evaluator exceeded its memory limit"
    assert "MemoryError" in error.detail


async def test_a_reported_traceback_is_cut_to_6000_characters() -> None:
    error = await evaluator_error(
        "import json, os\n"
        "os.write(1, json.dumps({'ok': False, 'traceback': 'y' * 7000}).encode())\n"
        "os._exit(0)"
    )
    assert error.detail == "y" * 5999 + "…"


async def test_a_failure_without_a_traceback_is_described_by_its_type() -> None:
    error = await evaluator_error(
        "import json, os\n"
        "os.write(1, json.dumps({'ok': False, 'type': 'Oops', 'error': 'no'}).encode())\n"
        "os._exit(0)"
    )
    assert error.public == "the code evaluator raised Oops"
    assert error.detail == "Oops: no"


async def test_a_failure_report_with_nothing_in_it_is_still_an_error() -> None:
    error = await evaluator_error("import os\nos.write(1, b'{\"ok\": false}')\nos._exit(0)")
    assert error.public == "the code evaluator raised Exception"
    assert error.detail == "Exception: "


async def test_a_timeout_waits_the_slack_past_the_limit_and_is_named() -> None:
    started = time.monotonic()
    error = await evaluator_error("import time\ntime.sleep(6)", timeout_seconds=1)
    elapsed = time.monotonic() - started
    assert error.public == "the code evaluator timed out"
    assert error.detail == "The code evaluator did not finish within 1 s."
    assert elapsed >= 2.5


async def test_cancelling_a_run_kills_its_process(tmp_path: Path) -> None:
    marker = tmp_path / "pid"
    source = (
        "def evaluate(run, example):\n"
        "    import os, time\n"
        f"    open({str(marker)!r}, 'w').write(str(os.getpid()))\n"
        "    time.sleep(60)\n"
    )
    task = asyncio.create_task(run_code(source, RUN, None, timeout_seconds=30, memory_mb=512))
    async with asyncio.timeout(10):
        while not marker.exists() or not marker.read_text():
            await asyncio.sleep(0.01)
    pid = int(marker.read_text())
    task.cancel()
    with pytest.raises(asyncio.CancelledError):
        await task
    async with asyncio.timeout(10):
        while True:
            try:
                os.kill(pid, 0)
            except ProcessLookupError:
                break
            await asyncio.sleep(0.05)


NESTED_STDOUT = [
    "b'[' * 100000 + b']' * 100000",
    "b'{\"ok\": true, \"result\": ' + b'[' * 100000 + b']' * 100000 + b'}'",
]


@pytest.mark.parametrize("stdout", NESTED_STDOUT, ids=["bare", "inside-the-result"])
async def test_a_result_nested_past_the_parsers_depth_is_an_evaluator_error(stdout: str) -> None:
    # Red-team RT-03 (CWE-674): JSON nested deeper than the parser's
    # recursion limit failed the job as a handler error, retried and
    # without error feedback, instead of being an evaluator error.
    error = await evaluator_error(f"import os\nos.write(1, {stdout})\nos._exit(0)")
    assert error.public == "the code evaluator wrote something else than its result to stdout"


def landlock_abi() -> int:
    import ctypes

    libc = ctypes.CDLL(None, use_errno=True)
    libc.syscall.restype = ctypes.c_long
    word = ctypes.c_ulong
    return int(libc.syscall(word(444), None, word(0), word(1)))


@pytest.mark.skipif(sys.platform != "linux", reason="Landlock is Linux's")
async def test_no_process_outside_the_evaluator_lends_it_its_environment(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    # Red-team RT-06 (CWE-526): the evaluator read the worker's
    # ORRERY_WORKER_TOKEN and orrery's master key from their
    # /proc/<pid>/environ, and could ptrace-read any process of its user.
    if landlock_abi() < 1:
        pytest.skip("this kernel offers no Landlock")
    monkeypatch.setenv("ORRERY_SANDBOX_PARENT_PROBE", "x")
    seen = await result_of(
        "import os, subprocess\n"
        "def environ(pid):\n"
        "    try:\n"
        "        return len(open(f'/proc/{pid}/environ', 'rb').read())\n"
        "    except OSError as error:\n"
        "        return error.errno\n"
        "child = subprocess.Popen(['sleep', '5'], env={'PROBE': 'x'})\n"
        "seen = [environ(os.getppid()), environ(os.getpid()), environ(child.pid)]\n"
        "child.kill()\n"
        "child.wait()\n"
        "return seen + [subprocess.run(['/bin/true']).returncode]"
    )
    assert seen[0] == errno.EACCES
    assert seen[1] == 0
    assert seen[2] in (0, len("PROBE=x\0"))
    assert seen[3] == 0


@pytest.mark.skipif(sys.platform != "linux", reason="the task count comes from Linux's /proc")
@pytest.mark.skipif(sys.platform == "linux" and os.geteuid() == 0, reason="root is exempt")
async def test_a_fork_burst_stops_at_the_task_limit() -> None:
    # Red-team RT-07 (CWE-770, WRK-024 "a fork bomb is contained by the
    # limits"): nothing bounded how many processes an evaluator could fork
    # until the wall clock killed its session; 200 of 200 forks succeeded.
    assert MAX_TASKS == 128
    forked, (soft, hard) = await result_of(
        "import os, resource, time\n"
        "pids = []\n"
        f"for _ in range({MAX_TASKS * 4}):\n"
        "    try:\n"
        "        pid = os.fork()\n"
        "    except OSError:\n"
        "        break\n"
        "    if pid == 0:\n"
        "        time.sleep(2)\n"
        "        os._exit(0)\n"
        "    pids.append(pid)\n"
        "for pid in pids:\n"
        "    os.waitpid(pid, 0)\n"
        "return [len(pids), resource.getrlimit(resource.RLIMIT_NPROC)]"
    )
    assert 0 < forked < MAX_TASKS * 2
    assert soft == hard
    assert soft != -1
