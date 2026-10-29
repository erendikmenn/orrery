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


def test_dependency_symlink_cannot_bypass_guard(tmp_path: Path) -> None:
    manifest = tmp_path / "Cargo.lock"
    manifest.symlink_to(tmp_path / "missing")
    with pytest.raises(ValueError, match="symlinks"):
        guard.violations(manifest)
