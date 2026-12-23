"""The audit gate executes the real pinned OSV CLI against a tiny offline database."""

from __future__ import annotations

import json
import re
import shutil
import subprocess
import sys
import tomllib
import zipfile
from dataclasses import replace
from datetime import date, timedelta
from pathlib import Path, PurePosixPath
from typing import Any

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import audit_dependencies as audit
from security_tools import ROOT, clean_environment, tool

# A lock of any package manager a tracked manifest could bring in.
LOCK_NAME = re.compile(
    r"(uv\.lock|pnpm-lock\.yaml|Cargo\.lock|package-lock\.json|yarn\.lock|poetry\.lock"
    r"|Pipfile\.lock|pdm\.lock|bun\.lock|go\.sum|Gemfile\.lock|requirements.*\.txt)"
)
MANIFESTS = {"pyproject.toml", "package.json", "Cargo.toml"}
LAB_LOCK = "python/lab/envs/crewai/uv.lock"
# The committed table, kept before the fixture below empties it for each test.
ACCEPTED = audit.OSV_ACCEPTED_TEST_ONLY
NO_FIX = audit.ACCEPTED_NO_FIX
# ADR 0030 rests on all of these. None is in the lock, so the gate passes the same
# with any of them gone: only this list sees the protection shrink.
CHROMADB_REQUIRED_ABSENT = frozenset(
    {
        "fastapi",
        "sentence-transformers",
        "transformers",
        "torch",
        "fastembed",
        "instructorembedding",
        "text2vec",
        "open-clip-torch",
    }
)
TODAY = date(2026, 11, 7)
CVES = ("CVE-2026-0001", "CVE-2026-0002")
ENTRY = audit.AcceptedTestOnly(
    lockfile=LAB_LOCK,
    ecosystem="PyPI",
    package="fixture-db",
    version="1.5.9",
    issues=frozenset(CVES),
    requires_absent=frozenset({"server_package", "model-loader"}),
    reviewed=TODAY,
    review_by=TODAY + timedelta(days=90),
)


# The same two issues with no fix, in a lock with product code in it.
UNFIXED = audit.AcceptedNoFix(
    lockfile="python/uv.lock",
    ecosystem="PyPI",
    package="fixture-db",
    version="1.5.9",
    issues=frozenset(CVES),
    reviewed=TODAY,
    review_by=TODAY + timedelta(days=31),
)
NOTE = audit.AcceptedNoFix(
    lockfile="Cargo.lock",
    ecosystem="crates.io",
    package="old-crate",
    version="0.4.0",
    issues=frozenset({"RUSTSEC-2099-0001"}),
    reviewed=TODAY,
    review_by=TODAY + timedelta(days=90),
)


@pytest.fixture(autouse=True)
def no_accepted_advisories(monkeypatch: pytest.MonkeyPatch) -> None:
    """An entry that matches nothing fails, so each test states the table it needs."""
    monkeypatch.setattr(audit, "OSV_ACCEPTED_TEST_ONLY", ())
    monkeypatch.setattr(audit, "ACCEPTED_NO_FIX", ())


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


def clean_tool_result(command: list[str]) -> subprocess.CompletedProcess[str]:
    """What pnpm or cargo-deny prints for an audit with nothing to report."""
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
                "fields": {name: {"errors": 0, "warnings": 0} for name in ("advisories", "bans")},
            }
        ),
    )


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
        return clean_tool_result(command)

    monkeypatch.setattr(audit, "execute", execute)
    assert audit.main() == 1
    assert len(calls) == 1
    assert calls[0].count("--lockfile") == len(audit.OSV_LOCKFILES)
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
    assert len(result["sources"]) == len(audit.OSV_LOCKFILES)


def tracked() -> list[str]:
    return subprocess.run(
        ["git", "ls-files"], cwd=ROOT, capture_output=True, text=True, check=True
    ).stdout.splitlines()


@pytest.fixture
def stubbed_tools(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> list[list[str]]:
    """Run `audit.main` with no scanner behind it; returns the commands it executed."""
    commands: list[list[str]] = []

    def execute(command: list[str]) -> subprocess.CompletedProcess[str]:
        commands.append(command)
        return clean_tool_result(command)

    monkeypatch.setattr(audit, "ROOT", tmp_path)
    monkeypatch.setattr(audit, "REPORTS", tmp_path / "reports")
    monkeypatch.setattr(audit, "tool", Path)
    monkeypatch.setattr(audit, "osv_scan", lambda: {"status": "passed"})
    monkeypatch.setattr(audit, "execute", execute)
    return commands


def test_pnpm_audits_every_tracked_pnpm_project(
    tmp_path: Path, stubbed_tools: list[list[str]]
) -> None:
    assert audit.main() == 0
    audited = {
        Path(command[2]).relative_to(tmp_path).as_posix()
        for command in stubbed_tools
        if command[0] == "pnpm"
    }
    assert audited == {
        str(PurePosixPath(path).parent)
        for path in tracked()
        if PurePosixPath(path).name == "pnpm-lock.yaml"
    }


def test_an_interrupted_audit_leaves_no_earlier_report(
    stubbed_tools: list[list[str]], monkeypatch: pytest.MonkeyPatch
) -> None:
    assert audit.main() == 0
    assert {path.name for path in audit.REPORTS.iterdir()} == {
        "rust.json",
        "rust-harness.json",
        "rust-fuzz.json",
        "ui.json",
        "js-e2e.json",
        "js-lab.json",
        "osv.json",
    }

    def interrupted(_command: list[str]) -> subprocess.CompletedProcess[str]:
        raise OSError

    monkeypatch.setattr(audit, "execute", interrupted)
    assert audit.main() == 1
    assert list(audit.REPORTS.iterdir()) == []


def record(
    identifier: str, *aliases: str, package: str = "fixture-db", fixed: str | None = None
) -> dict[str, Any]:
    """An OSV record as the scanner returns it, with no fix unless ``fixed`` is given."""
    last = {"fixed": fixed} if fixed else {"last_affected": "1.5.9"}
    return {
        "id": identifier,
        "aliases": list(aliases),
        "summary": "synthetic-private-diagnostic",
        "affected": [
            {
                "package": {"name": package, "ecosystem": "PyPI"},
                "ranges": [{"type": "ECOSYSTEM", "events": [{"introduced": "1.0.0"}, last]}],
            }
        ],
    }


def groups() -> list[dict[str, Any]]:
    return [
        {"ids": ["GHSA-1"], "aliases": ["CVE-2026-0001", "GHSA-1"], "max_severity": "10.0"},
        {"ids": ["GHSA-2"], "aliases": ["CVE-2026-0002", "GHSA-2"], "max_severity": "8.8"},
    ]


def accepted_scan(
    *extra: dict[str, Any],
    path: str = LAB_LOCK,
    version: str = "1.5.9",
    also_locked: tuple[str, ...] = (),
) -> str:
    """A scan where the fixture package has its two accepted CVEs, and ``extra``."""
    report = fixture_report()
    for result in report["results"]:
        if result["source"]["path"] == str((ROOT / path).resolve()):
            result["packages"] = [
                {
                    "package": {"name": "fixture-db", "version": version, "ecosystem": "PyPI"},
                    "vulnerabilities": [
                        record("GHSA-1", "CVE-2026-0001"),
                        record("GHSA-2", "CVE-2026-0002"),
                        *extra,
                    ],
                    "groups": groups(),
                },
                *(
                    {"package": {"name": name, "version": "1.0", "ecosystem": "PyPI"}}
                    for name in also_locked
                ),
            ]
    return json.dumps(report)


def reasons(report: dict[str, Any]) -> list[str]:
    return [violation["reason"] for violation in report["acceptance_violations"]]


def test_an_accepted_advisory_passes_and_says_so(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(audit, "OSV_ACCEPTED_TEST_ONLY", (ENTRY,))
    report = audit.osv_report(accepted_scan(), 1, TODAY)
    assert report["status"] == "passed_with_accepted"
    assert report["findings"] == []
    assert report["acceptance_violations"] == []
    assert report["accepted_test_only"] == [
        {
            "path": LAB_LOCK,
            "ecosystem": "PyPI",
            "package": "fixture-db",
            "version": "1.5.9",
            "issue": "CVE-2026-0001",
            "advisory_ids": ["GHSA-1"],
            "max_severity": "10.0",
            "review_by": "2027-02-05",
            "review_due_soon": False,
        },
        {
            "path": LAB_LOCK,
            "ecosystem": "PyPI",
            "package": "fixture-db",
            "version": "1.5.9",
            "issue": "CVE-2026-0002",
            "advisory_ids": ["GHSA-2"],
            "max_severity": "8.8",
            "review_by": "2027-02-05",
            "review_due_soon": False,
        },
    ]
    assert "synthetic-private-diagnostic" not in json.dumps(report)


def test_the_same_cve_blocks_on_another_lockfile(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(audit, "OSV_ACCEPTED_TEST_ONLY", (ENTRY,))
    report = audit.osv_report(accepted_scan(path="python/uv.lock"), 1, TODAY)
    assert report["status"] == "failed"
    assert {finding["path"] for finding in report["findings"]} == {"python/uv.lock"}
    assert reasons(report) == ["no_longer_matches"]
    assert report["accepted_test_only"] == []


def test_the_same_cve_blocks_on_another_version(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(audit, "OSV_ACCEPTED_TEST_ONLY", (ENTRY,))
    report = audit.osv_report(accepted_scan(version="1.6.0"), 1, TODAY)
    assert report["status"] == "failed"
    assert {finding["version"] for finding in report["findings"]} == {"1.6.0"}
    assert report["accepted_test_only"] == []


@pytest.mark.parametrize(
    "extra",
    [
        record("GHSA-3", "CVE-2026-0003"),
        record("GHSA-3"),
        record("GHSA-3", "CVE-2026-0001", "CVE-2026-0003"),
    ],
    ids=["another-cve", "no-cve", "accepted-and-another-cve"],
)
def test_a_new_issue_on_the_accepted_package_blocks(
    extra: dict[str, Any], monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(audit, "OSV_ACCEPTED_TEST_ONLY", (ENTRY,))
    report = audit.osv_report(accepted_scan(extra), 1, TODAY)
    assert report["status"] == "failed"
    assert [finding["advisory_id"] for finding in report["findings"]] == ["GHSA-3"]
    assert len(report["accepted_test_only"]) == 2


def test_a_new_record_aliasing_an_accepted_cve_stays_accepted_and_is_reported(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(audit, "OSV_ACCEPTED_TEST_ONLY", (ENTRY,))
    report = audit.osv_report(accepted_scan(record("PYSEC-1", "CVE-2026-0002")), 1, TODAY)
    assert report["status"] == "passed_with_accepted"
    assert [row["advisory_ids"] for row in report["accepted_test_only"]] == [
        ["GHSA-1"],
        ["GHSA-2", "PYSEC-1"],
    ]


def test_a_record_whose_own_id_is_the_cve_is_accepted(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(audit, "OSV_ACCEPTED_TEST_ONLY", (ENTRY,))
    report = audit.osv_report(accepted_scan(record("CVE-2026-0001")), 1, TODAY)
    assert report["status"] == "passed_with_accepted"
    assert report["accepted_test_only"][0]["advisory_ids"] == ["CVE-2026-0001", "GHSA-1"]


def test_a_fixed_event_blocks_every_record_of_the_entry(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(audit, "OSV_ACCEPTED_TEST_ONLY", (ENTRY,))
    fixed = record("PYSEC-1", "CVE-2026-0002", fixed="1.6.0")
    report = audit.osv_report(accepted_scan(fixed), 1, TODAY)
    assert report["status"] == "failed"
    assert report["acceptance_violations"] == [
        {
            "path": LAB_LOCK,
            "package": "fixture-db",
            "version": "1.5.9",
            "reason": "fixed_event",
            "ids": ["PYSEC-1"],
        }
    ]
    assert {finding["advisory_id"] for finding in report["findings"]} == {
        "GHSA-1",
        "GHSA-2",
        "PYSEC-1",
    }
    assert report["accepted_test_only"] == []


def test_a_fix_for_another_package_in_the_record_does_not_count(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(audit, "OSV_ACCEPTED_TEST_ONLY", (ENTRY,))
    other = record("PYSEC-1", "CVE-2026-0002")
    other["affected"] += record("PYSEC-1", package="other-db", fixed="2.0")["affected"]
    assert audit.osv_report(accepted_scan(other), 1, TODAY)["status"] == "passed_with_accepted"


def test_a_record_that_does_not_cover_the_package_cannot_be_accepted(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(audit, "OSV_ACCEPTED_TEST_ONLY", (ENTRY,))
    stray = record("PYSEC-1", "CVE-2026-0002", package="other-db")
    with pytest.raises(ValueError, match="does not cover"):
        audit.osv_report(accepted_scan(stray), 1, TODAY)


@pytest.mark.parametrize("name", ["server-package", "model-loader"])
def test_a_required_absent_package_entering_the_lock_blocks(
    name: str, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(audit, "OSV_ACCEPTED_TEST_ONLY", (ENTRY,))
    report = audit.osv_report(accepted_scan(also_locked=(name,)), 1, TODAY)
    assert report["status"] == "failed"
    assert reasons(report) == ["required_absent_present"]
    assert report["acceptance_violations"][0]["ids"] == [name]
    assert len(report["findings"]) == 2
    assert report["accepted_test_only"] == []


def test_a_required_absent_package_in_another_lock_does_not_count(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(audit, "OSV_ACCEPTED_TEST_ONLY", (ENTRY,))
    report = json.loads(accepted_scan())
    next(r for r in report["results"] if r["source"]["path"].endswith("python/uv.lock"))[
        "packages"
    ][0]["package"]["name"] = "server-package"
    assert audit.osv_report(json.dumps(report), 1, TODAY)["status"] == "passed_with_accepted"


def test_an_entry_that_matches_nothing_fails_a_clean_scan(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(audit, "OSV_ACCEPTED_TEST_ONLY", (ENTRY,))
    report = audit.osv_report(json.dumps(fixture_report()), 0, TODAY)
    assert report["status"] == "failed"
    assert reasons(report) == ["no_longer_matches"]
    assert report["acceptance_violations"][0]["ids"] == sorted(CVES)


def test_an_entry_wider_than_the_scan_blocks(monkeypatch: pytest.MonkeyPatch) -> None:
    wider = replace(ENTRY, issues=frozenset({*CVES, "CVE-2026-0003"}))
    monkeypatch.setattr(audit, "OSV_ACCEPTED_TEST_ONLY", (wider,))
    report = audit.osv_report(accepted_scan(), 1, TODAY)
    assert report["status"] == "failed"
    assert report["acceptance_violations"][0]["ids"] == ["CVE-2026-0003"]
    assert len(report["findings"]) == 2


def test_the_day_of_the_review_passes_and_flags_and_the_next_day_fails(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(audit, "OSV_ACCEPTED_TEST_ONLY", (ENTRY,))
    report = audit.osv_report(accepted_scan(), 1, ENTRY.review_by)
    assert report["status"] == "passed_with_accepted"
    assert all(row["review_due_soon"] for row in report["accepted_test_only"])
    report = audit.osv_report(accepted_scan(), 1, ENTRY.review_by + timedelta(days=1))
    assert report["status"] == "failed"
    assert reasons(report) == ["review_date_passed"]
    assert report["accepted_test_only"] == []


@pytest.mark.parametrize(("days", "due"), [(31, False), (30, True)])
def test_a_review_is_flagged_30_days_ahead(
    days: int, due: bool, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(audit, "OSV_ACCEPTED_TEST_ONLY", (ENTRY,))
    report = audit.osv_report(accepted_scan(), 1, ENTRY.review_by - timedelta(days=days))
    assert [row["review_due_soon"] for row in report["accepted_test_only"]] == [due, due]


def test_a_scan_with_no_entry_in_use_stays_plainly_passed() -> None:
    report = audit.osv_report(json.dumps(fixture_report()), 0, TODAY)
    assert report["status"] == "passed"
    assert report["accepted_test_only"] == []


def test_an_accepted_scan_that_exits_clean_is_inconsistent(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(audit, "OSV_ACCEPTED_TEST_ONLY", (ENTRY,))
    with pytest.raises(ValueError, match="status"):
        audit.osv_report(accepted_scan(), 0, TODAY)


def test_an_issue_with_no_fix_is_accepted_apart_from_the_test_only_ones(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(audit, "ACCEPTED_NO_FIX", (UNFIXED,))
    report = audit.osv_report(accepted_scan(path=UNFIXED.lockfile), 1, TODAY)
    assert report["status"] == "passed_with_accepted"
    assert report["findings"] == report["accepted_test_only"] == []
    assert [row["issue"] for row in report["accepted_no_fix"]] == list(CVES)
    blocked = audit.osv_report(
        accepted_scan(record("GHSA-3", "CVE-2026-0003"), path=UNFIXED.lockfile), 1, TODAY
    )
    assert blocked["status"] == "failed"
    assert [finding["advisory_id"] for finding in blocked["findings"]] == ["GHSA-3"]


def test_only_the_named_old_fix_is_not_a_fix(monkeypatch: pytest.MonkeyPatch) -> None:
    """A bug that came back: its record still names the commit that once fixed it."""
    entry = replace(UNFIXED, old_fixes=frozenset({"0ld"}))
    monkeypatch.setattr(audit, "ACCEPTED_NO_FIX", (entry,))
    returned = record("PYSEC-1", "CVE-2026-0002")
    events = [{"introduced": "a"}, {"fixed": "0ld"}, {"introduced": "b"}]
    returned["affected"][0]["ranges"].append({"type": "GIT", "events": events})
    scan = accepted_scan(returned, path=entry.lockfile)
    assert audit.osv_report(scan, 1, TODAY)["status"] == "passed_with_accepted"
    events.append({"fixed": "new"})
    report = audit.osv_report(accepted_scan(returned, path=entry.lockfile), 1, TODAY)
    assert report["status"] == "failed"
    assert reasons(report) == ["fixed_event"]


def crate_scan(informational: str | None, *others: dict[str, Any]) -> str:
    """A scan where the fixture crate has its accepted id, as this kind of advisory."""
    report = fixture_report()
    note = record("RUSTSEC-2099-0001", package="old-crate")
    note["affected"][0]["database_specific"] = {"informational": informational}
    for result in report["results"]:
        if result["source"]["path"] == str((ROOT / "Cargo.lock").resolve()):
            result["packages"] = [
                {
                    "package": {"name": "old-crate", "version": "0.4.0", "ecosystem": "crates.io"},
                    "vulnerabilities": [note, *others],
                    "groups": [{"ids": ["RUSTSEC-2099-0001"], "max_severity": ""}],
                }
            ]
    return json.dumps(report)


def test_an_unmaintained_crate_is_accepted_with_no_severity(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(audit, "ACCEPTED_NO_FIX", (NOTE,))
    report = audit.osv_report(crate_scan("unmaintained"), 1, TODAY)
    assert report["status"] == "passed_with_accepted"
    (row,) = report["accepted_no_fix"]
    assert (row["issue"], row["max_severity"]) == ("RUSTSEC-2099-0001", None)


@pytest.mark.parametrize("informational", [None, "unsound", "notice"])
def test_a_crate_with_more_than_an_unmaintained_note_blocks(
    informational: str | None, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(audit, "ACCEPTED_NO_FIX", (NOTE,))
    report = audit.osv_report(crate_scan(informational), 1, TODAY)
    assert report["status"] == "failed"
    assert [finding["advisory_id"] for finding in report["findings"]] == ["RUSTSEC-2099-0001"]
    assert reasons(report) == ["no_longer_matches"]


def test_a_vulnerability_in_an_accepted_unmaintained_crate_blocks(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(audit, "ACCEPTED_NO_FIX", (NOTE,))
    hole = record("RUSTSEC-2099-0002", "CVE-2099-0001", package="old-crate")
    report = audit.osv_report(crate_scan("unmaintained", hole), 1, TODAY)
    assert report["status"] == "failed"
    assert [finding["advisory_id"] for finding in report["findings"]] == ["RUSTSEC-2099-0002"]


def test_an_issue_with_no_fix_blocks_after_its_review_date(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(audit, "ACCEPTED_NO_FIX", (UNFIXED,))
    scan = accepted_scan(path=UNFIXED.lockfile)
    assert audit.osv_report(scan, 1, UNFIXED.review_by)["status"] == "passed_with_accepted"
    late = audit.osv_report(scan, 1, UNFIXED.review_by + timedelta(days=1))
    assert late["status"] == "failed"
    assert reasons(late) == ["review_date_passed"]


def test_every_tracked_lockfile_is_audited() -> None:
    locks = {path for path in tracked() if LOCK_NAME.fullmatch(PurePosixPath(path).name)}
    assert locks == set(audit.OSV_LOCKFILES)


@pytest.mark.parametrize(
    "name",
    ["uv.lock", "Cargo.lock", "pnpm-lock.yaml", "go.sum", "requirements-dev.txt", "bun.lock"],
)
def test_the_lock_pattern_sees_each_manager(name: str) -> None:
    assert LOCK_NAME.fullmatch(name)


def workspace_members() -> set[str]:
    """Manifests a tracked uv or Cargo workspace root covers with its own lock."""
    members: set[str] = set()
    for root, table in (
        ("python", tomllib.loads((ROOT / "python/pyproject.toml").read_text())["tool"]["uv"]),
        (".", tomllib.loads((ROOT / "Cargo.toml").read_text())),
        ("harness", tomllib.loads((ROOT / "harness/Cargo.toml").read_text())),
    ):
        for pattern in table["workspace"]["members"]:
            members.update(
                path.parent.relative_to(ROOT).as_posix()
                for path in (ROOT / root).glob(pattern + "/*")
                if path.name in MANIFESTS
            )
    # A `[patch]` replacement resolves into the root Cargo.lock, like a member.
    cargo = tomllib.loads((ROOT / "Cargo.toml").read_text())
    members.update(table["path"] for table in cargo.get("patch", {}).get("crates-io", {}).values())
    return members


def test_every_manifest_has_a_lock() -> None:
    files = set(tracked())
    projects = {
        str(PurePosixPath(path).parent) for path in files if PurePosixPath(path).name in MANIFESTS
    }
    locked = {str(PurePosixPath(path).parent) for path in audit.OSV_LOCKFILES}
    assert projects - locked - workspace_members() == set()


def test_accepted_locks_are_test_only_by_structure() -> None:
    assert ACCEPTED
    for entry in ACCEPTED:
        assert entry.lockfile in audit.OSV_LOCKFILES
        assert audit.OSV_LOCKFILES[entry.lockfile] == entry.ecosystem
        project = PurePosixPath(entry.lockfile).parent
        assert project.is_relative_to("python/lab")
        manifest = tomllib.loads((ROOT / project / "pyproject.toml").read_text())
        assert manifest["project"]["dependencies"] == []
        assert manifest["tool"]["uv"]["package"] is False


def test_an_accepted_entry_is_reviewed_within_three_months() -> None:
    assert ACCEPTED
    for entry in ACCEPTED:
        assert timedelta(0) < entry.review_by - entry.reviewed <= timedelta(days=92)
        assert entry.requires_absent
        assert all(cve.startswith("CVE-") for cve in entry.issues)


def worker_packages() -> set[str]:
    """What an installed worker brings in: its locked dependencies, without groups."""
    lock = tomllib.loads((ROOT / "python/uv.lock").read_text())
    needs = {
        package["name"]: {dependency["name"] for dependency in package.get("dependencies", [])}
        for package in lock["package"]
    }
    found: set[str] = set()
    waiting = ["orrery-worker"]
    while waiting:
        name = waiting.pop()
        if name not in found:
            found.add(name)
            waiting.extend(needs[name])
    return found


def test_an_issue_with_no_fix_is_never_a_vulnerability_orrery_ships() -> None:
    shipped = worker_packages()
    assert "httpx" in shipped
    for entry in NO_FIX:
        assert audit.OSV_LOCKFILES[entry.lockfile] == entry.ecosystem
        notes = {issue for issue in entry.issues if issue.startswith("RUSTSEC-")}
        if entry.ecosystem == "crates.io":
            assert entry.issues == notes
        else:
            assert entry.ecosystem == "PyPI"
            assert not notes
            assert entry.package not in shipped


def test_an_issue_with_no_fix_is_reviewed_sooner_when_it_is_a_vulnerability() -> None:
    for entry in NO_FIX:
        longest = 92 if entry.ecosystem == "crates.io" else 31
        assert timedelta(0) < entry.review_by - entry.reviewed <= timedelta(days=longest)


def test_the_supply_chain_doc_lists_every_issue_with_no_fix() -> None:
    document = " ".join((ROOT / "docs/supply-chain.md").read_text().split())
    section = document.split("### Accepted for lack of a fix", 1)[1].split(" ### ", 1)[0]
    rows = {
        tuple(cell.strip() for cell in row.split("|"))
        for row in re.findall(r"\| (`[^`]+` `[^`]+` \|[^|]+\|[^|]+\|[^|]+) \|", section)
    }
    expected: dict[tuple[str, str], tuple[set[str], set[str], date]] = {}
    for entry in NO_FIX:
        locks, issues, _ = expected.setdefault(
            (entry.package, entry.version), (set(), set(), entry.review_by)
        )
        locks.add(entry.lockfile)
        issues.update(entry.issues)
    assert {row[0]: row[1:] for row in rows} == {
        f"`{package}` `{version}`": (
            ", ".join(f"`{lock}`" for lock in sorted(locks)),
            ", ".join(sorted(issues)),
            review_by.isoformat(),
        )
        for (package, version), (locks, issues, review_by) in expected.items()
    }


def test_the_committed_table_keeps_every_required_absent_package() -> None:
    assert {entry.package: entry.requires_absent for entry in ACCEPTED} == {
        "chromadb": CHROMADB_REQUIRED_ABSENT
    }


def test_the_supply_chain_doc_lists_the_required_absent_packages() -> None:
    document = " ".join((ROOT / "docs/supply-chain.md").read_text().split())
    listed = re.search(r"Required absent: ([^.]+)\.", document)
    assert listed
    assert set(re.findall(r"`([^`]+)`", listed[1])) == CHROMADB_REQUIRED_ABSENT


def test_real_scanner_output_is_accepted_by_alias_and_reports_its_severity(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    for name in (LAB_LOCK, "osv-scanner.toml"):
        destination = tmp_path / name
        destination.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(ROOT / name, destination)
    lockfile = tomllib.loads((tmp_path / LAB_LOCK).read_text())
    package = next(p for p in lockfile["package"] if p["name"] == "requests")
    cache = tmp_path / "db"
    database = cache / "osv-scalibr/PyPI/all.zip"
    database.parent.mkdir(parents=True)
    with zipfile.ZipFile(database, "w") as bundle:
        bundle.writestr(
            "PYSEC-2099-2.json",
            json.dumps(
                {
                    "schema_version": "1.6.0",
                    "id": "PYSEC-2099-2",
                    "aliases": ["CVE-2099-0002"],
                    "modified": "2026-01-01T00:00:00Z",
                    "severity": [
                        {
                            "type": "CVSS_V3",
                            "score": "CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:C/C:H/I:H/A:H",
                        }
                    ],
                    "affected": [
                        {
                            "package": {"name": "requests", "ecosystem": "PyPI"},
                            "ranges": [
                                {
                                    "type": "ECOSYSTEM",
                                    "events": [
                                        {"introduced": "0"},
                                        {"last_affected": package["version"]},
                                    ],
                                }
                            ],
                        }
                    ],
                }
            ),
        )
    entry = replace(
        ENTRY,
        package="requests",
        version=package["version"],
        issues=frozenset({"CVE-2099-0002"}),
    )
    monkeypatch.setattr(audit, "ROOT", tmp_path)
    monkeypatch.setattr(audit, "OSV_ACCEPTED_TEST_ONLY", (entry,))
    monkeypatch.setattr(audit, "OSV_LOCKFILES", {LAB_LOCK: "PyPI"})
    environment = clean_environment()
    environment["OSV_SCANNER_LOCAL_DB_CACHE_DIRECTORY"] = str(cache)

    def execute(command: list[str]) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [*command, "--offline"],
            cwd=tmp_path,
            env=environment,
            capture_output=True,
            text=True,
            timeout=60,
            check=False,
        )

    monkeypatch.setattr(audit, "execute", execute)
    report = audit.osv_scan()
    assert report["status"] == "passed_with_accepted"
    assert report["findings"] == []
    (row,) = report["accepted_test_only"]
    assert row["issue"] == "CVE-2099-0002"
    assert row["advisory_ids"] == ["PYSEC-2099-2"]
    assert float(row["max_severity"]) > 9
