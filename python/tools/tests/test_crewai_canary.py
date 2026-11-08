"""The latest-release canary, without an index or a resolver.

`check_canary_latest.py` runs on a fake index. `scripts/crewai-canary.sh` runs in
a scratch tree on a synthetic project, with a fake `uv` first on PATH, so what it
asks uv to resolve and what it does with each answer are pinned here. A real
resolve needs the network, so only a run of `just crewai-canary` exercises one.
"""

from __future__ import annotations

import importlib.util
import io
import json
import os
import shutil
import subprocess
import sys
import tomllib
from pathlib import Path
from typing import Any
from urllib.error import URLError

import pytest

TOOLS = Path(__file__).resolve().parents[1]
ROOT = TOOLS.parents[1]
SCRIPT = ROOT / "scripts/crewai-canary.sh"
PROJECT = "python/lab/envs/crewai"
SPEC = importlib.util.spec_from_file_location(
    "check_canary_latest", TOOLS / "check_canary_latest.py"
)
assert SPEC is not None
assert SPEC.loader is not None
latest = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = latest
SPEC.loader.exec_module(latest)

LOCK = """\
version = 1

[[package]]
name = "frame"
version = "1.2.0"

[[package]]
name = "forked"
version = "1.0.0"

[[package]]
name = "forked"
version = "2.0.0"

[[package]]
name = "plain-root"
source = { virtual = "." }
version = "0.1.0"
"""


def index(**versions: str) -> Any:
    return lambda package: versions[package]


def test_the_newest_release_in_the_lock_passes() -> None:
    assert latest.stale_packages(LOCK, ["frame"], index(frame="1.2.0")) == []


def test_a_resolve_behind_the_index_fails() -> None:
    assert latest.stale_packages(LOCK, ["frame"], index(frame="1.3.0")) == [
        "frame: resolved 1.2.0, but the newest release is 1.3.0"
    ]


def test_a_resolve_past_the_index_fails() -> None:
    assert latest.stale_packages(LOCK, ["frame"], index(frame="1.1.0")) == [
        "frame: resolved 1.2.0, but the newest release is 1.1.0"
    ]


def test_each_named_package_is_compared() -> None:
    problems = latest.stale_packages(
        LOCK, ["frame", "plain-root"], index(frame="1.2.0", **{"plain-root": "0.2.0"})
    )
    assert problems == ["plain-root: resolved 0.1.0, but the newest release is 0.2.0"]


def test_a_package_the_lock_does_not_hold_fails() -> None:
    assert latest.stale_packages(LOCK, ["absent"], index(absent="1.0.0")) == [
        "absent: resolved nothing, but the newest release is 1.0.0"
    ]


def test_an_older_fork_beside_the_newest_release_fails() -> None:
    assert latest.stale_packages(LOCK, ["forked"], index(forked="2.0.0")) == [
        "forked: resolved 1.0.0, 2.0.0, but the newest release is 2.0.0"
    ]


def test_the_committed_lock_holds_both_packages_of_the_canary() -> None:
    lock = (ROOT / PROJECT / "uv.lock").read_text()
    assert latest.locked_versions(lock, "crewai")
    assert latest.locked_versions(lock, "openinference-instrumentation-crewai")


def test_the_index_answer_is_its_latest_release(monkeypatch: pytest.MonkeyPatch) -> None:
    asked = []

    def urlopen(url: str, timeout: int) -> io.BytesIO:
        asked.append((url, timeout))
        return io.BytesIO(json.dumps({"info": {"version": "1.3.0"}}).encode())

    monkeypatch.setattr(latest.urllib.request, "urlopen", urlopen)
    assert latest.newest_release("frame") == "1.3.0"
    assert asked == [("https://pypi.org/pypi/frame/json", 30)]


@pytest.mark.parametrize(
    "document",
    [{"info": {"version": ""}}, {"info": {"version": None}}, {"info": {}}, {}],
)
def test_an_index_that_names_no_version_is_refused(
    monkeypatch: pytest.MonkeyPatch, document: dict[str, Any]
) -> None:
    monkeypatch.setattr(
        latest.urllib.request,
        "urlopen",
        lambda _url, timeout: io.BytesIO(json.dumps(document).encode()),
    )
    with pytest.raises((KeyError, ValueError)):
        latest.newest_release("frame")


def write_lock(path: Path) -> str:
    lock = path / "uv.lock"
    lock.write_text(LOCK)
    return str(lock)


def test_the_command_line_passes_a_fresh_lock(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    monkeypatch.setattr(latest, "newest_release", index(frame="1.2.0"))
    assert latest.main(["latest", write_lock(tmp_path), "frame"]) == 0
    assert capsys.readouterr().out == "frame: resolved 1.2.0, newest release 1.2.0\n"


def test_the_command_line_fails_a_stale_lock(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    monkeypatch.setattr(latest, "newest_release", index(frame="1.3.0"))
    assert latest.main(["latest", write_lock(tmp_path), "frame"]) == 1
    assert "frame: resolved 1.2.0, but the newest release is 1.3.0" in capsys.readouterr().out


@pytest.mark.parametrize("error", [URLError("no route"), OSError("reset"), ValueError("bad")])
def test_an_unanswered_index_cannot_pass(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, error: Exception
) -> None:
    def urlopen(_url: str, timeout: int) -> None:
        raise error

    monkeypatch.setattr(latest.urllib.request, "urlopen", urlopen)
    assert latest.main(["latest", write_lock(tmp_path), "frame"]) == 2


def test_an_unreadable_lock_cannot_pass(tmp_path: Path) -> None:
    (tmp_path / "uv.lock").write_text("not toml [")
    assert latest.main(["latest", str(tmp_path / "uv.lock"), "frame"]) == 2


def test_the_command_line_needs_a_package() -> None:
    assert latest.main(["latest", "uv.lock"]) == 2


PROJECT_FILE = """\
[project]
name = "orrery-lab-crewai"
version = "0.1.0"
requires-python = ">=3.12,<3.13"
dependencies = []

[tool.uv]
package = false
exclude-dependencies = ["gone"]

[dependency-groups]
test = [
  "crewai==1.0.0",
  "openinference-instrumentation-crewai==2.0.0",
  "langsmith==3.0.0",
  "opentelemetry-sdk==4.0.0",
]
"""
PROJECT_LOCK = """\
version = 1

[[package]]
name = "crewai"
version = "1.0.0"
"""
FAKE_UV = """\
#!/bin/sh
printf '%s\\n' "$*" >> "$CANARY_LOG"
if [ "$1" = lock ]; then
  cp "$3/pyproject.toml" "$CANARY_SEEN"
fi
case "$*" in
  *"$CANARY_FAIL"*) exit 1 ;;
esac
"""


class Canary:
    """The canary's script on a synthetic project, and what its fake `uv` was asked."""

    def __init__(self, path: Path) -> None:
        self.root = path / "repo"
        self.project = self.root / PROJECT
        self.seen = path / "seen.toml"
        self.log = path / "uv.log"
        tool = path / "bin/uv"
        tool.parent.mkdir()
        tool.write_text(FAKE_UV)
        tool.chmod(0o755)
        self.path = f"{tool.parent}{os.pathsep}{os.environ['PATH']}"
        (self.root / "scripts").mkdir(parents=True)
        self.project.mkdir(parents=True)
        shutil.copy(SCRIPT, self.root / "scripts")
        self.pyproject = self.project / "pyproject.toml"
        self.pyproject.write_text(PROJECT_FILE)
        (self.project / "uv.lock").write_text(PROJECT_LOCK)

    def run(self, fail: str = "nothing-fails") -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            ["bash", str(self.root / "scripts/crewai-canary.sh")],
            env={
                "PATH": self.path,
                "CANARY_LOG": str(self.log),
                "CANARY_SEEN": str(self.seen),
                "CANARY_FAIL": fail,
            },
            capture_output=True,
            text=True,
            timeout=60,
            check=False,
        )

    def calls(self) -> list[str]:
        return self.log.read_text().splitlines() if self.log.exists() else []


@pytest.fixture
def canary(tmp_path: Path) -> Canary:
    return Canary(tmp_path)


def test_the_canary_resolves_with_no_pin_left(canary: Canary) -> None:
    result = canary.run()
    assert result.returncode == 0, result.stderr
    seen = tomllib.loads(canary.seen.read_text())
    assert seen["dependency-groups"]["test"] == [
        "crewai",
        "openinference-instrumentation-crewai",
        "langsmith",
        "opentelemetry-sdk",
    ]
    assert seen["project"]["requires-python"] == ">=3.12,<3.13"
    assert seen["tool"]["uv"]["exclude-dependencies"] == ["gone"]


def test_the_canary_can_lift_the_committed_project(canary: Canary) -> None:
    shutil.copy(ROOT / PROJECT / "pyproject.toml", canary.pyproject)
    result = canary.run()
    assert result.returncode == 0, result.stderr
    pins = tomllib.loads(canary.seen.read_text())["dependency-groups"]["test"]
    assert "crewai" in pins
    assert not [pin for pin in pins if "==" in pin]


def test_the_canary_compares_the_scratch_lock_before_it_trusts_the_run(canary: Canary) -> None:
    canary.run()
    steps = [call.split(" python ", 1)[-1].split()[0] for call in canary.calls()[2:]]
    assert steps == [
        "python/tools/check_canary_latest.py",
        "python/tools/check_lab_exclusions.py",
        "python/lab/checks/crewai_env.py",
    ]
    arguments = canary.calls()[2].split(" python/tools/check_canary_latest.py ", 1)[1].split()
    scratch = canary.calls()[0].split()[2]
    assert arguments == [f"{scratch}/uv.lock", "crewai", "openinference-instrumentation-crewai"]


def test_a_resolve_short_of_the_newest_release_fails_the_canary(canary: Canary) -> None:
    result = canary.run(fail="check_canary_latest.py")
    assert result.returncode != 0
    assert not [call for call in canary.calls() if "crewai_env.py" in call]


@pytest.mark.parametrize("step", ["check_lab_exclusions.py", "crewai_env.py"])
def test_a_failed_check_fails_the_canary(canary: Canary, step: str) -> None:
    assert canary.run(fail=step).returncode != 0


def test_the_canary_does_not_call_what_it_resolved_latest(canary: Canary) -> None:
    assert "crewai: pinned 1.0.0, resolved 1.0.0\n" in canary.run().stdout


def test_a_pin_the_sed_cannot_lift_stops_the_canary(canary: Canary) -> None:
    canary.pyproject.write_text(PROJECT_FILE.replace('"langsmith==', '"langsmith[x]=='))
    result = canary.run()
    assert result.returncode == 1
    assert "the pins to lift" in result.stderr
    assert canary.calls() == []


def test_a_project_without_the_crewai_pin_stops_the_canary(canary: Canary) -> None:
    canary.pyproject.write_text(PROJECT_FILE.replace('  "crewai==1.0.0",\n', ""))
    result = canary.run()
    assert result.returncode == 1
    assert "the pins to lift" in result.stderr


def test_with_the_last_exclusion_retired_the_canary_runs_only_the_rest(canary: Canary) -> None:
    canary.pyproject.write_text(PROJECT_FILE.replace('exclude-dependencies = ["gone"]\n', ""))
    result = canary.run(fail="check_lab_exclusions.py")
    assert result.returncode == 0, result.stderr
    assert "python/lab/checks/crewai_env.py" in canary.calls()[-1]
