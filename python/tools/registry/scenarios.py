"""Named scenario coverage: a reviewed verdict per IO scenario, not an execution result."""

from __future__ import annotations

import re
from collections import Counter
from pathlib import Path
from typing import Any

from .storage import read_records

VERDICTS = ("exercised", "partly", "not_exercised")
BASES = ("reading", "test")
FIELDS = {"id", "verdict", "basis", "tests", "missing"}
CHAIN = re.compile(r"CH-\d+")


def scenario_ids(rows: list[dict[str, Any]]) -> set[str]:
    """The IO catalog's named scenarios; its four chains are not scenarios."""
    return {
        source["id"].removeprefix("IO:")
        for row in rows
        for source in row["sources"]
        if source["id"].startswith("IO:") and not CHAIN.fullmatch(source["id"][3:])
    }


def read_scenarios(path: Path, rows: list[dict[str, Any]], tests: set[str]) -> list[dict[str, Any]]:
    """Exactly one record per named scenario, each naming only inventoried tests."""
    records = read_records(path)
    ids = {record["id"] for record in records}
    expected = scenario_ids(rows)
    if ids != expected:
        raise ValueError(
            f"named scenarios differ: missing={sorted(expected - ids)}; "
            f"unknown={sorted(ids - expected)}"
        )
    for record in records:
        if set(record) != FIELDS:
            raise ValueError(f"malformed scenario record: {record['id']}")
        if record["verdict"] not in VERDICTS or record["basis"] not in BASES:
            raise ValueError(f"invalid scenario verdict: {record['id']}")
        if unknown := sorted(set(record["tests"]) - tests):
            raise ValueError(f"scenario names unknown tests: {record['id']}: {unknown}")
        if record["basis"] == "test" and not record["tests"]:
            raise ValueError(f"a test-based verdict names its test: {record['id']}")
        if (record["verdict"] == "exercised") == bool(record["missing"]):
            raise ValueError(f"only an incomplete scenario names what is missing: {record['id']}")
    return records


def summary(records: list[dict[str, Any]]) -> dict[str, Any]:
    verdicts = Counter(record["verdict"] for record in records)
    return {
        "total": len(records),
        **{verdict: verdicts[verdict] for verdict in VERDICTS},
        "named_by_tests": sum(bool(record["tests"]) for record in records),
    }


def markdown(report: dict[str, Any]) -> list[str]:
    return [
        "## Named scenarios",
        "",
        f"{report['total']} named scenarios: {report['exercised']} exercised, "
        f"{report['partly']} partly, {report['not_exercised']} not exercised; "
        f"{report['named_by_tests']} name their tests. A reviewed reading of test bodies, "
        "not an execution result.",
        "",
    ]
