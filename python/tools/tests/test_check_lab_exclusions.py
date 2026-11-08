"""The exclusion gate, on synthetic dist-info.

The real row of `lab_exclusions.json` needs the CrewAI environment, so only
`just lint` runs it against one, and here only its shape is read. The command
line runs here on a synthetic table: `main` with a fake environment, and
`run_inspect` with a fake `uv` first on PATH.
"""

from __future__ import annotations

import dataclasses
import importlib.util
import json
import os
import subprocess
import sys
from pathlib import Path
from typing import Any

import pytest

TOOLS = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location(
    "check_lab_exclusions", TOOLS / "check_lab_exclusions.py"
)
assert SPEC is not None
assert SPEC.loader is not None
gate = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = gate
SPEC.loader.exec_module(gate)

ROW = gate.Row(
    project="envs/app",
    excluded="gone",
    requirers=(gate.Requirer("frame", "1.0", "gone~=1.0"),),
    removed_modules=frozenset({"gone", "gone_native", "PIL"}),
    scan_distributions=("frame", "frame-core"),
    import_sites=(gate.Site("frame/pdf.py", "Source.load", "gone"),),
)
RAW_ROW = {
    "project": "envs/app",
    "excluded": "gone",
    "requirers": [{"distribution": "frame", "version": "1.0", "requirement": "gone~=1.0"}],
    "removed_modules": ["gone", "gone_native", "PIL"],
    "scan_distributions": ["frame", "frame-core"],
    "import_sites": [{"file": "frame/pdf.py", "function": "Source.load", "module": "gone"}],
    "verified_on": "2026-11-07",
}
REVIEWED_SITE = """\
class Source:
    def load(self):
        import gone

        return gone
"""


def install(
    site: Path,
    name: str,
    version: str = "1.0",
    requires: tuple[str, ...] = (),
    files: dict[str, str] | None = None,
) -> None:
    info = site / f"{name.replace('-', '_')}-{version}.dist-info"
    info.mkdir(parents=True)
    lines = ["Metadata-Version: 2.1", f"Name: {name}", f"Version: {version}"]
    lines.extend(f"Requires-Dist: {requirement}" for requirement in requires)
    (info / "METADATA").write_text("\n".join(lines) + "\n")
    listed = [f"{info.name}/METADATA,,"]
    for relative, source in (files or {}).items():
        path = site / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(source)
        listed.append(f"{relative},,")
    (info / "RECORD").write_text("\n".join(listed) + "\n")


def environment(
    site: Path,
    version: str = "1.0",
    requires: tuple[str, ...] = ("gone~=1.0", "other>=1"),
    frame_files: dict[str, str] | None = None,
    core_files: dict[str, str] | None = None,
) -> dict[str, Any]:
    install(
        site, "frame", version, requires, {"frame/pdf.py": REVIEWED_SITE, **(frame_files or {})}
    )
    install(site, "frame-core", "1.0", (), {"frame_core/x.py": "VALUE = 1\n", **(core_files or {})})
    installed: dict[str, Any] = gate.installed([str(site)])
    return installed


def test_the_reviewed_environment_passes(tmp_path: Path) -> None:
    assert gate.inspect(ROW, environment(tmp_path)) == []


@pytest.mark.parametrize(
    "line",
    [
        "gone>=2",
        'gone; extra == "pdf"',
        'gone~=1.0; sys_platform == "win32"',
        "Gone~=1.0 ; python_version < '3'",
    ],
)
def test_any_unreviewed_line_naming_the_excluded_package_fails(tmp_path: Path, line: str) -> None:
    environment(tmp_path)
    install(tmp_path, "stranger", "2.0", (line,))
    problems = gate.inspect(ROW, gate.installed([str(tmp_path)]))
    assert problems == [
        f"envs/app excludes gone: stranger 2.0 declares {line!r}, which no review covers"
    ]


def test_a_similar_name_is_not_the_excluded_package(tmp_path: Path) -> None:
    environment(tmp_path)
    install(tmp_path, "stranger", "2.0", ("gone-too>=1",))
    assert gate.inspect(ROW, gate.installed([str(tmp_path)])) == []


def test_a_changed_requirer_version_names_the_row(tmp_path: Path) -> None:
    problems = gate.inspect(ROW, environment(tmp_path, version="1.1"))
    assert problems == [
        "envs/app excludes gone: frame 1.1 declares 'gone~=1.0', which no review covers",
        "envs/app excludes gone: the reviewed line frame 1.0 'gone~=1.0' no longer exists",
    ]


def test_version_drift_ignores_only_the_version(tmp_path: Path) -> None:
    newer = environment(tmp_path / "newer", version="1.1")
    assert gate.inspect(ROW, newer, allow_version_drift=True) == []
    changed = environment(tmp_path / "changed", version="1.1", requires=("gone~=2.0",))
    assert gate.inspect(ROW, changed, allow_version_drift=True) == [
        "envs/app excludes gone: frame 1.1 declares 'gone~=2.0', which no review covers",
        "envs/app excludes gone: the reviewed line frame 1.0 'gone~=1.0' no longer exists",
    ]


def test_a_stale_line_fails_when_upstream_drops_the_requirement(tmp_path: Path) -> None:
    assert gate.inspect(ROW, environment(tmp_path, requires=("other>=1",))) == [
        "envs/app excludes gone: the reviewed line frame 1.0 'gone~=1.0' no longer exists"
    ]


def test_an_installed_excluded_package_fails(tmp_path: Path) -> None:
    environment(tmp_path)
    install(tmp_path, "Gone", "1.0")
    assert gate.inspect(ROW, gate.installed([str(tmp_path)])) == [
        "envs/app excludes gone: gone is installed"
    ]


@pytest.mark.parametrize(
    "source",
    [
        "import gone\n",
        "import gone.page as page\n",
        "from gone.page import Page\n",
        "try:\n    import gone\nexcept ImportError:\n    gone = None\n",
        "class Loader:\n    import gone\n",
        "import importlib\nGONE = importlib.import_module('gone')\n",
        "def load(module=__import__('gone')):\n    return module\n",
        "@use('gone')\ndef load():\n    pass\n",
    ],
)
def test_an_import_on_load_fails_in_any_scanned_distribution(tmp_path: Path, source: str) -> None:
    problems = gate.inspect(ROW, environment(tmp_path, core_files={"frame_core/load.py": source}))
    assert len(problems) == 1
    assert problems[0].startswith("envs/app excludes gone: frame_core/load.py:")
    assert problems[0].endswith(" imports gone on load")


@pytest.mark.parametrize(
    ("source", "function"),
    [
        ("def read():\n    import gone\n", "read"),
        ("def read():\n    from gone_native import x\n", "read"),
        ("class A:\n    async def read(self):\n        import PIL.Image\n", "A.read"),
        ("from importlib import import_module\ndef read():\n    import_module('gone')\n", "read"),
        ("def read():\n    return __import__('gone.page')\n", "read"),
        ("READ = lambda: __import__('gone')\n", "<lambda>"),
    ],
)
def test_a_new_lazy_site_in_a_sibling_distribution_fails(
    tmp_path: Path, source: str, function: str
) -> None:
    problems = gate.inspect(ROW, environment(tmp_path, core_files={"frame_core/new.py": source}))
    assert len(problems) == 1
    assert f" in {function}, outside the reviewed sites" in problems[0]


def test_another_removed_module_at_a_reviewed_site_fails(tmp_path: Path) -> None:
    source = REVIEWED_SITE.replace("import gone\n", "import gone\n        import PIL\n")
    problems = gate.inspect(ROW, environment(tmp_path, frame_files={"frame/pdf.py": source}))
    assert problems == [
        "envs/app excludes gone: frame/pdf.py:4 imports PIL in Source.load, "
        "outside the reviewed sites"
    ]


@pytest.mark.parametrize(
    "source",
    [
        "VALUE = 'gone is not installed. Please install it'\n",
        "VALUE = 'gone.'\n",
        "import gone_other\nfrom . import gone\nfrom .gone import x\n",
    ],
)
def test_text_and_relative_imports_are_not_imports_of_a_removed_module(
    tmp_path: Path, source: str
) -> None:
    assert gate.inspect(ROW, environment(tmp_path, core_files={"frame_core/doc.py": source})) == []


def test_a_vanished_site_fails(tmp_path: Path) -> None:
    source = "class Source:\n    def load(self):\n        return None\n"
    assert gate.inspect(ROW, environment(tmp_path, frame_files={"frame/pdf.py": source})) == [
        "envs/app excludes gone: the reviewed site Source.load in frame/pdf.py "
        "no longer imports gone"
    ]


def test_a_moved_site_is_a_new_site_and_a_vanished_one(tmp_path: Path) -> None:
    source = REVIEWED_SITE.replace("def load", "def fetch")
    problems = gate.inspect(ROW, environment(tmp_path, frame_files={"frame/pdf.py": source}))
    assert problems == [
        "envs/app excludes gone: frame/pdf.py:3 imports gone in Source.fetch, "
        "outside the reviewed sites",
        "envs/app excludes gone: the reviewed site Source.load in frame/pdf.py "
        "no longer imports gone",
    ]


def test_a_scanned_distribution_that_is_absent_fails(tmp_path: Path) -> None:
    site = environment(tmp_path)
    del site["frame-core"]
    assert gate.inspect(ROW, site) == [
        "envs/app excludes gone: the scanned distribution frame-core is not installed"
    ]


def test_a_scanned_distribution_without_a_file_list_fails(tmp_path: Path) -> None:
    site = environment(tmp_path)
    (tmp_path / "frame_core-1.0.dist-info/RECORD").unlink()
    assert "envs/app excludes gone: frame-core does not list its files" in gate.inspect(ROW, site)


def test_a_file_the_scan_cannot_read_fails(tmp_path: Path) -> None:
    site = environment(tmp_path)
    (tmp_path / "frame_core/x.py").unlink()
    (tmp_path / "frame_core/x.py").mkdir()
    assert gate.inspect(ROW, site) == [
        "envs/app excludes gone: cannot read frame_core/x.py of frame-core"
    ]


def test_an_unparsable_template_passes_unless_it_names_a_removed_module(tmp_path: Path) -> None:
    template = {"frame_core/template.py": "def {{name}}():\n    pass\n"}
    assert gate.inspect(ROW, environment(tmp_path / "plain", core_files=template)) == []
    template = {"frame_core/template.py": "def {{name}}():\n    import gone.page\n"}
    assert gate.inspect(ROW, environment(tmp_path / "naming", core_files=template)) == [
        "envs/app excludes gone: unparsable frame_core/template.py names gone"
    ]


def repository(path: Path, locks: dict[str, str]) -> Path:
    subprocess.run(["git", "init", "--quiet", str(path)], check=True)
    for project, excludes in locks.items():
        lock = path / project / "uv.lock"
        lock.parent.mkdir(parents=True, exist_ok=True)
        lock.write_text(f"version = 1\n\n[manifest]\nexcludes = [{excludes}]\n")
    return path


def test_a_matching_exclusion_runs_the_inspection(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    repo = repository(tmp_path, {"envs/app": '"Gone"', "envs/plain": ""})
    (repo / "envs/plain/other-uv.lock").write_text('[manifest]\nexcludes = ["x"]\n')
    asked: list[str] = []

    def inspector(_: Path, project: str) -> int:
        asked.append(project)
        return 0

    assert gate.check_repo(repo, [ROW], inspector) == 0
    assert asked == ["envs/app"]
    assert "1 excluded, 1 reviewed, failed=False" in capsys.readouterr().out


def test_a_failed_inspection_fails_the_repository(tmp_path: Path) -> None:
    repo = repository(tmp_path, {"envs/app": '"gone"'})
    assert gate.check_repo(repo, [ROW], lambda _repo, _project: 1) == 1


def test_an_exclude_with_no_row_fails(tmp_path: Path, capsys: pytest.CaptureFixture[str]) -> None:
    repo = repository(tmp_path, {"envs/app": '"gone", "stranger"'})
    assert gate.check_repo(repo, [ROW], lambda _repo, _project: 0) == 1
    assert (
        "envs/app/uv.lock excludes stranger with no reviewed row in lab_exclusions.json"
        in capsys.readouterr().out
    )


def test_a_row_with_no_exclusion_fails_and_inspects_nothing(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    repo = repository(tmp_path, {"envs/app": ""})

    def inspector(_: Path, project: str) -> int:
        raise AssertionError(project)

    assert gate.check_repo(repo, [ROW], inspector) == 1
    assert (
        "lab_exclusions.json: the row for gone in envs/app matches no exclusion in a uv.lock"
        in capsys.readouterr().out
    )


def test_the_committed_table_matches_the_committed_locks() -> None:
    rows = gate.load_rows(TOOLS / "lab_exclusions.json")
    assert gate.table_problems(rows, gate.lock_excludes(TOOLS.parents[1])) == []


@pytest.mark.parametrize(
    ("field", "value", "message"),
    [
        ("requirers", [], "needs its requirers"),
        ("requirers", [{"distribution": "crewai", "version": "1.0"}], "exactly the fields"),
        ("removed_modules", [], "removed_modules must be a non-empty list"),
        ("scan_distributions", [""], "scan_distributions must be a non-empty string"),
        ("import_sites", {}, "import_sites must be a list"),
        ("verified_on", "yesterday", "yesterday"),
    ],
)
def test_a_malformed_row_is_refused(tmp_path: Path, field: str, value: Any, message: str) -> None:
    path = tmp_path / "table.json"
    path.write_text(json.dumps([{**RAW_ROW, field: value}]))
    with pytest.raises(ValueError, match=message):
        gate.load_rows(path)


def test_an_unknown_field_is_refused(tmp_path: Path) -> None:
    path = tmp_path / "table.json"
    path.write_text(json.dumps([{**RAW_ROW, "waived": True}]))
    with pytest.raises(ValueError, match="exactly the fields"):
        gate.load_rows(path)


def test_a_repeated_row_is_refused(tmp_path: Path) -> None:
    path = tmp_path / "table.json"
    path.write_text(json.dumps([RAW_ROW, RAW_ROW]))
    with pytest.raises(ValueError, match="repeats"):
        gate.load_rows(path)


def test_an_unknown_project_cannot_pass_as_clean(tmp_path: Path) -> None:
    with pytest.raises(ValueError, match="no reviewed row names envs/other"):
        gate.check_environment("envs/other", [ROW], environment(tmp_path), False)


def test_the_environment_result_reports_each_problem(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    site = environment(tmp_path, requires=("other>=1",))
    second = dataclasses.replace(ROW, excluded="gone-too")
    assert gate.check_environment("envs/app", [ROW, second], site, False) == 1
    out = capsys.readouterr().out
    assert "envs/app: 2 distributions, 2 exclusion violations" in out


@pytest.fixture
def table(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    """Point the gate at a table of its own, holding only `RAW_ROW`."""
    path = tmp_path / "table.json"
    path.write_text(json.dumps([RAW_ROW]))
    monkeypatch.setattr(gate, "TABLE", path)
    return path


def test_the_raw_row_is_the_row_the_inspection_tests_use(table: Path) -> None:
    assert gate.load_rows(table) == [ROW]


@pytest.mark.usefixtures("table")
def test_the_command_line_rejects_a_changed_requirer_version(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    site = environment(tmp_path / "site", version="1.1")
    monkeypatch.setattr(gate, "installed", lambda: site)
    assert gate.main(["gate", "--inspect", "envs/app"]) == 1
    assert "frame 1.1 declares 'gone~=1.0', which no review covers" in capsys.readouterr().out


@pytest.mark.usefixtures("table")
def test_only_the_flag_lets_the_command_line_ignore_a_version(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    site = environment(tmp_path / "site", version="1.1")
    monkeypatch.setattr(gate, "installed", lambda: site)
    assert gate.main(["gate", "--inspect", "envs/app", "--allow-version-drift"]) == 0


@pytest.mark.parametrize(
    "arguments",
    [
        [],
        ["--allow-version-drift"],
        ["repository", "--allow-version-drift"],
        ["repository", "--inspect", "envs/app"],
    ],
)
def test_a_mode_must_be_named_and_only_inspect_takes_the_flag(
    arguments: list[str], capsys: pytest.CaptureFixture[str]
) -> None:
    with pytest.raises(SystemExit) as exit_info:
        gate.main(["gate", *arguments])
    assert exit_info.value.code == 2
    assert "give a repository root, or --inspect with a project" in capsys.readouterr().err


def fake_uv(path: Path, monkeypatch: pytest.MonkeyPatch, status: int) -> Path:
    """Put a `uv` first on PATH; it records its arguments, one a line, and exits."""
    record = path / "uv-arguments"
    tool = path / "bin/uv"
    tool.parent.mkdir()
    tool.write_text(f"#!/bin/sh\nprintf '%s\\n' \"$@\" > '{record}'\nexit {status}\n")
    tool.chmod(0o755)
    monkeypatch.setenv("PATH", f"{tool.parent}{os.pathsep}{os.environ['PATH']}")
    return record


@pytest.mark.usefixtures("table")
def test_the_repository_runs_the_inspection_locked_and_without_the_flag(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    repo = repository(tmp_path.resolve() / "repo", {"envs/app": '"gone"'})
    record = fake_uv(tmp_path, monkeypatch, 0)
    assert gate.main(["gate", str(repo)]) == 0
    assert record.read_text().splitlines() == [
        "run",
        "--project",
        str(repo / "envs/app"),
        "--group",
        "test",
        "--locked",
        "python",
        str(TOOLS / "check_lab_exclusions.py"),
        "--inspect",
        "envs/app",
    ]


@pytest.mark.usefixtures("table")
def test_a_failed_inspection_fails_the_command_line(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    repo = repository(tmp_path / "repo", {"envs/app": '"gone"'})
    fake_uv(tmp_path, monkeypatch, 1)
    assert gate.main(["gate", str(repo)]) == 1


def test_a_table_the_gate_cannot_read_exits_2(
    table: Path, tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    table.write_text("{}")
    assert gate.main(["gate", str(tmp_path)]) == 2
    assert capsys.readouterr().err.startswith("error: the exclusion table must be")


def test_a_table_left_empty_by_the_last_retired_row_passes(
    table: Path, tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    table.write_text("[]")
    repo = repository(tmp_path / "repo", {"envs/app": ""})
    assert gate.main(["gate", str(repo)]) == 0
    assert "0 excluded, 0 reviewed, failed=False" in capsys.readouterr().out


def test_an_empty_table_excuses_no_exclusion(
    table: Path, tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    table.write_text("[]")
    repo = repository(tmp_path / "repo", {"envs/app": '"gone"'})
    assert gate.main(["gate", str(repo)]) == 1
    assert "envs/app/uv.lock excludes gone with no reviewed row" in capsys.readouterr().out


@pytest.mark.parametrize("document", ["{}", "null", '"rows"', "0"])
def test_a_table_that_is_not_a_list_is_refused(tmp_path: Path, document: str) -> None:
    path = tmp_path / "table.json"
    path.write_text(document)
    with pytest.raises(ValueError, match="must be a list"):
        gate.load_rows(path)


def test_the_file_exits_with_what_main_returns() -> None:
    result = subprocess.run(
        [sys.executable, str(TOOLS / "check_lab_exclusions.py"), "--inspect", "no/such/project"],
        capture_output=True,
        text=True,
        timeout=60,
        check=False,
    )
    assert result.returncode == 2
    assert result.stderr == "error: no reviewed row names no/such/project\n"
