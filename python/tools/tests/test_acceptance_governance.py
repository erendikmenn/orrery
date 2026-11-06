"""Audit the repository's actual dependency, lockfile and source-file controls."""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
import tomllib
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[3]


def test_acceptance_license_policy_accepts_installed_packages_and_refuses_unknowns() -> None:
    checked = subprocess.run(
        [sys.executable, str(ROOT / "python/tools/check_licenses.py"), str(ROOT)],
        cwd=ROOT,
        capture_output=True,
        text=True,
        timeout=120,
    )
    assert checked.returncode == 0
    assert "all allowed (ADR 0009, ADR 0011, ADR 0020)" in checked.stdout
    assert all(
        ecosystem in checked.stdout
        for ecosystem in ["rust", "rust-harness", "python", "ui", "js-e2e"]
    )
    control = subprocess.run(
        [
            sys.executable,
            "-c",
            "import json; from tools.check_licenses import Package, check; "
            "print(json.dumps(check([Package('python','allowed','1','MIT'), "
            "Package('python','refused','1','AGPL-3.0-only'), "
            "Package('ui','unknown','1',None)])))",
        ],
        cwd=ROOT / "python",
        capture_output=True,
        text=True,
        timeout=30,
    )
    assert control.returncode == 0
    assert json.loads(control.stdout) == [
        "python: refused 1: license 'AGPL-3.0-only' is not allowed (ADR 0009)",
        "ui: unknown 1: no SPDX license information",
    ]


def test_acceptance_source_inventory_and_ignore_rules_exclude_local_artifacts() -> None:
    tracked = subprocess.run(
        ["git", "ls-files", "-z"], cwd=ROOT, capture_output=True, check=True
    ).stdout
    paths = [Path(os.fsdecode(raw)) for raw in tracked.split(b"\0") if raw]
    assert paths
    assert Path("deploy/.env.example") in paths
    for path in paths:
        assert path.parts[0] not in {"reports", "research_notes", "target"}
        assert not {"node_modules", ".venv", "__pycache__", "dist"}.intersection(path.parts)
        assert not path.name.startswith(".env") or path.name == ".env.example"
        assert path.suffix not in {".key", ".p12", ".pfx"}
    hidden = [
        "reports/canary.md",
        "research_notes/canary.md",
        "deploy/.env",
        "python/.env.local",
        "target/canary",
        "ui/node_modules/canary",
        "python/.venv/canary",
    ]
    visible = ["deploy/.env.example", "docs/testing/acceptance-canary.md"]
    checked = subprocess.run(
        ["git", "check-ignore", "--no-index", "--stdin", "-z"],
        cwd=ROOT,
        input="\0".join(hidden + visible).encode() + b"\0",
        capture_output=True,
    )
    assert checked.returncode == 0
    assert set(checked.stdout.decode().strip("\0").split("\0")) == set(hidden)


def test_acceptance_sdk_pins_and_frozen_lockfile_refuse_an_unreviewed_upgrade(
    tmp_path: Path,
) -> None:
    py = tomllib.loads((ROOT / "python/e2e/pyproject.toml").read_text())
    requirements = py["project"]["dependencies"]
    assert "langsmith==0.14.13" in requirements
    assert all("==" in item for item in requirements if item.startswith("opentelemetry"))
    lock = tomllib.loads((ROOT / "python/uv.lock").read_text())
    packages = {(package["name"], package["version"]) for package in lock["package"]}
    for requirement in requirements:
        name, version = requirement.split("==")
        assert (name, version) in packages
    source = ROOT / "js/e2e"
    package = json.loads((source / "package.json").read_text())
    assert package["dependencies"]["langsmith"] == "0.11.2"
    for filename in ["package.json", "pnpm-lock.yaml"]:
        shutil.copyfile(source / filename, tmp_path / filename)
    command = [
        "pnpm",
        "--dir",
        str(tmp_path),
        "install",
        "--frozen-lockfile",
        "--offline",
        "--ignore-scripts",
        "--lockfile-only",
    ]
    valid = subprocess.run(command, cwd=ROOT, capture_output=True, text=True, timeout=60)
    assert valid.returncode == 0
    before = (tmp_path / "pnpm-lock.yaml").read_bytes()
    package["dependencies"]["langsmith"] = "0.0.0"
    (tmp_path / "package.json").write_text(json.dumps(package))
    refused = subprocess.run(command, cwd=ROOT, capture_output=True, text=True, timeout=60)
    assert refused.returncode != 0
    assert "ERR_PNPM_OUTDATED_LOCKFILE" in refused.stdout + refused.stderr
    assert (tmp_path / "pnpm-lock.yaml").read_bytes() == before
    assert (
        json.loads((source / "package.json").read_text())["dependencies"]["langsmith"] == "0.11.2"
    )


@pytest.mark.parametrize("filename", ["Dockerfile", "deploy/docker-compose.yml"])
@pytest.mark.xfail(
    strict=True, reason="B2-GOV-001 / GOV-002: dependency guard ignores deployment images"
)
def test_acceptance_dependency_guard_refuses_forbidden_deployment_image(
    tmp_path: Path, filename: str
) -> None:
    subprocess.run(["git", "init", "--quiet", str(tmp_path)], cwd=ROOT, check=True)
    (tmp_path / "Cargo.toml").write_text('[package]\nname="permitted"\nversion="0.1.0"\n')
    deployment = tmp_path / filename
    deployment.parent.mkdir(parents=True, exist_ok=True)
    deployment.write_text(
        "FROM alpine:3\n" if filename == "Dockerfile" else "services: {app: {image: alpine:3}}\n"
    )
    command = [
        sys.executable,
        "-c",
        "from pathlib import Path; from tools.check_dependencies import check; "
        "import sys; sys.exit(check(Path(sys.argv[1])))",
        str(tmp_path),
    ]
    accepted = subprocess.run(
        command,
        cwd=ROOT,
        env={
            **os.environ,
            "PYTHONPATH": str(ROOT / "python/tools") + os.pathsep + str(ROOT / "python"),
        },
        capture_output=True,
        text=True,
        timeout=30,
    )
    assert accepted.returncode == 0
    assert "0 violation(s)" in accepted.stdout
    deployment.write_text(
        "FROM litellm:latest\n"
        if filename == "Dockerfile"
        else "services: {app: {image: litellm:latest}}\n"
    )
    refused = subprocess.run(
        command,
        cwd=ROOT,
        env={
            **os.environ,
            "PYTHONPATH": str(ROOT / "python/tools") + os.pathsep + str(ROOT / "python"),
        },
        capture_output=True,
        text=True,
        timeout=30,
    )
    assert refused.returncode == 1, {"status": refused.returncode, "summary": refused.stdout}
    assert filename in refused.stdout
    assert "forbidden dependency" in refused.stdout
