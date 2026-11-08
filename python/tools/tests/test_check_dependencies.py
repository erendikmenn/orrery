"""The forbidden-dependency guard covers every source workspace and new lockfiles."""

from __future__ import annotations

import importlib.util
import subprocess
import sys
from pathlib import Path

import pytest

TOOLS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(TOOLS))
SPEC = importlib.util.spec_from_file_location("check_dependencies", TOOLS / "check_dependencies.py")
assert SPEC is not None
assert SPEC.loader is not None
guard = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(guard)


@pytest.mark.parametrize(
    "filename",
    [
        "Cargo.lock",
        "harness/Cargo.lock",
        "python/uv.lock",
        "python/worker/pyproject.toml",
        "ui/pnpm-lock.yaml",
        "js/e2e/package.json",
        "python/compat/new/requirements.txt",
        "python/compat/new/poetry.lock",
        "js/new/bun.lockb",
        "js/new/package-lock.json",
    ],
)
def test_new_dependency_files_cannot_introduce_forbidden_package(
    tmp_path: Path, filename: str, capsys: pytest.CaptureFixture[str]
) -> None:
    subprocess.run(["git", "init", "--quiet", str(tmp_path)], check=True)
    declaration = tmp_path / filename
    declaration.parent.mkdir(parents=True, exist_ok=True)
    declaration.write_text('# Policy: no LiteLLM\nname = "permitted"\n')
    assert guard.check(tmp_path) == 0
    declaration.write_text('# A transitive dependency\nname = "LiTeLlM"\n')
    assert guard.check(tmp_path) == 1
    assert f"{filename}:2:" in capsys.readouterr().out


@pytest.mark.parametrize(
    ("declared", "name"),
    [
        ('name = "pypdfium2"', "pypdfium2"),
        ('name = "PyPdfium2"', "pypdfium2"),
        ('name = "pypdfium2-raw"', "pypdfium2"),
        ('name = "litellm"', "litellm"),
    ],
)
def test_the_message_names_the_forbidden_package(
    tmp_path: Path, declared: str, name: str, capsys: pytest.CaptureFixture[str]
) -> None:
    subprocess.run(["git", "init", "--quiet", str(tmp_path)], check=True)
    (tmp_path / "uv.lock").write_text(f"{declared}\n")
    assert guard.check(tmp_path) == 1
    assert f"uv.lock:1: forbidden dependency {name}\n" in capsys.readouterr().out


def test_a_marker_gated_lock_line_is_still_forbidden(tmp_path: Path) -> None:
    lock = tmp_path / "uv.lock"
    lock.write_text(
        'dependencies = [\n    { name = "pypdfium2", marker = "sys_platform == \'win32\'" },\n]\n'
    )
    assert guard.violations(lock) == [(2, "pypdfium2")]


def test_a_comment_naming_the_package_stays_clean(tmp_path: Path) -> None:
    manifest = tmp_path / "pyproject.toml"
    manifest.write_text("# Leaving it out keeps pypdfium2 away.\n  # And litellm.\n")
    assert guard.violations(manifest) == []


def test_one_line_naming_both_packages_reports_both(tmp_path: Path) -> None:
    lock = tmp_path / "uv.lock"
    lock.write_text('names = ["litellm", "pypdfium2"]\n')
    assert guard.violations(lock) == [(1, "litellm"), (1, "pypdfium2")]


def test_dependency_symlink_cannot_bypass_guard(tmp_path: Path) -> None:
    manifest = tmp_path / "Cargo.lock"
    manifest.symlink_to(tmp_path / "missing")
    with pytest.raises(ValueError, match="symlinks"):
        guard.violations(manifest)
