"""Bounded child processes with a per-line arrival clock and a scrubbed environment."""

import os
import signal
import subprocess
import threading
import time
from dataclasses import dataclass
from pathlib import Path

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
class Finished:
    lines: tuple[Line, ...]
    stderr: str
    returncode: int | None
    timed_out: bool
    started_us: int
    ended_us: int


def run_streaming(
    argv: list[str],
    *,
    cwd: Path,
    env: dict[str, str],
    stdin_text: str,
    timeout_s: float,
    raw_path: Path,
) -> Finished:
    """Run one CLI to completion. Raw output stays under target/ and is never printed."""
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

    def read_stdout() -> None:
        assert child.stdout is not None
        with raw_path.open("w", encoding="utf-8") as raw:
            for text in child.stdout:
                lines.append(Line(time.time_ns() // 1000, text.rstrip("\n")))
                raw.write(text)
                raw.flush()

    def read_stderr() -> None:
        assert child.stderr is not None
        errors.append(child.stderr.read())

    readers = [threading.Thread(target=read_stdout), threading.Thread(target=read_stderr)]
    for reader in readers:
        reader.start()
    assert child.stdin is not None
    try:
        child.stdin.write(stdin_text)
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
    for reader in readers:
        reader.join(timeout=10)
    return Finished(
        tuple(lines),
        "".join(errors),
        child.returncode,
        timed_out,
        started,
        time.time_ns() // 1000,
    )
