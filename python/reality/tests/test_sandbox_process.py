"""Isolation of the agent: its directory, its environment, its time limit."""

import shutil
import signal
import sys
import time
from pathlib import Path

import pytest

from orrery_reality import sandbox
from orrery_reality.process import (
    ENV_FORBIDDEN,
    KillPlan,
    child_environment,
    ends_a_turn,
    run_streaming,
)


def test_sandbox_is_its_own_git_root_and_holds_only_the_given_files(tmp_path: Path) -> None:
    box = sandbox.create({"a/b.txt": "x"}, tmp_path)
    assert box.parent == tmp_path.resolve()
    assert (box / ".git").is_dir()
    assert set(sandbox.manifest(box)) == {"a/b.txt"}


def test_sandbox_refuses_a_path_that_escapes(tmp_path: Path) -> None:
    with pytest.raises(ValueError, match="escapes"):
        sandbox.create({"../evil": "x"}, tmp_path)


def test_changes_report_added_removed_and_modified() -> None:
    before = {"same": "1", "gone": "2", "edit": "3"}
    after = {"same": "1", "edit": "4", "new": "5"}
    assert sandbox.changes(before, after) == {
        "added": ["new"],
        "removed": ["gone"],
        "modified": ["edit"],
    }


def test_inherited_provider_keys_never_reach_a_child(monkeypatch: pytest.MonkeyPatch) -> None:
    for name in ENV_FORBIDDEN:
        monkeypatch.setenv(name, "value")
    env = child_environment()
    assert not set(ENV_FORBIDDEN) & set(env)


@pytest.mark.parametrize("name", ["claude", "codex"])
def test_a_child_finds_a_cli_where_a_node_manager_or_a_user_keeps_it(
    name: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    home = tmp_path / "home"
    fnm = home / ".local/share/fnm/aliases/default/bin"
    local = home / ".local/bin"
    fnm.mkdir(parents=True)
    local.mkdir(parents=True)
    (fnm if name == "codex" else local).joinpath(name).write_text("#!/bin/sh\n")
    (fnm if name == "codex" else local).joinpath(name).chmod(0o755)
    monkeypatch.setenv("HOME", str(home))
    monkeypatch.setenv("PATH", f"{fnm}:{local}:/usr/bin")
    env = child_environment()
    assert env["HOME"] == str(home)
    assert shutil.which(name, path=env["PATH"])


def test_a_provider_key_cannot_be_added_explicitly() -> None:
    with pytest.raises(ValueError, match="forbidden"):
        child_environment({"OPENAI_API_KEY": "value"})


def test_run_streaming_keeps_lines_stderr_and_stdin(tmp_path: Path) -> None:
    script = "import sys; print(sys.stdin.read()); print('e', file=sys.stderr)"
    done = run_streaming(
        [sys.executable, "-c", script],
        cwd=tmp_path,
        env=child_environment(),
        stdin_text="hello",
        timeout_s=30,
        raw_path=tmp_path / "raw/out.jsonl",
    )
    assert [line.text for line in done.lines] == ["hello"]
    assert done.stderr == "e\n"
    assert done.returncode == 0
    assert (tmp_path / "raw/out.jsonl").read_text() == "hello\n"


def test_run_streaming_kills_a_run_that_outlives_its_limit(tmp_path: Path) -> None:
    done = run_streaming(
        [sys.executable, "-c", "import time; time.sleep(30)"],
        cwd=tmp_path,
        env=child_environment(),
        stdin_text="",
        timeout_s=0.2,
        raw_path=tmp_path / "out.jsonl",
    )
    assert done.timed_out


KILLABLE = """
import json, sys, time
print(json.dumps({"mark": 1}), flush=True)
sys.stdout.write('{"cut')
sys.stdout.flush()
time.sleep(30)
"""


def test_a_kill_plan_fires_after_its_marker_and_drops_a_cut_line(tmp_path: Path) -> None:
    started = time.monotonic()
    done = run_streaming(
        [sys.executable, "-c", KILLABLE],
        cwd=tmp_path,
        env=child_environment(),
        stdin_text="",
        timeout_s=25,
        raw_path=tmp_path / "out.jsonl",
        kill=KillPlan(('"mark"',), 0.2),
    )
    assert time.monotonic() - started < 20
    assert done.killed == "SIGKILL"
    assert done.returncode == -signal.SIGKILL
    assert [line.text for line in done.lines] == ['{"mark": 1}']


def test_a_process_that_ignores_sigterm_gets_a_sigkill_after_its_grace(tmp_path: Path) -> None:
    script = "import signal, time\nsignal.signal(signal.SIGTERM, signal.SIG_IGN)\n"
    script += "print('{}', flush=True)\ntime.sleep(30)\n"
    done = run_streaming(
        [sys.executable, "-c", script],
        cwd=tmp_path,
        env=child_environment(),
        stdin_text="",
        timeout_s=25,
        raw_path=tmp_path / "out.jsonl",
        kill=KillPlan(("{}",), 0.1, signal.SIGTERM, 0.3),
    )
    assert done.killed == "SIGTERM"
    assert done.returncode == -signal.SIGKILL


def test_later_input_waits_for_the_turn_before_it(tmp_path: Path) -> None:
    script = (
        "import json, sys\n"
        "for line in sys.stdin:\n"
        "    print(json.dumps({'type': 'result', 'got': line.strip()},"
        " separators=(',', ':')), flush=True)\n"
    )
    done = run_streaming(
        [sys.executable, "-c", script],
        cwd=tmp_path,
        env=child_environment(),
        stdin_text="one\n",
        timeout_s=25,
        raw_path=tmp_path / "out.jsonl",
        later=("two\n",),
    )
    assert [line.text for line in done.lines] == [
        '{"type":"result","got":"one"}',
        '{"type":"result","got":"two"}',
    ]


def test_a_sub_agents_result_does_not_end_a_turn() -> None:
    assert ends_a_turn('{"type":"result","subtype":"success"}\n')
    assert not ends_a_turn('{"type":"result","origin":{"kind":"task-notification"}}\n')
    assert not ends_a_turn('{"type":"assistant"}\n')
