"""Audit runner discovery snapshots against reviewed records; never run a test."""

from __future__ import annotations

import re
import sys
from collections import Counter
from pathlib import Path
from typing import Any

from .existing import PLATFORM_FIELD, RUNNERS
from .model import read_json


def host_target_os() -> str:
    """This machine's name in Rust's `target_os`, which a record's platform uses."""
    return {"darwin": "macos"}.get(sys.platform, sys.platform)


def cargo_ids(path: Path) -> list[str]:
    crate = ""
    target = ""
    found = []
    for line in path.read_text().splitlines():
        if "Running unittests" in line:
            match = re.search(r"deps/(orrery_[a-z]+)-", line)
            if match:
                crate, target = match[1].replace("_", "-"), "lib"
            elif "src/main.rs" in line:
                target = "main"
            else:
                raise ValueError("unrecognized cargo unit-test target")
        elif "Running tests/" in line:
            match = re.search(r"Running tests/(\w+)\.rs", line)
            if not match:
                raise ValueError("unrecognized cargo integration-test target")
            target = match[1]
        elif line.startswith("   Doc-tests"):
            target = "doctest"
        elif line.endswith(": test"):
            if not crate or not target or target == "doctest":
                raise ValueError("test without a supported cargo target")
            found.append(f"rust:{crate}:{target}::{line[:-6]}")
    return found


def verify_discovery(
    records: list[dict[str, Any]],
    paths: dict[str, Path],
    root: Path,
    target_os: str | None = None,
) -> dict[str, int]:
    """Compare multisets, so a duplicate name cannot hide an omitted test.

    A record of another OS is not expected in `target_os`'s lists, so finding
    it there is as much a difference as missing a test of this one.
    """
    target_os = target_os or host_target_os()
    records = [r for r in records if r.get(PLATFORM_FIELD, target_os) == target_os]
    discovered = {"cargo": cargo_ids(paths["cargo"])}
    discovered["pytest"] = [
        "pytest:" + line
        for line in paths["pytest"].read_text().splitlines()
        if re.match(r"(?:worker|e2e|tools|oracle|reality|replay|security)/.*::test_", line)
    ]
    # Node's runner has no list command here: a no-match name pattern produces
    # skipped TAP subtests. Their names must be unique in this inventory.
    discovered["node"] = [
        line.removeprefix("# Subtest: ")
        for line in paths["node"].read_text().splitlines()
        if line.startswith("# Subtest: ")
    ]
    vitest = read_json(paths["vitest"])
    if not isinstance(vitest, list):
        raise ValueError("vitest discovery must be an array")
    discovered["vitest"] = []
    for test in vitest:
        file = Path(test["file"])
        relative = (
            file.resolve().relative_to(root.resolve()) if file.is_absolute() else Path("ui") / file
        )
        discovered["vitest"].append(f"vitest:{relative.as_posix()}::{test['name']}")
    counts = {}
    for runner in RUNNERS:
        expected = Counter(
            r["name"] if runner == "node" else r["id"] for r in records if r["runner"] == runner
        )
        observed = Counter(discovered[runner])
        if runner == "node" and any(n != 1 for n in expected.values()):
            raise ValueError("node discovery requires unique names; use per-file snapshots")
        if expected != observed:
            missing = sorted((expected - observed).elements())
            added = sorted((observed - expected).elements())
            raise ValueError(f"{runner} discovery differs: missing={missing}; unreviewed={added}")
        counts[runner] = sum(observed.values())
    return counts
