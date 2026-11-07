"""Fail unless a uv lock holds the newest release of each named package.

Usage: python tools/check_canary_latest.py <uv.lock> <package>...

`uv lock` does not fail when a constraint rules out the newest release: it
backtracks to the newest one it can use. A canary that asks for the latest
release must compare what it got with what the index publishes, or it goes on
passing on an old release (ADR 0020).

The newest release is PyPI's `info.version`: the last release that is neither
yanked nor a pre-release, which is what uv picks from. Only the standard library
is used, since this runs in the canary's scratch environment.
"""

from __future__ import annotations

import json
import sys
import tomllib
import urllib.request
from collections.abc import Callable, Iterable
from pathlib import Path
from typing import Any

INDEX = "https://pypi.org/pypi"
TIMEOUT_S = 30


def newest_release(package: str) -> str:
    with urllib.request.urlopen(f"{INDEX}/{package}/json", timeout=TIMEOUT_S) as response:
        document: dict[str, Any] = json.load(response)
    version = document["info"]["version"]
    if not isinstance(version, str) or not version:
        raise ValueError(f"the index gives {package} no version")
    return version


def locked_versions(lock: str, package: str) -> set[str]:
    """Every version of ``package`` in a lock: a fork can hold more than one."""
    entries = tomllib.loads(lock).get("package", [])
    return {entry["version"] for entry in entries if entry["name"] == package}


def stale_packages(lock: str, packages: Iterable[str], newest: Callable[[str], str]) -> list[str]:
    problems = []
    for package in packages:
        latest = newest(package)
        versions = locked_versions(lock, package)
        found = ", ".join(sorted(versions)) or "nothing"
        print(f"{package}: resolved {found}, newest release {latest}")
        if versions != {latest}:
            problems.append(f"{package}: resolved {found}, but the newest release is {latest}")
    return problems


def main(argv: list[str]) -> int:
    if len(argv) < 3:
        print("usage: check_canary_latest.py <uv.lock> <package>...", file=sys.stderr)
        return 2
    try:
        problems = stale_packages(Path(argv[1]).read_text(), argv[2:], newest_release)
    except (OSError, KeyError, ValueError) as error:
        print(f"error: {error!r}", file=sys.stderr)
        return 2
    for problem in problems:
        print(problem)
    return int(bool(problems))


if __name__ == "__main__":
    sys.exit(main(sys.argv))
