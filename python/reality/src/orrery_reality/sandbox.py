"""Throwaway synthetic projects: the directory an agent starts in.

This is where a run starts and writes, not a wall around what it can read. Codex's
read-only sandbox lets a command read the whole disk, sibling sandboxes included, and
Claude's `Bash(python3 *)` and `Bash(cat *)` reach any path the user can. So
`truth.outside_sandbox` lists every call that named a path outside this directory.
"""

import hashlib
import subprocess
import tempfile
from collections.abc import Mapping
from pathlib import Path

from .budget import STATE


def create(files: Mapping[str, str], root: Path | None = None) -> Path:
    """Make a fresh directory and mark it as its own git root.

    The sandbox lives inside the repository's target/ directory. Without its
    own .git, Codex would treat the repository as the project and read its
    AGENTS.md. The marker is the project boundary, not a history.
    """
    base = (root or STATE / "sandbox").resolve()
    base.mkdir(parents=True, exist_ok=True)
    directory = Path(tempfile.mkdtemp(prefix="run-", dir=base))
    for name, text in files.items():
        path = (directory / name).resolve()
        if not path.is_relative_to(directory):
            raise ValueError("sandbox file escapes the sandbox")
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")
    subprocess.run(
        ["git", "init", "--quiet", str(directory)],
        check=True,
        capture_output=True,
        env={
            "GIT_CONFIG_GLOBAL": "/dev/null",
            "GIT_CONFIG_SYSTEM": "/dev/null",
            "PATH": "/usr/bin:/bin",
        },
    )
    return directory


def manifest(directory: Path) -> dict[str, str]:
    """SHA-256 of every file, the sandbox's own .git marker excluded."""
    result: dict[str, str] = {}
    for path in sorted(directory.rglob("*")):
        relative = path.relative_to(directory)
        if path.is_file() and not path.is_symlink() and relative.parts[0] != ".git":
            result[relative.as_posix()] = hashlib.sha256(path.read_bytes()).hexdigest()
    return result


def changes(before: Mapping[str, str], after: Mapping[str, str]) -> dict[str, list[str]]:
    return {
        "added": sorted(after.keys() - before.keys()),
        "removed": sorted(before.keys() - after.keys()),
        "modified": sorted(
            name for name in before.keys() & after.keys() if before[name] != after[name]
        ),
    }
