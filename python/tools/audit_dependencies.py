"""Gate lockfile vulnerabilities/Rust bans and report pnpm's additional advisories."""

from __future__ import annotations

import json
import re
import subprocess
import sys
import time
from collections.abc import Iterable
from dataclasses import dataclass
from datetime import UTC, date, datetime, timedelta
from typing import Any

from security_tools import ROOT, atomic_write, clean_environment, tool

REPORTS = ROOT / "target" / "security-reports"
OSV_LOCKFILES = {
    "python/uv.lock": "PyPI",
    "python/lab/uv.lock": "PyPI",
    "python/lab/envs/crewai/uv.lock": "PyPI",
    "python/lab/envs/pydantic-ai/uv.lock": "PyPI",
    "python/oracle/live/uv.lock": "PyPI",
    "fuzz/openapi/uv.lock": "PyPI",
    "python/mutation/uv.lock": "PyPI",
    "ui/pnpm-lock.yaml": "npm",
    "js/e2e/pnpm-lock.yaml": "npm",
    "js/lab/pnpm-lock.yaml": "npm",
    "Cargo.lock": "crates.io",
    "harness/Cargo.lock": "crates.io",
    "fuzz/Cargo.lock": "crates.io",
}
# The maintainer's affected range starts at 0.11.0; OSV imports an incorrect
# introduced=0. Keep this exact tuple visible in reports, not an OSV suppression.
# https://github.com/RustCrypto/utils/security/advisories/GHSA-qwgh-2vcv-g2f7
OSV_NOT_AFFECTED = {("crates.io", "block-buffer", "0.10.4", "GHSA-qwgh-2vcv-g2f7")}
REVIEW_WARNING = timedelta(days=30)


@dataclass(frozen=True, kw_only=True)
class Accepted:
    """Advisories tolerated on one locked package: it is affected.

    Everything here is checked against scanner data on each run, so an entry
    cannot outlive the facts that justified it.
    """

    lockfile: str
    ecosystem: str
    package: str
    version: str
    # CVE ids, or the RUSTSEC ids of notes that have no CVE.
    issues: frozenset[str]
    reviewed: date
    review_by: date


@dataclass(frozen=True, kw_only=True)
class AcceptedTestOnly(Accepted):
    """In a test lock, where the described attack has nothing to run on (ADR 0030)."""

    # Without these packages, the attack the advisories describe cannot run here.
    requires_absent: frozenset[str]


@dataclass(frozen=True, kw_only=True)
class AcceptedNoFix(Accepted):
    """For a short time, because no release fixes it (ADR 0046).

    A vulnerability only in packages orrery does not ship; in Rust locks, which
    it does ship, only the note that a crate is unmaintained.
    """

    # Fixes a record names from before the bug came back, so none for this version.
    old_fixes: frozenset[str] = frozenset()


OSV_ACCEPTED_TEST_ONLY: tuple[AcceptedTestOnly, ...] = (
    AcceptedTestOnly(
        lockfile="python/lab/envs/crewai/uv.lock",
        ecosystem="PyPI",
        package="chromadb",
        version="1.5.9",
        issues=frozenset({"CVE-2026-45829", "CVE-2026-45830", "CVE-2026-45831", "CVE-2026-45833"}),
        requires_absent=frozenset(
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
        ),
        reviewed=date(2026, 11, 7),
        review_by=date(2027, 2, 7),
    ),
)
ACCEPTED_NO_FIX: tuple[AcceptedNoFix, ...] = (
    *(
        AcceptedNoFix(
            lockfile=lockfile,
            ecosystem="PyPI",
            package="orjson",
            version="3.13.0",
            issues=frozenset(
                {"CVE-2026-111182", "CVE-2026-111186", "CVE-2026-111189", "CVE-2026-120506"}
            ),
            reviewed=date(2026, 12, 23),
            review_by=date(2027, 1, 23),
            # orjson's commit of 2023-04-09; c369ea44 of 2024-07-02 undid it.
            old_fixes=frozenset({"506b3fa44aee9c6e2eb09255270a7d40a5fd5e45"}),
        )
        for lockfile in (
            "python/uv.lock",
            "python/lab/uv.lock",
            "python/lab/envs/crewai/uv.lock",
            "python/lab/envs/pydantic-ai/uv.lock",
            "python/oracle/live/uv.lock",
        )
    ),
    AcceptedNoFix(
        lockfile="python/lab/uv.lock",
        ecosystem="PyPI",
        package="pillow",
        version="13.0.0",
        issues=frozenset({"CVE-2026-137940"}),
        reviewed=date(2026, 12, 23),
        review_by=date(2027, 1, 23),
    ),
    *(
        AcceptedNoFix(
            lockfile=lockfile,
            ecosystem="crates.io",
            package="chrono",
            version="0.4.46",
            issues=frozenset({"RUSTSEC-2026-0543"}),
            reviewed=date(2026, 12, 23),
            review_by=date(2027, 3, 23),
        )
        for lockfile in ("Cargo.lock", "harness/Cargo.lock", "fuzz/Cargo.lock")
    ),
    *(
        AcceptedNoFix(
            lockfile=lockfile,
            ecosystem="crates.io",
            package="humantime",
            version="2.4.0",
            issues=frozenset({"RUSTSEC-2026-0542"}),
            reviewed=date(2026, 12, 23),
            review_by=date(2027, 3, 23),
        )
        for lockfile in ("Cargo.lock", "fuzz/Cargo.lock")
    ),
)


def count(value: object) -> int:
    if type(value) is not int or value < 0:
        raise ValueError("invalid audit count")
    return value


def accepted_crates(
    records: list[dict[str, Any]], entries: Iterable[AcceptedNoFix], today: date
) -> list[str]:
    """The errors that are an accepted, unexpired note on the exact crate it names."""
    accepted = {
        (f"{entry.package} {entry.version}", issue)
        for entry in entries
        if today <= entry.review_by
        for issue in entry.issues
    }
    found = []
    for record in records:
        fields = record.get("fields", {})
        if fields.get("severity") != "error" or fields.get("code") != "unmaintained":
            continue
        # cargo-deny names the crate as "name version source".
        crates = {" ".join(label["span"].split(" ")[:2]) for label in fields["labels"]}
        issue = fields["advisory"]["id"]
        if len(crates) == 1 and (crates.pop(), issue) in accepted:
            found.append(issue)
    return sorted(found)


def cargo_report(
    output: str,
    returncode: int,
    entries: Iterable[AcceptedNoFix] = (),
    today: date | None = None,
) -> dict[str, Any]:
    """Keep counts and advisory IDs, never raw diagnostics or source snippets."""
    records = [json.loads(line) for line in output.splitlines() if line.strip()]
    if not all(isinstance(record, dict) for record in records):
        raise ValueError("cargo-deny did not return a complete audit")
    summaries = [record["fields"] for record in records if record.get("type") == "summary"]
    if len(summaries) != 1 or returncode not in (0, 1):
        raise ValueError("cargo-deny did not return a complete audit")
    summary = summaries[0]
    checks = {
        name: {level: count(summary[name][level]) for level in ("errors", "warnings")}
        for name in ("advisories", "bans")
    }
    errors = sum(check["errors"] for check in checks.values())
    if (returncode == 0) != (errors == 0):
        raise ValueError("cargo-deny status does not match its audit")
    accepted = accepted_crates(records, entries, today or datetime.now(UTC).date())
    if len(accepted) > checks["advisories"]["errors"]:
        raise ValueError("cargo-deny findings do not match its counts")
    status = "passed_with_accepted" if accepted else "passed"
    return {
        "status": "failed" if errors > len(accepted) else status,
        "checks": checks,
        "accepted_no_fix": accepted,
        "advisory_ids": sorted(set(re.findall(r"RUSTSEC-\d{4}-\d{4}", output))),
    }


def pnpm_report(output: str, returncode: int) -> dict[str, Any]:
    report = json.loads(output)
    if returncode not in (0, 1) or "error" in report:
        raise ValueError("pnpm audit failed to query its registry")
    counts = {
        severity: count(report["metadata"]["vulnerabilities"][severity])
        for severity in ("info", "low", "moderate", "high", "critical")
    }
    advisories = report["advisories"]
    if not isinstance(advisories, dict) or (returncode == 0) != (sum(counts.values()) == 0):
        raise ValueError("pnpm audit status does not match its report")
    if bool(advisories) != bool(sum(counts.values())):
        raise ValueError("pnpm audit findings do not match its counts")
    findings = []
    for advisory in advisories.values():
        name = advisory["module_name"]
        if not isinstance(name, str) or not re.fullmatch(r"[@a-zA-Z0-9._/-]+", name):
            raise ValueError("invalid advisory package name")
        severity = advisory["severity"]
        if severity not in counts:
            raise ValueError("invalid advisory severity")
        findings.append(
            {
                "package": name,
                "severity": severity,
                "advisory_ids": sorted(
                    set(re.findall(r"GHSA-[23456789cfghjmpqrvwx-]{14}", json.dumps(advisory)))
                ),
            }
        )
    return {"status": "report-only", "vulnerabilities": counts, "findings": findings}


def osv_text(value: object) -> str:
    """Identifiers only; never echo free-form upstream diagnostic text."""
    if not isinstance(value, str) or not re.fullmatch(r"[A-Za-z0-9_@./+!-]{1,200}", value):
        raise ValueError("invalid OSV identifier")
    return value


def normalized(name: str) -> str:
    """The PEP 503 form, which is how a lock names a Python package."""
    return re.sub(r"[-_.]+", "-", name).lower()


def accepted_entry(
    path: str, package: dict[str, str], vulnerability: dict[str, Any]
) -> Accepted | None:
    """The entry covering this record: the exact package, and only accepted issues."""
    for entry in (*OSV_ACCEPTED_TEST_ONLY, *ACCEPTED_NO_FIX):
        if (entry.lockfile, entry.ecosystem, entry.package, entry.version) == (
            path,
            package["ecosystem"],
            package["name"],
            package["version"],
        ):
            if entry.ecosystem == "crates.io" and not only_unmaintained(vulnerability):
                return None
            issues = record_issues(vulnerability)
            if issues and issues <= entry.issues:
                return entry
    return None


def only_unmaintained(vulnerability: dict[str, Any]) -> bool:
    """Whether RustSec only says that nobody maintains the crate."""
    affected = vulnerability["affected"]
    return bool(affected) and all(
        (item.get("database_specific") or {}).get("informational") == "unmaintained"
        for item in affected
    )


def record_issues(vulnerability: dict[str, Any]) -> set[str]:
    aliases = vulnerability.get("aliases", [])
    if not isinstance(aliases, list):
        raise ValueError("invalid OSV aliases")
    identifiers = {osv_text(vulnerability["id"]), *map(osv_text, aliases)}
    return {identifier for identifier in identifiers if identifier.startswith(("CVE-", "RUSTSEC-"))}


def has_fixed_event(
    vulnerability: dict[str, Any], package: str, old_fixes: frozenset[str] = frozenset()
) -> bool:
    """Whether a fix is known. A record that does not name the package cannot say no."""
    affected = [
        item
        for item in vulnerability["affected"]
        if normalized(item["package"]["name"]) == normalized(package)
    ]
    if not affected:
        raise ValueError("OSV record does not cover its package")
    return any(
        "fixed" in event and event["fixed"] not in old_fixes
        for item in affected
        for affected_range in item.get("ranges", [])
        for event in affected_range["events"]
    )


def max_severity(groups: list[dict[str, Any]], issue: str, advisories: set[str]) -> str | None:
    """The scanner's highest score for an issue, kept as the scanner wrote it."""
    scores = [
        osv_text(group["max_severity"])
        for group in groups
        if group.get("max_severity")
        and ({issue, *advisories} & {*group.get("ids", []), *group.get("aliases", [])})
    ]
    return max(scores, key=float, default=None)


def entry_violations(
    entry: Accepted,
    records: list[dict[str, Any]],
    packages: set[str],
    today: date,
) -> list[dict[str, Any]]:
    """Each reason this entry no longer holds, so its records block again."""
    subject = {"path": entry.lockfile, "package": entry.package, "version": entry.version}
    unmatched = entry.issues - {issue for record in records for issue in record["issues"]}
    fixed = {record["advisory_id"] for record in records if record["fixed"]}
    absent = entry.requires_absent if isinstance(entry, AcceptedTestOnly) else frozenset()
    present = {normalized(name) for name in absent} & packages
    violations = []
    if unmatched:
        violations.append({**subject, "reason": "no_longer_matches", "ids": sorted(unmatched)})
    if fixed:
        violations.append({**subject, "reason": "fixed_event", "ids": sorted(fixed)})
    if present:
        violations.append({**subject, "reason": "required_absent_present", "ids": sorted(present)})
    if today > entry.review_by:
        violations.append(
            {**subject, "reason": "review_date_passed", "ids": [entry.review_by.isoformat()]}
        )
    return violations


def accepted_rows(
    entry: Accepted, records: list[dict[str, Any]], today: date
) -> list[dict[str, Any]]:
    """One report row per issue, however many records repeat it."""
    rows = []
    for issue in sorted(entry.issues):
        matching = [record for record in records if issue in record["issues"]]
        advisories = {record["advisory_id"] for record in matching}
        rows.append(
            {
                "path": entry.lockfile,
                "ecosystem": entry.ecosystem,
                "package": entry.package,
                "version": entry.version,
                "issue": issue,
                "advisory_ids": sorted(advisories),
                "max_severity": max_severity(matching[0]["groups"], issue, advisories),
                "review_by": entry.review_by.isoformat(),
                "review_due_soon": today >= entry.review_by - REVIEW_WARNING,
            }
        )
    return rows


def osv_report(output: str, returncode: int, today: date | None = None) -> dict[str, Any]:
    today = today or datetime.now(UTC).date()
    report = json.loads(output)
    if not isinstance(report, dict) or "error" in report or returncode not in (0, 1):
        raise ValueError("OSV scan failed")
    results = report["results"]
    if not isinstance(results, list):
        raise ValueError("invalid OSV results")
    expected = {str((ROOT / name).resolve()): name for name in OSV_LOCKFILES}
    seen = set()
    sources = []
    findings = []
    not_affected = []
    matched: dict[Accepted, list[dict[str, Any]]] = {}
    lock_packages: dict[str, set[str]] = {}
    for result in results:
        source = result["source"]
        path = source["path"]
        if source["type"] != "lockfile" or path not in expected or path in seen:
            raise ValueError("unexpected or duplicate OSV source")
        seen.add(path)
        name = expected[path]
        packages = result["packages"]
        if not isinstance(packages, list) or not packages:
            raise ValueError("OSV source has no packages")
        sources.append({"path": name, "packages": len(packages)})
        names = lock_packages.setdefault(name, set())
        for entry in packages:
            package = entry["package"]
            ecosystem = osv_text(package["ecosystem"])
            package_name = osv_text(package["name"])
            version = osv_text(package["version"])
            names.add(normalized(package_name))
            if ecosystem != OSV_LOCKFILES[name]:
                raise ValueError("unexpected OSV ecosystem")
            vulnerabilities = entry.get("vulnerabilities", [])
            if not isinstance(vulnerabilities, list):
                raise ValueError("invalid OSV vulnerabilities")
            for vulnerability in vulnerabilities:
                advisory_id = osv_text(vulnerability["id"])
                finding = {
                    "path": name,
                    "ecosystem": ecosystem,
                    "package": package_name,
                    "version": version,
                    "advisory_id": advisory_id,
                }
                accepted = accepted_entry(name, package, vulnerability)
                if (ecosystem, package_name, version, advisory_id) in OSV_NOT_AFFECTED:
                    not_affected.append(finding)
                elif accepted is not None:
                    matched.setdefault(accepted, []).append(
                        {
                            "finding": finding,
                            "advisory_id": advisory_id,
                            "issues": record_issues(vulnerability),
                            "fixed": has_fixed_event(
                                vulnerability,
                                package_name,
                                accepted.old_fixes
                                if isinstance(accepted, AcceptedNoFix)
                                else frozenset(),
                            ),
                            "groups": entry.get("groups", []),
                        }
                    )
                else:
                    findings.append(finding)
    if seen != set(expected):
        raise ValueError("OSV omitted a required lockfile")
    if (returncode == 1) != bool(findings or not_affected or matched):
        raise ValueError("OSV status does not match its findings")
    accepted_test_only: list[dict[str, Any]] = []
    accepted_no_fix: list[dict[str, Any]] = []
    acceptance_violations = []
    for accepted in (*OSV_ACCEPTED_TEST_ONLY, *ACCEPTED_NO_FIX):
        records = matched.get(accepted, [])
        violations = entry_violations(
            accepted, records, lock_packages.get(accepted.lockfile, set()), today
        )
        if violations:
            acceptance_violations.extend(violations)
            findings.extend(record["finding"] for record in records)
        else:
            rows = accepted_no_fix if isinstance(accepted, AcceptedNoFix) else accepted_test_only
            rows.extend(accepted_rows(accepted, records, today))
    status = "passed_with_accepted" if accepted_test_only or accepted_no_fix else "passed"
    return {
        "status": "failed" if findings or acceptance_violations else status,
        "sources": sources,
        "findings": findings,
        "not_affected": not_affected,
        "accepted_test_only": accepted_test_only,
        "accepted_no_fix": accepted_no_fix,
        "acceptance_violations": acceptance_violations,
    }


def osv_scan() -> dict[str, Any]:
    command = [
        str(tool("osv-scanner")),
        "scan",
        "source",
        "--format=json",
        "--all-packages",
        "--all-vulns",
        "--no-resolve",
        "--no-call-analysis=go",
        "--no-call-analysis=rust",
        "--config=" + str(ROOT / "osv-scanner.toml"),
    ]
    for name in OSV_LOCKFILES:
        lockfile = ROOT / name
        if not lockfile.is_file() or lockfile.is_symlink():
            raise ValueError("OSV requires regular lockfiles")
        command.extend(["--lockfile", str(lockfile)])
    result = execute(command)
    return osv_report(result.stdout, result.returncode)


def execute(command: list[str]) -> subprocess.CompletedProcess[str]:
    # Query errors may include credentials from local client configuration. Never
    # echo raw stderr/stdout; validate and reduce the machine report first.
    return subprocess.run(
        command,
        cwd=ROOT,
        env=clean_environment(),
        capture_output=True,
        text=True,
        timeout=240,
        check=False,
    )


def save(name: str, report: dict[str, Any]) -> None:
    atomic_write(REPORTS / f"{name}.json", (json.dumps(report, indent=2) + "\n").encode(), 0o600)
    print(f"audit {name}: {json.dumps(report, sort_keys=True)}", flush=True)


def audit() -> int:
    REPORTS.mkdir(parents=True, exist_ok=True)
    failed = False
    cargo_deny = tool("cargo-deny")
    for name, manifest in (
        ("rust", "Cargo.toml"),
        ("rust-harness", "harness/Cargo.toml"),
        ("rust-fuzz", "fuzz/Cargo.toml"),
    ):
        result = execute(
            [
                str(cargo_deny),
                "--manifest-path",
                str(ROOT / manifest),
                "--config",
                str(ROOT / "deny.toml"),
                "--locked",
                "--all-features",
                "--format",
                "json",
                "check",
                "advisories",
                "bans",
                "--hide-inclusion-graph",
                "--deny",
                "index-failure",
                "--deny",
                "index-cache-load-failure",
            ]
        )
        lockfile = manifest.replace("Cargo.toml", "Cargo.lock")
        entries = [entry for entry in ACCEPTED_NO_FIX if entry.lockfile == lockfile]
        report = cargo_report(result.stderr, result.returncode, entries)
        save(name, report)
        failed |= report["status"] == "failed"
    for name, directory in (("ui", "ui"), ("js-e2e", "js/e2e"), ("js-lab", "js/lab")):
        result = execute(["pnpm", "--dir", str(ROOT / directory), "audit", "--json"])
        save(name, pnpm_report(result.stdout, result.returncode))
    report = osv_scan()
    save("osv", report)
    failed |= report["status"] == "failed"
    return int(failed)


def main() -> int:
    started = time.monotonic()
    try:
        # Remove prior reports so an interrupted/failed run cannot look current.
        for name in (
            "rust",
            "rust-harness",
            "rust-fuzz",
            "ui",
            "js-e2e",
            "js-lab",
            "python",
            "osv",
        ):
            (REPORTS / f"{name}.json").unlink(missing_ok=True)
        return audit()
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError):
        print("dependency audit: incomplete or invalid scan; gate failed", file=sys.stderr)
        return 1
    finally:
        print(f"dependency audit: {time.monotonic() - started:.2f}s", flush=True)


if __name__ == "__main__":
    sys.exit(main())
