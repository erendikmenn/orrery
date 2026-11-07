"""Reject forbidden dependencies by name in every dependency and deployment declaration."""

from __future__ import annotations

import os
import re
import subprocess
import sys
from pathlib import Path

from security_tools import ROOT, clean_environment

# Each name is refused whatever its package metadata says.
FORBIDDEN = {
    "litellm": re.compile(rb"litellm", re.IGNORECASE),
    "pypdfium2": re.compile(rb"pypdfium2", re.IGNORECASE),
}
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


def is_deployment_file(path: Path) -> bool:
    """Container images and the Compose or Kubernetes files that name them."""
    name = path.name.lower()
    return (
        name == "dockerfile"
        or name.startswith("dockerfile.")
        or name.endswith((".dockerfile", ".containerfile"))
        or name == "containerfile"
        or (name.startswith(("docker-compose", "compose")) and path.suffix in (".yml", ".yaml"))
        or ("deploy" in path.parts and path.suffix in (".yml", ".yaml"))
    )


def is_dependency_file(path: Path) -> bool:
    name = path.name.lower()
    return (
        name in MANIFESTS
        or is_deployment_file(path)
        or name.endswith((".lock", ".lockb", "-lock.yaml", "-lock.yml", "-lock.json"))
        or (name.startswith(("requirements", "constraints")) and path.suffix in (".txt", ".in"))
        or ("requirements" in path.parts and path.suffix in (".txt", ".in"))
        or name == "npm-shrinkwrap.json"
    )


def violations(path: Path) -> list[tuple[int, str]]:
    """Each non-comment line naming a forbidden dependency, with the name it matched."""
    if path.is_symlink():
        raise ValueError("dependency declarations must not be symlinks")
    return [
        (number, name)
        for number, line in enumerate(path.read_bytes().splitlines(), start=1)
        if not line.lstrip().startswith(b"#")
        for name, pattern in FORBIDDEN.items()
        if pattern.search(line)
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
        for line, name in violations(path):
            print(f"{relative}:{line}: forbidden dependency {name}")
            failures += 1
    if checked == 0:
        raise ValueError("no source dependency files found")
    print(
        f"dependencies: {checked} manifests/lockfiles/deployments checked, {failures} violation(s)"
    )
    return int(bool(failures))


def main() -> int:
    try:
        return check(ROOT)
    except (OSError, ValueError, subprocess.SubprocessError):
        print("dependencies: cannot inspect all source dependency declarations", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
