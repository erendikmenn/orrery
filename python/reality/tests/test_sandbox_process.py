"""Isolation of the agent: its directory, its environment, its time limit."""

import sys
from pathlib import Path

import pytest

from orrery_reality import sandbox
from orrery_reality.process import ENV_FORBIDDEN, child_environment, run_streaming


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
