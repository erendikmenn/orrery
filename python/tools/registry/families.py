"""Parameterized families: the rows of one contract table and the tests of each."""

from __future__ import annotations

import re
import tomllib
from pathlib import Path
from typing import Any

from .model import strings


def contract_rows(path: Path, heading: str) -> dict[int, str]:
    """The numbered rows of the first table under `heading`, by number."""
    lines = path.read_text().splitlines()
    if heading not in lines:
        raise ValueError(f"contract has no heading: {heading}")
    rows: dict[int, str] = {}
    for line in lines[lines.index(heading) + 1 :]:
        if line.startswith("#"):
            break
        match = re.match(r"\| (\d+) ([^|]+?) \|", line)
        if match:
            rows[int(match[1])] = match[2]
    if not rows:
        raise ValueError(f"contract table is empty under: {heading}")
    return rows


def validate_family(path: Path, known: set[str], root: Path) -> dict[str, Any]:
    """Check one family against its contract table and the test inventory.

    A contract row without a family row fails, so the table cannot grow past
    its tests. Naming a test claims that it asserts the row's outcome, which is
    a reviewed reading and not a passing run.
    """
    data = tomllib.loads(path.read_text())
    if set(data) != {"schema_version", "family", "contract", "heading", "kill_points", "row"}:
        raise ValueError(f"malformed family: {path.name}")
    if data["schema_version"] != 1:
        raise ValueError(f"family {path.name} requires schema_version=1")
    expected = contract_rows(root / data["contract"], data["heading"])
    rows = {row.get("row"): row for row in data["row"]}
    if len(rows) != len(data["row"]):
        raise ValueError(f"duplicate family row: {path.name}")
    if {number: row.get("name") for number, row in rows.items()} != expected:
        raise ValueError(f"family {path.name} differs from its contract table")
    strings(data["kill_points"], "family kill_points", empty=True)
    named = set(data["kill_points"])
    for number, row in sorted(rows.items()):
        if set(row) != {"row", "name", "tests", "orders"}:
            raise ValueError(f"malformed family row: {number}")
        strings(row["tests"], "family tests", empty=False)
        strings(row["orders"], "family orders", empty=True)
        named |= set(row["tests"]) | set(row["orders"])
    unknown = sorted(named - known)
    if unknown:
        raise ValueError(f"family {path.name} names unknown tests: {unknown}")
    return {
        "family": data["family"],
        "rows": len(rows),
        "rows_with_both_orders": sum(bool(row["orders"]) for row in rows.values()),
        "kill_points": len(data["kill_points"]),
        "tests": len(named),
    }


def validate_families(directory: Path, known: set[str], root: Path) -> list[dict[str, Any]]:
    """Every family under `directory`, by file name."""
    return [validate_family(path, known, root) for path in sorted(directory.glob("*.toml"))]


def markdown(families: list[dict[str, Any]]) -> list[str]:
    lines = ["## Parameterized families", "", "| Family | Rows | Both orders | Kill points |"]
    lines.append("| --- | ---: | ---: | ---: |")
    lines.extend(
        f"| {f['family']} | {f['rows']} | {f['rows_with_both_orders']} | {f['kill_points']} |"
        for f in families
    )
    return lines
