"""The audit gate executes the real pinned OSV CLI against a tiny offline database."""

from __future__ import annotations

import json
import shutil
import subprocess
import sys
import tomllib
import zipfile
from pathlib import Path
from typing import Any

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import audit_dependencies as audit
from security_tools import ROOT, clean_environment, tool


def fixture_report() -> dict[str, Any]:
    return {
        "results": [
            {
                "source": {"path": str((ROOT / name).resolve()), "type": "lockfile"},
                "packages": [
                    {"package": {"name": "test-package", "version": "1.0", "ecosystem": ecosystem}}
                ],
            }
            for name, ecosystem in audit.OSV_LOCKFILES.items()
        ]
    }


@pytest.mark.parametrize("code", [1, 127, 128])
def test_osv_failure_cannot_be_reported_clean(code: int) -> None:
    with pytest.raises(ValueError, match=r"failed|status"):
        audit.osv_report(json.dumps(fixture_report()), code)


def test_osv_must_cover_every_lockfile() -> None:
    report = fixture_report()
    report["results"].pop()
    with pytest.raises(ValueError, match="omitted"):
        audit.osv_report(json.dumps(report), 0)


def test_empty_package_set_is_not_a_successful_scan() -> None:
    report = fixture_report()
    report["results"][0]["packages"] = []
    with pytest.raises(ValueError, match="no packages"):
        audit.osv_report(json.dumps(report), 0)


@pytest.mark.parametrize(
    ("version", "advisory_id", "status"),
    [
        ("0.10.4", "GHSA-qwgh-2vcv-g2f7", "passed"),
        ("0.11.0", "GHSA-qwgh-2vcv-g2f7", "failed"),
        ("0.10.4", "RUSTSEC-2099-0001", "failed"),
    ],
)
def test_not_affected_triage_is_scoped_to_exact_version_and_advisory(
    version: str, advisory_id: str, status: str
) -> None:
    report = fixture_report()
    for result in report["results"]:
        if result["source"]["path"] == str(ROOT / "Cargo.lock"):
            result["packages"] = [
                {
                    "package": {
                        "name": "block-buffer",
                        "version": version,
                        "ecosystem": "crates.io",
                    },
                    "vulnerabilities": [{"id": advisory_id}],
                }
            ]
    reduced = audit.osv_report(json.dumps(report), 1)
    assert reduced["status"] == status
    assert bool(reduced["not_affected"]) == (status == "passed")


def test_audit_really_executes_osv_and_blocks_planted_vulnerability(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    executable = tool("osv-scanner")
    for name in (*audit.OSV_LOCKFILES, "osv-scanner.toml"):
        destination = tmp_path / name
        destination.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(ROOT / name, destination)
    lockfile = tomllib.loads((tmp_path / "python/uv.lock").read_text())
    version = next(p["version"] for p in lockfile["package"] if p["name"] == "requests")
    cache = tmp_path / "db"
    for ecosystem in set(audit.OSV_LOCKFILES.values()):
        database = cache / "osv-scalibr" / ecosystem / "all.zip"
        database.parent.mkdir(parents=True)
        with zipfile.ZipFile(database, "w"):
            pass
    database = cache / "osv-scalibr" / "PyPI" / "all.zip"
    with zipfile.ZipFile(database, "w") as bundle:
        bundle.writestr(
            "PYSEC-2099-1.json",
            json.dumps(
                {
                    "schema_version": "1.6.0",
                    "id": "PYSEC-2099-1",
                    "modified": "2026-01-01T00:00:00Z",
                    "details": "synthetic-private-diagnostic",
                    "affected": [
                        {
                            "package": {"name": "requests", "ecosystem": "PyPI"},
                            "versions": [version],
                        }
                    ],
                }
            ),
        )
    monkeypatch.setattr(audit, "ROOT", tmp_path)
    monkeypatch.setattr(audit, "REPORTS", tmp_path / "reports")
    calls = []

    def execute(command: list[str]) -> subprocess.CompletedProcess[str]:
        if command[0] == str(executable):
            calls.append(command)
            environment = clean_environment()
            environment["OSV_SCANNER_LOCAL_DB_CACHE_DIRECTORY"] = str(cache)
            return subprocess.run(
                [*command, "--offline"],
                cwd=tmp_path,
                env=environment,
                capture_output=True,
                text=True,
                timeout=60,
                check=False,
            )
        if command[0] == "pnpm":
            return subprocess.CompletedProcess(
                command,
                0,
                json.dumps(
                    {
                        "metadata": {
                            "vulnerabilities": dict.fromkeys(
                                ("info", "low", "moderate", "high", "critical"), 0
                            )
                        },
                        "advisories": {},
                    }
                ),
                "",
            )
        return subprocess.CompletedProcess(
            command,
            0,
            "",
            json.dumps(
                {
                    "type": "summary",
                    "fields": {
                        name: {"errors": 0, "warnings": 0} for name in ("advisories", "bans")
                    },
                }
            ),
        )

    monkeypatch.setattr(audit, "execute", execute)
    assert audit.main() == 1
    assert len(calls) == 1
    assert calls[0].count("--lockfile") == 6
    result = json.loads((audit.REPORTS / "osv.json").read_text())
    assert result["status"] == "failed"
    assert result["findings"][0]["advisory_id"] == "PYSEC-2099-1"
    assert "synthetic-private-diagnostic" not in capsys.readouterr().out
    with zipfile.ZipFile(database, "w"):
        pass
    assert audit.main() == 0
    assert len(calls) == 2
    result = json.loads((audit.REPORTS / "osv.json").read_text())
    assert result["status"] == "passed"
    assert len(result["sources"]) == 6
