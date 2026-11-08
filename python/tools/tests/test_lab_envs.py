"""Every lab environment is wired everywhere it must be, and nothing starts Chroma."""

from __future__ import annotations

import importlib
import re
import subprocess
import sys
import tomllib
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[3]
LAB = ROOT / "python/lab"
sys.path[:0] = [str(LAB), str(ROOT / "python/tools")]
runner = importlib.import_module("orrery_lab.runner")
checker = importlib.import_module("check_licenses")

CHROMA = re.compile(r"\bchroma", re.IGNORECASE)
# The one source that may name Chroma: it watches for a client, and imports nothing.
MAY_NAME_CHROMA = {"python/lab/orrery_lab/tripwire.py"}


def tracked(*paths: str) -> list[str]:
    return subprocess.run(
        ["git", "ls-files", "--", *paths], cwd=ROOT, capture_output=True, text=True, check=True
    ).stdout.splitlines()


LAB_PROJECTS = sorted(
    str(Path(lock).parent) for lock in tracked("python/lab") if Path(lock).name == "uv.lock"
)


def test_the_lab_projects_are_the_shared_one_and_the_isolated_ones() -> None:
    assert "python/lab" in LAB_PROJECTS
    assert len(LAB_PROJECTS) > 1


@pytest.mark.parametrize("project", LAB_PROJECTS)
def test_a_lab_lock_has_its_license_check(project: str) -> None:
    assert (project, "test") in checker.ISOLATED_PROJECTS


@pytest.mark.parametrize("project", LAB_PROJECTS)
def test_a_lab_lock_is_installed_by_just_check(project: str) -> None:
    script = (ROOT / "scripts/check.sh").read_text()
    assert f"uv sync --project {project} --locked --group test" in script


@pytest.mark.parametrize("project", LAB_PROJECTS)
def test_a_lab_lock_serves_an_app_or_is_the_shared_lock(project: str) -> None:
    assert project == "python/lab" or project in runner.PROJECTS.values()


def test_every_app_project_has_a_lock() -> None:
    assert set(runner.PROJECTS.values()) <= set(LAB_PROJECTS)


def test_the_readme_names_only_the_locked_pydantic_ai_release() -> None:
    lock = tomllib.loads((LAB / "envs/pydantic-ai/uv.lock").read_text())
    locked = next(p["version"] for p in lock["package"] if p["name"] == "pydantic-ai-slim")
    named = re.findall(r"Pydantic\s+AI\s+(\d+\.\d+\.\d+)", (LAB / "README.md").read_text())
    assert named
    assert set(named) == {locked}


def test_the_oracle_harness_has_its_license_check() -> None:
    assert ("python/oracle/live", "dev") in checker.ISOLATED_PROJECTS


def test_no_lab_code_or_script_names_chroma() -> None:
    sources = tracked("python/lab/orrery_lab", "python/lab/checks", "scripts")
    assert sources
    naming = {path for path in sources if CHROMA.search((ROOT / path).read_text(errors="replace"))}
    assert naming == MAY_NAME_CHROMA


@pytest.mark.parametrize("text", ["import chromadb", "chroma run --path .", "from Chroma import x"])
def test_the_chroma_scan_sees_each_form(text: str) -> None:
    assert CHROMA.search(text)
