"""Scan source files and complete reachable Git history without printing matches."""

from __future__ import annotations

import hashlib
import json
import os
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any

from security_tools import ROOT, clean_environment, tool


def git(repo: Path, *arguments: str) -> bytes:
    return subprocess.run(
        ["git", "-C", str(repo), *arguments],
        check=True,
        capture_output=True,
        env=clean_environment(),
    ).stdout


def scan(executable: Path, repo: Path, mode: str, source: Path) -> list[dict[str, Any]]:
    command = [
        str(executable),
        mode,
        str(source),
        "--config",
        str(ROOT / ".gitleaks.toml"),
        "--redact=100",
        "--no-banner",
        "--log-level=error",
        "--report-format=json",
        "--report-path=-",
        "--gitleaks-ignore-path",
        os.devnull,
        "--ignore-gitleaks-allow",
        "--timeout=180",
    ]
    if mode == "git":
        command.append("--log-opts=--all --full-history")
    result = subprocess.run(
        command, cwd=repo, capture_output=True, env=clean_environment(), timeout=200, check=False
    )
    if result.returncode not in (0, 1):
        raise ValueError("gitleaks failed to complete")
    findings: list[dict[str, Any]] = json.loads(result.stdout or b"[]")
    if result.returncode == 1 and not findings:
        raise ValueError("gitleaks failed without a finding report")
    return findings


def working_tree(repo: Path, executable: Path) -> list[dict[str, Any]]:
    target = repo / "target"
    target.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="secret-scan-", dir=target) as temporary:
        snapshot = Path(temporary)
        paths = git(repo, "ls-files", "--cached", "--others", "--exclude-standard", "-z")
        for raw in set(paths.split(b"\0")) - {b""}:
            relative = Path(os.fsdecode(raw))
            original = repo / relative
            if relative.is_absolute() or ".." in relative.parts:
                raise ValueError("unsafe source path")
            if original.is_symlink() or not original.exists():
                continue
            if not original.is_file():
                raise ValueError("unexpected non-file source entry")
            destination = snapshot / relative
            destination.parent.mkdir(parents=True, exist_ok=True)
            os.link(original, destination)
        findings = scan(executable, repo, "dir", snapshot)
        for finding in findings:
            path = Path(finding["File"])
            if path.is_relative_to(snapshot):
                finding["File"] = str(path.relative_to(snapshot))
        return findings


def check(repo: Path) -> int:
    if git(repo, "rev-parse", "--is-shallow-repository").strip() != b"false":
        raise ValueError("secret scan requires full history (checkout fetch-depth: 0)")
    executable = tool("gitleaks")
    findings = working_tree(repo, executable) + scan(executable, repo, "git", repo)
    for finding in findings:
        fingerprint = str(finding.get("Fingerprint", "")).encode()
        print(
            json.dumps(
                {
                    "file": finding["File"],
                    "line": finding["StartLine"],
                    "column": finding["StartColumn"],
                    "finding_sha256": hashlib.sha256(fingerprint).hexdigest(),
                }
            )
        )
    print(f"secrets: {len(findings)} finding(s), source tree and all reachable Git history scanned")
    return int(bool(findings))


def main() -> int:
    started = time.monotonic()
    try:
        return check(ROOT)
    except (OSError, ValueError, subprocess.SubprocessError):
        print(
            "secrets: scan failed; require complete history and a verified scanner", file=sys.stderr
        )
        return 2
    finally:
        print(f"secrets: {time.monotonic() - started:.2f}s", flush=True)


if __name__ == "__main__":
    sys.exit(main())
