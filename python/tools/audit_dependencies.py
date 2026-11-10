"""Gate lockfile vulnerabilities/Rust bans and report pnpm's additional advisories."""

from __future__ import annotations

import json
import re
import subprocess
import sys
import time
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


@dataclass(frozen=True)
class AcceptedTestOnly:
    """Advisories tolerated in one test lock: the package is affected (ADR 0030).

    Everything here is checked against scanner data on each run, so an entry
    cannot outlive the facts that justified it.
    """

    lockfile: str
    ecosystem: str
    package: str
    version: str
    cves: frozenset[str]
    # Without these packages, the attack the advisories describe cannot run here.
    requires_absent: frozenset[str]
    reviewed: date
    review_by: date


OSV_ACCEPTED_TEST_ONLY: tuple[AcceptedTestOnly, ...] = (
    AcceptedTestOnly(
        lockfile="python/lab/envs/crewai/uv.lock",
        ecosystem="PyPI",
        package="chromadb",
        version="1.5.9",
        cves=frozenset({"CVE-2026-45829", "CVE-2026-45830", "CVE-2026-45831", "CVE-2026-45833"}),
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


def count(value: object) -> int:
    if type(value) is not int or value < 0:
        raise ValueError("invalid audit count")
    return value


def cargo_report(output: str, returncode: int) -> dict[str, Any]:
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
    return {
        "status": "failed" if errors else "passed",
        "checks": checks,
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
) -> AcceptedTestOnly | None:
    """The entry covering this record: the exact package, and only accepted CVEs."""
    for entry in OSV_ACCEPTED_TEST_ONLY:
        if (entry.lockfile, entry.ecosystem, entry.package, entry.version) == (
            path,
            package["ecosystem"],
            package["name"],
            package["version"],
        ):
            cves = record_cves(vulnerability)
            if cves and cves <= entry.cves:
                return entry
    return None


def record_cves(vulnerability: dict[str, Any]) -> set[str]:
    aliases = vulnerability.get("aliases", [])
    if not isinstance(aliases, list):
        raise ValueError("invalid OSV aliases")
    identifiers = {osv_text(vulnerability["id"]), *map(osv_text, aliases)}
    return {identifier for identifier in identifiers if identifier.startswith("CVE-")}


def has_fixed_event(vulnerability: dict[str, Any], package: str) -> bool:
    """Whether a fix is known. A record that does not name the package cannot say no."""
    affected = [
        item
        for item in vulnerability["affected"]
        if normalized(item["package"]["name"]) == normalized(package)
    ]
    if not affected:
        raise ValueError("OSV record does not cover its package")
    return any(
        "fixed" in event
        for item in affected
        for affected_range in item.get("ranges", [])
        for event in affected_range["events"]
    )


def max_severity(groups: list[dict[str, Any]], cve: str, advisories: set[str]) -> str | None:
    """The scanner's highest score for a CVE, kept as the scanner wrote it."""
    scores = [
        osv_text(group["max_severity"])
        for group in groups
        if group.get("max_severity")
        and ({cve, *advisories} & {*group.get("ids", []), *group.get("aliases", [])})
    ]
    return max(scores, key=float, default=None)


def entry_violations(
    entry: AcceptedTestOnly,
    records: list[dict[str, Any]],
    packages: set[str],
    today: date,
) -> list[dict[str, Any]]:
    """Each reason this entry no longer holds, so its records block again."""
    subject = {"path": entry.lockfile, "package": entry.package, "version": entry.version}
    unmatched = entry.cves - {cve for record in records for cve in record["cves"]}
    fixed = {record["advisory_id"] for record in records if record["fixed"]}
    present = {normalized(name) for name in entry.requires_absent} & packages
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
    entry: AcceptedTestOnly, records: list[dict[str, Any]], today: date
) -> list[dict[str, Any]]:
    """One report row per CVE, however many records repeat it."""
    rows = []
    for cve in sorted(entry.cves):
        matching = [record for record in records if cve in record["cves"]]
        advisories = {record["advisory_id"] for record in matching}
        rows.append(
            {
                "path": entry.lockfile,
                "ecosystem": entry.ecosystem,
                "package": entry.package,
                "version": entry.version,
                "cve": cve,
                "advisory_ids": sorted(advisories),
                "max_severity": max_severity(matching[0]["groups"], cve, advisories),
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
    matched: dict[AcceptedTestOnly, list[dict[str, Any]]] = {}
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
                            "cves": record_cves(vulnerability),
                            "fixed": has_fixed_event(vulnerability, package_name),
                            "groups": entry.get("groups", []),
                        }
                    )
                else:
                    findings.append(finding)
    if seen != set(expected):
        raise ValueError("OSV omitted a required lockfile")
    if (returncode == 1) != bool(findings or not_affected or matched):
        raise ValueError("OSV status does not match its findings")
    accepted_test_only = []
    acceptance_violations = []
    for accepted in OSV_ACCEPTED_TEST_ONLY:
        records = matched.get(accepted, [])
        violations = entry_violations(
            accepted, records, lock_packages.get(accepted.lockfile, set()), today
        )
        if violations:
            acceptance_violations.extend(violations)
            findings.extend(record["finding"] for record in records)
        else:
            accepted_test_only.extend(accepted_rows(accepted, records, today))
    status = "passed_with_accepted" if accepted_test_only else "passed"
    return {
        "status": "failed" if findings or acceptance_violations else status,
        "sources": sources,
        "findings": findings,
        "not_affected": not_affected,
        "accepted_test_only": accepted_test_only,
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
        report = cargo_report(result.stderr, result.returncode)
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
