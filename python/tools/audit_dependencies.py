"""Gate lockfile vulnerabilities/Rust bans and report pnpm's additional advisories."""

from __future__ import annotations

import json
import re
import subprocess
import sys
import time
from typing import Any

from security_tools import ROOT, atomic_write, clean_environment, tool

REPORTS = ROOT / "target" / "security-reports"
OSV_LOCKFILES = {
    "python/uv.lock": "PyPI",
    "ui/pnpm-lock.yaml": "npm",
    "js/e2e/pnpm-lock.yaml": "npm",
    "Cargo.lock": "crates.io",
    "harness/Cargo.lock": "crates.io",
    "fuzz/Cargo.lock": "crates.io",
}
# The maintainer's affected range starts at 0.11.0; OSV imports an incorrect
# introduced=0. Keep this exact tuple visible in reports, not an OSV suppression.
# https://github.com/RustCrypto/utils/security/advisories/GHSA-qwgh-2vcv-g2f7
OSV_NOT_AFFECTED = {("crates.io", "block-buffer", "0.10.4", "GHSA-qwgh-2vcv-g2f7")}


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


def osv_report(output: str, returncode: int) -> dict[str, Any]:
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
        for entry in packages:
            package = entry["package"]
            ecosystem = osv_text(package["ecosystem"])
            package_name = osv_text(package["name"])
            version = osv_text(package["version"])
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
                if (ecosystem, package_name, version, advisory_id) in OSV_NOT_AFFECTED:
                    not_affected.append(finding)
                else:
                    findings.append(finding)
    if seen != set(expected):
        raise ValueError("OSV omitted a required lockfile")
    if (returncode == 1) != bool(findings or not_affected):
        raise ValueError("OSV status does not match its findings")
    return {
        "status": "failed" if findings else "passed",
        "sources": sources,
        "findings": findings,
        "not_affected": not_affected,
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
    for name, directory in (("ui", "ui"), ("js-e2e", "js/e2e")):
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
        for name in ("rust", "rust-harness", "rust-fuzz", "ui", "js-e2e", "python", "osv"):
            (REPORTS / f"{name}.json").unlink(missing_ok=True)
        return audit()
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError):
        print("dependency audit: incomplete or invalid scan; gate failed", file=sys.stderr)
        return 1
    finally:
        print(f"dependency audit: {time.monotonic() - started:.2f}s", flush=True)


if __name__ == "__main__":
    sys.exit(main())
