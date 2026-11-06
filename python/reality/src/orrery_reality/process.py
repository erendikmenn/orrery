"""Bounded child processes with a per-line arrival clock and a scrubbed environment."""

import contextlib
import json
import os
import signal
import subprocess
import threading
import time
from dataclasses import dataclass
from pathlib import Path

from .scenario import Scenario

ENV_ALLOW = ("PATH", "HOME", "USER", "LOGNAME", "SHELL", "TMPDIR", "LANG", "LC_ALL", "LC_CTYPE")
ENV_FORBIDDEN = (
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "OPENAI_API_KEY",
    "CODEX_API_KEY",
    "OPENROUTER_API_KEY",
)


def child_environment(extra: dict[str, str] | None = None) -> dict[str, str]:
    """Build from an allowlist, so no inherited key can select a paid provider path."""
    env = {name: os.environ[name] for name in ENV_ALLOW if name in os.environ}
    env.update(extra or {})
    leaked = [name for name in ENV_FORBIDDEN if name in env]
    if leaked:
        raise ValueError(f"forbidden variables in the child environment: {leaked}")
    return env


@dataclass(frozen=True)
class Line:
    at_us: int
    text: str


@dataclass(frozen=True)
class KillPlan:
    """Signal the process group some time after a stream line carries one of these markers."""

    markers: tuple[str, ...]
    after_s: float
    which: signal.Signals = signal.SIGKILL
    grace_s: float = 8.0


@dataclass(frozen=True)
class Finished:
    lines: tuple[Line, ...]
    stderr: str
    returncode: int | None
    timed_out: bool
    started_us: int
    ended_us: int
    killed: str | None = None


def run_streaming(
    argv: list[str],
    *,
    cwd: Path,
    env: dict[str, str],
    stdin_text: str,
    timeout_s: float,
    raw_path: Path,
    kill: KillPlan | None = None,
    later: tuple[str, ...] = (),
) -> Finished:
    """Run one CLI to completion or to its kill. Raw output stays under target/, never printed.

    `later` holds input that waits for the turn before it to end, as a person's next
    message does. Sent at once, a CLI folds queued messages into a single turn.
    """
    raw_path.parent.mkdir(parents=True, exist_ok=True)
    started = time.time_ns() // 1000
    child = subprocess.Popen(
        argv,
        cwd=cwd,
        env=env,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        encoding="utf-8",
        errors="replace",
        start_new_session=True,
    )
    lines: list[Line] = []
    errors: list[str] = []
    killed: list[str] = []
    timers: list[threading.Timer] = []
    waiting = list(later)

    def strike(plan: KillPlan) -> None:
        """The signal, then SIGKILL if a process that caught it has not gone after its grace."""
        killed.append(plan.which.name)
        _signal_group(child.pid, plan.which)
        if plan.which != signal.SIGKILL:
            late = threading.Timer(plan.grace_s, _signal_group, (child.pid, signal.SIGKILL))
            late.daemon = True
            timers.append(late)
            late.start()

    def feed(queue: list[str]) -> None:
        """The next message, or the end of input once none is left."""
        assert child.stdin is not None
        try:
            if queue:
                child.stdin.write(queue.pop(0))
                child.stdin.flush()
            else:
                child.stdin.close()
        except (BrokenPipeError, ValueError):
            pass

    def read_stdout() -> None:
        assert child.stdout is not None
        with raw_path.open("w", encoding="utf-8") as raw:
            for text in child.stdout:
                lines.append(Line(time.time_ns() // 1000, text.rstrip("\n")))
                raw.write(text)
                raw.flush()
                if later and ends_a_turn(text):
                    feed(waiting)
                if kill is not None and not timers and any(m in text for m in kill.markers):
                    timer = threading.Timer(kill.after_s, strike, (kill,))
                    timer.daemon = True
                    timers.append(timer)
                    timer.start()

    def read_stderr() -> None:
        assert child.stderr is not None
        errors.append(child.stderr.read())

    readers = [threading.Thread(target=read_stdout), threading.Thread(target=read_stderr)]
    for reader in readers:
        reader.start()
    assert child.stdin is not None
    try:
        child.stdin.write(stdin_text)
        if later:
            child.stdin.flush()
        else:
            child.stdin.close()
    except BrokenPipeError:
        pass
    timed_out = False
    try:
        child.wait(timeout=timeout_s)
    except subprocess.TimeoutExpired:
        timed_out = True
        os.killpg(child.pid, signal.SIGKILL)
        child.wait()
    for timer in timers:
        timer.cancel()
    for reader in readers:
        reader.join(timeout=10)
    if (killed or timed_out) and lines and not _complete(lines[-1].text):
        lines.pop()  # The signal cut this line short. The raw stream keeps it.
    return Finished(
        tuple(lines),
        "".join(errors),
        child.returncode,
        timed_out,
        started,
        time.time_ns() // 1000,
        killed[0] if killed else ("SIGKILL" if timed_out else None),
    )


def ends_a_turn(text: str) -> bool:
    """A `result` closes a turn, unless a sub-agent's notification caused it."""
    if '"type":"result"' not in text:
        return False
    try:
        event = json.loads(text)
    except ValueError:
        return False
    return isinstance(event, dict) and event.get("type") == "result" and "origin" not in event


def _complete(text: str) -> bool:
    try:
        json.loads(text)
    except ValueError:
        return False
    return True


def kill_plan(scenario: Scenario) -> KillPlan | None:
    kill = scenario.kill
    if kill is None:
        return None
    return KillPlan(kill.markers, kill.after_s, signal.Signals[kill.signal])


def _signal_group(pid: int, which: signal.Signals) -> None:
    with contextlib.suppress(ProcessLookupError):
        os.killpg(pid, which)
