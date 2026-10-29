"""Reject the forbidden provider dependency in every source dependency declaration."""

from __future__ import annotations

import os
import re
import subprocess
import sys
from pathlib import Path

from security_tools import ROOT, clean_environment

FORBIDDEN = re.compile(rb"litellm", re.IGNORECASE)
MANIFESTS = {
    "cargo.toml",
    "pyproject.toml",
    "package.json",
    "pipfile",
    "setup.py",
    "setup.cfg",
    "environment.yml",
    "environment.yaml",
}


def is_dependency_file(path: Path) -> bool:
    name = path.name.lower()
    return (
        name in MANIFESTS
        or name.endswith((".lock", ".lockb", "-lock.yaml", "-lock.yml", "-lock.json"))
        or (name.startswith(("requirements", "constraints")) and path.suffix in (".txt", ".in"))
        or ("requirements" in path.parts and path.suffix in (".txt", ".in"))
        or name == "npm-shrinkwrap.json"
    )


def violations(path: Path) -> list[int]:
    if path.is_symlink():
        raise ValueError("dependency declarations must not be symlinks")
    return [
        number
        for number, line in enumerate(path.read_bytes().splitlines(), start=1)
        if not line.lstrip().startswith(b"#") and FORBIDDEN.search(line)
    ]


def check(repo: Path) -> int:
    result = subprocess.run(
        ["git", "-C", str(repo), "ls-files", "--cached", "--others", "--exclude-standard", "-z"],
        check=True,
        capture_output=True,
        env=clean_environment(),
    )
    checked = 0
    failures = 0
    for raw in sorted(set(result.stdout.split(b"\0")) - {b""}):
        relative = Path(os.fsdecode(raw))
        if not is_dependency_file(relative):
            continue
        path = repo / relative
        if not path.exists() and not path.is_symlink():
            continue
        checked += 1
        for line in violations(path):
            print(f"{relative}:{line}: forbidden dependency litellm")
            failures += 1
    if checked == 0:
        raise ValueError("no source dependency files found")
    print(f"dependencies: {checked} source manifests/lockfiles checked, {failures} violation(s)")
    return int(bool(failures))


def main() -> int:
    try:
        return check(ROOT)
    except (OSError, ValueError, subprocess.SubprocessError):
        print("dependencies: cannot inspect all source dependency declarations", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
