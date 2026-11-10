"""Tests for tools/check_licenses.py."""

from __future__ import annotations

import importlib.util
import json
import subprocess
import sys
from email.message import Message
from pathlib import Path
from types import ModuleType
from typing import Any, cast

import pytest

TOOLS = Path(__file__).resolve().parents[1]


def load_checker() -> ModuleType:
    spec = importlib.util.spec_from_file_location("check_licenses", TOOLS / "check_licenses.py")
    assert spec is not None
    assert spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules["check_licenses"] = module
    spec.loader.exec_module(module)
    return module


checker = load_checker()


@pytest.mark.parametrize(
    ("expression", "expected"),
    [
        ("MIT", True),
        ("mit", True),
        ("Apache-2.0", True),
        ("GPL-3.0-only", False),
        ("AGPL-3.0-or-later", False),
        ("BUSL-1.1", False),
        ("MIT OR GPL-3.0-only", True),
        ("MIT AND GPL-3.0-only", False),
        ("(MIT OR Apache-2.0) AND Unicode-3.0", True),
        ("(MIT OR GPL-2.0-only) AND (BSD-3-Clause OR LGPL-2.1-or-later)", True),
        ("Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT", True),
        ("Apache-2.0 WITH LLVM-exception", True),
        ("GPL-2.0-only WITH Classpath-exception-2.0", False),
        ("MIT/Apache-2.0", True),
        ("Apache-2.0 OR BSL-1.0", True),
        ("BSL-1.0", False),
        ("Unlicense", False),
        ("PSF-2.0", False),
        ("MPL-2.0 AND (Apache-2.0 OR MIT)", True),
    ],
)
def test_spdx_expressions_follow_adr_0009(expression: str, expected: bool) -> None:
    assert checker.allowed(expression) is expected


def test_package_exception_allows_only_its_license() -> None:
    assert checker.allowed("Unlicense", ["Unlicense"])
    assert not checker.allowed("GPL-3.0-only", ["Unlicense"])


@pytest.mark.parametrize("expression", ["", "(MIT", "MIT)", "MIT OR", "AND MIT", "MIT MIT"])
def test_malformed_expressions_are_errors(expression: str) -> None:
    with pytest.raises(checker.LicenseError):
        checker.allowed(expression)


def metadata(**fields: Any) -> Message:
    message = Message()
    for name, value in fields.items():
        for item in value if isinstance(value, list) else [value]:
            message[name.replace("_", "-")] = item
    return message


def test_python_license_prefers_the_pep_639_expression() -> None:
    meta = metadata(
        License_Expression="MPL-2.0 AND (Apache-2.0 OR MIT)",
        Classifier=["License :: OSI Approved :: GNU General Public License v3 (GPLv3)"],
    )
    assert checker.python_license(cast(Any, meta)) == "MPL-2.0 AND (Apache-2.0 OR MIT)"


def test_python_license_maps_classifiers_and_short_fields() -> None:
    both = metadata(
        Classifier=[
            "License :: OSI Approved :: MIT License",
            "License :: OSI Approved :: Apache Software License",
        ]
    )
    assert checker.python_license(cast(Any, both)) == "Apache-2.0 OR MIT"
    assert checker.python_license(cast(Any, metadata(License="3-Clause BSD License"))) == (
        "BSD-3-Clause"
    )
    assert checker.python_license(cast(Any, metadata(License="BSD-2-Clause"))) == "BSD-2-Clause"
    # A full license text instead of a name tells nothing.
    assert checker.python_license(cast(Any, metadata(License="Copyright (c)\nPermission"))) is None


def test_check_reports_unknown_and_disallowed_packages() -> None:
    package = checker.Package
    problems = checker.check(
        [
            package("rust", "serde", "1.0.0", "MIT OR Apache-2.0"),
            package("ui", "isbot", "5.2.2", "Unlicense"),
            package("python", "typing_extensions", "4.16.0", "PSF-2.0"),
            package("ui", "other-unlicensed", "1.0.0", "Unlicense"),
            package("python", "gpl-thing", "1.0", "GPL-3.0-only"),
            package("rust", "mystery", "0.1.0", None),
        ]
    )
    assert problems == [
        "ui: other-unlicensed 1.0.0: license 'Unlicense' is not allowed (ADR 0009)",
        "python: gpl-thing 1.0: license 'GPL-3.0-only' is not allowed (ADR 0009)",
        "rust: mystery 0.1.0: no SPDX license information",
    ]


def test_ui_packages_need_installed_node_modules(tmp_path: Path) -> None:
    (tmp_path / "ui").mkdir()
    with pytest.raises(checker.NotInstalledError, match="just install"):
        list(checker.ui_packages(tmp_path))


def test_every_pnpm_project_needs_installed_node_modules(tmp_path: Path) -> None:
    for _, directory in checker.PNPM_PROJECTS:
        (tmp_path / directory).mkdir(parents=True)
    with pytest.raises(checker.NotInstalledError, match="js/e2e/node_modules"):
        list(checker.pnpm_packages(tmp_path, "js-e2e", "js/e2e"))


@pytest.mark.parametrize(
    ("harness_license", "expected_status", "expected_message"),
    [
        ("MIT", 0, "1 rust-harness"),
        ("GPL-3.0-only", 1, "rust-harness: dependency 1.0: license 'GPL-3.0-only'"),
        (None, 1, "rust-harness: dependency 1.0: no SPDX license information"),
    ],
)
def test_main_checks_both_locked_rust_workspaces(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    harness_license: str | None,
    expected_status: int,
    expected_message: str,
) -> None:
    repo = tmp_path.resolve()
    checked_workspaces: list[Path] = []

    def cargo_metadata(
        command: list[str], *, cwd: Path, check: bool, capture_output: bool, text: bool
    ) -> subprocess.CompletedProcess[str]:
        assert command == ["cargo", "metadata", "--format-version", "1", "--locked"]
        assert check
        assert capture_output
        assert text
        assert cwd in (repo, repo / "harness", repo / "fuzz")
        checked_workspaces.append(cwd)
        packages = [
            {"source": None, "name": "local-crate", "version": "0.1", "license": None},
            {
                "source": "registry+https://github.com/rust-lang/crates.io-index",
                "name": "dependency",
                "version": "1.0",
                "license": harness_license if cwd == repo / "harness" else "MIT",
            },
        ]
        return subprocess.CompletedProcess(command, 0, stdout=json.dumps({"packages": packages}))

    monkeypatch.setattr(checker.subprocess, "run", cargo_metadata)
    monkeypatch.setattr(checker, "python_packages", lambda _lockfile: iter(()))
    monkeypatch.setattr(checker, "pnpm_packages", lambda *_args: iter(()))
    monkeypatch.setattr(checker, "ISOLATED_PROJECTS", ())

    assert checker.main(["check_licenses.py", str(repo)]) == expected_status
    assert checked_workspaces == [repo, repo / "harness", repo / "fuzz"]
    assert expected_message in capsys.readouterr().out


def no_other_packages(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(checker, "RUST_PROJECTS", ())
    monkeypatch.setattr(checker, "PNPM_PROJECTS", ())
    monkeypatch.setattr(checker, "python_packages", lambda _lockfile: iter(()))


def test_main_checks_each_isolated_project_with_its_own_group(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    repo = tmp_path.resolve()
    (repo / "lab").mkdir()
    (repo / "live").mkdir()
    commands: list[list[str]] = []

    def uv(command: list[str], *, check: bool) -> subprocess.CompletedProcess[str]:
        assert not check
        commands.append(command)
        return subprocess.CompletedProcess(command, 0)

    no_other_packages(monkeypatch)
    monkeypatch.setattr(checker, "ISOLATED_PROJECTS", (("lab", "test"), ("live", "dev")))
    monkeypatch.setattr(checker.subprocess, "run", uv)

    assert checker.main(["check_licenses.py", str(repo)]) == 0
    assert [command[3:6] for command in commands] == [
        [str(repo / "lab"), "--group", "test"],
        [str(repo / "live"), "--group", "dev"],
    ]
    assert all("--locked" in command for command in commands)
    assert [command[-1] for command in commands] == [
        str(repo / "lab/uv.lock"),
        str(repo / "live/uv.lock"),
    ]


def test_a_violation_in_an_isolated_project_fails_the_check(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    repo = tmp_path.resolve()
    (repo / "lab").mkdir()
    no_other_packages(monkeypatch)
    monkeypatch.setattr(checker, "ISOLATED_PROJECTS", (("lab", "test"),))
    monkeypatch.setattr(
        checker.subprocess,
        "run",
        lambda command, check: subprocess.CompletedProcess(command, 1),
    )
    assert checker.main(["check_licenses.py", str(repo)]) == 1


def test_a_missing_isolated_project_fails_instead_of_being_skipped(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    no_other_packages(monkeypatch)
    monkeypatch.setattr(checker, "ISOLATED_PROJECTS", (("gone", "test"),))
    assert checker.main(["check_licenses.py", str(tmp_path)]) == 2
    assert "gone is missing" in capsys.readouterr().err


@pytest.mark.parametrize(("name", "license_id"), [("numpy", "0BSD"), ("Pillow", "MIT-CMU")])
def test_test_only_exceptions_never_apply_to_runtime_or_other_packages(
    name: str, license_id: str
) -> None:
    package = checker.Package
    assert checker.check([package("python", name, "1", license_id, test_only=True)]) == []
    for ecosystem, candidate, test_only in [
        ("python", name, False),
        ("python", "another-package", True),
        ("rust", name, True),
    ]:
        assert checker.check([package(ecosystem, candidate, "1", license_id, test_only)])
    assert checker.check([package("python", name, "1", "GPL-3.0-only", True)])


def test_font_exception_admits_the_two_ui_fonts_and_no_other_ofl_package() -> None:
    package = checker.Package
    fonts = [
        package("ui", "@fontsource/inter", "5.3.0", "OFL-1.1"),
        package("ui", "@fontsource/jetbrains-mono", "5.3.0", "OFL-1.1"),
    ]
    assert checker.check(fonts) == []
    others = [
        package("ui", "@fontsource/roboto", "5.3.0", "OFL-1.1"),
        package("ui", "@fontsource-variable/inter", "5.3.0", "OFL-1.1"),
        package("ui", "inter", "1.0.0", "OFL-1.1"),
        package("js-e2e", "@fontsource/inter", "5.3.0", "OFL-1.1"),
        package("js-lab", "@fontsource/jetbrains-mono", "5.3.0", "OFL-1.1"),
        package("python", "inter", "1.0", "OFL-1.1"),
        package("rust", "jetbrains-mono", "1.0.0", "OFL-1.1"),
    ]
    problems = checker.check(others)
    assert len(problems) == len(others)
    assert all("'OFL-1.1' is not allowed" in problem for problem in problems)
    # The exception is the font license, not any license of those packages.
    assert checker.check([package("ui", "@fontsource/inter", "5.4.0", "GPL-3.0-only")])
    assert not checker.allowed("OFL-1.1")


@pytest.mark.parametrize("license_id", ["CDLA-Permissive-2.0", "CC-BY-4.0", "ODC-BY-1.0"])
def test_data_licenses_are_not_code_exceptions(license_id: str) -> None:
    assert not checker.allowed(license_id)
    assert checker.check([checker.Package("python", "numpy", "1", license_id, True)])


def write_scope_lock(tmp_path: Path, extra: str = "") -> Path:
    (tmp_path / "pyproject.toml").write_text('[build-system]\nrequires = ["builder"]\n')
    (tmp_path / "worker").mkdir()
    (tmp_path / "worker/pyproject.toml").write_text('[project]\nname = "worker"\n')
    lockfile = tmp_path / "uv.lock"
    lockfile.write_text(
        """
[manifest.dependency-groups]
test = [{name = "converter"}]
dev = [{name = "lint"}]
[[package]]
name = "worker"
version = "1"
source = {editable = "worker"}
dependencies = [{name = "http"}]
"""
        + extra
        + """
[[package]]
name = "converter"
version = "1"
dependencies = [{name = "numpy"}, {name = "pillow"}, {name = "http"}]
[[package]]
name = "numpy"
version = "2"
[[package]]
name = "pillow"
version = "3"
[[package]]
name = "http"
version = "1"
[[package]]
name = "lint"
version = "1"
"""
    )
    return lockfile


def test_scope_includes_transitive_test_dependencies_but_excludes_shared_runtime(
    tmp_path: Path,
) -> None:
    lockfile = write_scope_lock(tmp_path)
    assert checker.test_only_packages(lockfile) == {
        ("converter", "1"),
        ("numpy", "2"),
        ("pillow", "3"),
    }


@pytest.mark.parametrize("group", ["dev-dependencies.dev", "optional-dependencies"])
def test_general_dev_and_optional_runtime_paths_override_test_scope(
    tmp_path: Path, group: str
) -> None:
    section = (
        "[package.dev-dependencies]"
        if group == "dev-dependencies.dev"
        else "[package.optional-dependencies]"
    )
    lockfile = write_scope_lock(tmp_path, section + '\ndev = [{name = "numpy"}]\n')
    assert ("numpy", "2") not in checker.test_only_packages(lockfile)


def test_build_dependency_cannot_receive_test_exception(tmp_path: Path) -> None:
    lockfile = write_scope_lock(tmp_path)
    with lockfile.open("a") as stream:
        stream.write(
            '\n[[package]]\nname = "builder"\nversion = "1"\ndependencies = [{name = "numpy"}]\n'
        )
    assert ("numpy", "2") not in checker.test_only_packages(lockfile)


def test_missing_local_manifest_and_broken_graph_fail_closed(tmp_path: Path) -> None:
    lockfile = write_scope_lock(tmp_path)
    lockfile.write_text(lockfile.read_text().replace('{name = "numpy"}', '{name = "missing"}'))
    with pytest.raises(ValueError, match="unresolved"):
        checker.test_only_packages(lockfile)
    (tmp_path / "worker/pyproject.toml").unlink()
    with pytest.raises(FileNotFoundError):
        checker.test_only_packages(lockfile)


@pytest.mark.parametrize("license", ["PSF-2.0", "CNRI-Python", "MIT AND PSF-2.0"])
def test_amended_exceptions_are_exclusive_to_test_graph(license: str) -> None:
    assert checker.check([checker.Package("python", "example", "1", license, True)]) == []
    assert checker.check([checker.Package("python", "example", "1", license, False)])
    assert checker.check([checker.Package("rust", "example", "1", license, True)])


def test_reviewed_license_is_version_pinned_even_with_readable_new_metadata() -> None:
    assert checker.check([checker.Package("python", "smolagents", "1.26.0", None, True)]) == []
    for expression in (None, "Apache-2.0"):
        problems = checker.check(
            [checker.Package("python", "smolagents", "1.26.1", expression, True)]
        )
        assert len(problems) == 1
        assert "re-verification" in problems[0]


def test_manual_review_never_overrides_readable_forbidden_license() -> None:
    assert checker.check([checker.Package("python", "smolagents", "1.26.0", "GPL-3.0", True)])


def test_manual_table_has_verifiable_sources_and_dates() -> None:
    rows = json.loads((TOOLS / "manual_licenses.json").read_text())
    assert checker.manual_licenses()
    assert all(row["source_url"].startswith("https://") and row["verified_on"] for row in rows)
