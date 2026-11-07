"""Reviewed assertion presence, separate from passing campaign acceptance evidence."""

from __future__ import annotations

import hashlib
import re
from collections import Counter, defaultdict
from pathlib import Path
from typing import Any

from .model import LAYERS, read_json, strings
from .storage import read_records
from .time_sources import source_path

RUNNERS = ("cargo", "pytest", "node", "vitest")
TEST_FIELDS = {
    "id",
    "runner",
    "name",
    "file",
    "function",
    "line",
    "end_line",
    "source_sha256",
    "layer",
    "assertions",
    "assertion_lines",
    "helpers",
    "review",
}
# A test compiled for one OS only: discovery lists it there and nowhere else.
PLATFORM_FIELD = "target_os"


def rust_target_os(lines: list[str], function: str) -> str | None:
    """The `target_os` a Rust test's own attributes compile it for, if any."""
    definition = re.compile(rf"\bfn\s+{re.escape(function)}\s*(?:\(|<)")
    index = next(i for i, line in enumerate(lines) if definition.search(line)) - 1
    while index >= 0 and lines[index].lstrip().startswith("#["):
        match = re.search(r'cfg\(target_os = "(\w+)"\)', lines[index])
        if match:
            return match[1]
        index -= 1
    return None


def test_source_files(root: Path) -> set[str]:
    """Conservative first-party test-file inventory; runner audit checks exact cases."""
    paths = {
        path
        for path in (root / "crates").rglob("*.rs")
        if re.search(r"#\[(?:(?:tokio|test_case)::)?test(?:\]|\()", path.read_text())
    }
    python = root / "python"
    paths.update(
        path
        for path in (*python.glob("*/tests/**/test_*.py"), *python.glob("security/test_*.py"))
        if re.search(r"(?:async )?def test_", path.read_text())
    )
    paths.update((root / "js/e2e/tests").glob("*.test.mjs"))
    for pattern in ("*.test.ts", "*.test.tsx", "*.spec.ts", "*.spec.tsx"):
        paths.update((root / "ui/src").rglob(pattern))
    return {path.relative_to(root).as_posix() for path in paths}


def test_identity(record: dict[str, Any]) -> str:
    """Bind the runner name to the reviewed source, not just a mutable free-text ID."""
    runner, file, name, function = (record[k] for k in ("runner", "file", "name", "function"))
    if runner == "cargo":
        parts = Path(file).parts
        if len(parts) < 4 or parts[0] != "crates" or name.rsplit("::", 1)[-1] != function:
            raise ValueError("cargo test name differs from its source")
        target = (
            Path(file).stem
            if parts[2] == "tests"
            else "main"
            if Path(file).name == "main.rs"
            else "lib"
        )
        return f"rust:{parts[1]}:{target}::{name}"
    if runner == "pytest":
        path, case = name.split("::", 1)
        if file != f"python/{path}" or case.split("[", 1)[0] != function:
            raise ValueError("pytest test name differs from its source")
        return f"pytest:{name}"
    if (runner == "node" and name != function) or (
        runner == "vitest" and not name.endswith(function)
    ):
        raise ValueError("JavaScript test name differs from its source")
    return f"{runner}:{file}::{name}"


def read_existing(directory: Path, criteria: set[str], root: Path) -> list[dict[str, Any]]:
    """Fail on broken links or source drift, without importing/executing test modules."""
    meta = read_json(directory / "meta.json")
    if (
        not isinstance(meta, dict)
        or set(meta) != {"schema_version", "reviewed_revision", "status", "runners"}
        or meta["schema_version"] != 1
    ):
        raise ValueError("invalid existing-test metadata")
    if meta["status"] != "discovered-not-executed":
        raise ValueError("discovery must not claim execution results")
    if not isinstance(meta["reviewed_revision"], str) or not re.fullmatch(
        r"[0-9a-f]{7,40}", meta["reviewed_revision"]
    ):
        raise ValueError("existing tests need a reviewed revision")
    if not isinstance(meta["runners"], dict) or set(meta["runners"]) != set(RUNNERS):
        raise ValueError("existing tests need every runner")
    seen: set[str] = set()
    records = []
    sources: dict[str, tuple[str, list[str]]] = {}
    for runner in RUNNERS:
        batch = read_records(directory / f"{runner}.jsonl")
        info = meta["runners"][runner]
        if not isinstance(info, dict) or set(info) != {"count", "command"}:
            raise ValueError("invalid discovery metadata")
        if type(info["count"]) is not int or info["count"] != len(batch):
            raise ValueError(f"discovery count differs for {runner}")
        if not isinstance(info["command"], str) or not info["command"].strip():
            raise ValueError("missing discovery command")
        for record in batch:
            if set(record) - {PLATFORM_FIELD} != TEST_FIELDS or record["runner"] != runner:
                raise ValueError("malformed or misfiled existing test")
            for field in ("id", "name", "file", "function", "review"):
                if not isinstance(record[field], str) or not record[field].strip():
                    raise ValueError(f"existing test needs {field}")
            if record["id"] != test_identity(record):
                raise ValueError("existing test ID differs from its runner identity")
            if record["id"] in seen:
                raise ValueError("duplicate existing test")
            seen.add(record["id"])
            if record["layer"] not in LAYERS:
                raise ValueError("unknown existing test layer")
            file = record["file"]
            if file not in sources:
                path = source_path(root, file)
                raw = path.read_bytes()
                sources[file] = (hashlib.sha256(raw).hexdigest(), raw.decode().splitlines())
            digest, lines = sources[file]
            if record["source_sha256"] != digest:
                raise ValueError(f"stale existing-test source: {file}; review and rediscover")
            start, end = record["line"], record["end_line"]
            if (
                type(start) is not int
                or type(end) is not int
                or not 1 <= start <= end <= len(lines)
            ):
                raise ValueError("invalid existing test source range")
            body = "\n".join(lines[start - 1 : end])
            if runner in {"cargo", "pytest"}:
                anchored = bool(
                    re.search(rf"\b(?:fn|def)\s+{re.escape(record['function'])}\s*(?:\(|<)", body)
                )
            else:
                anchored = record["function"] in body
            if not anchored:
                raise ValueError(f"existing test function not at its anchor: {record['id']}")
            compiled_for = rust_target_os(lines, record["function"]) if runner == "cargo" else None
            if record.get(PLATFORM_FIELD) != compiled_for:
                raise ValueError(f"target_os differs from the test's cfg: {record['id']}")
            numbers = record["assertion_lines"]
            if (
                not isinstance(numbers, list)
                or any(type(n) is not int or not start <= n <= end for n in numbers)
                or numbers != sorted(set(numbers))
            ):
                raise ValueError("invalid assertion lines")
            strings(record["helpers"], "existing-test helpers", empty=True)
            for helper in record["helpers"]:
                if not re.search(rf"\b(?:fn|def)\s+{re.escape(helper)}\s*\(", "\n".join(lines)):
                    raise ValueError(f"unknown assertion helper: {helper}")
                if not re.search(rf"\b{re.escape(helper)}\s*\(", body) and not any(
                    re.search(rf"\b{re.escape(other)}\s*\(", body) for other in record["helpers"]
                ):
                    raise ValueError("assertion helper is not used")
            assertions = record["assertions"]
            if not isinstance(assertions, list):
                raise ValueError("existing test assertions must be a list")
            links: set[tuple[str, str]] = set()
            for assertion in assertions:
                if not isinstance(assertion, dict) or set(assertion) != {
                    "criterion_id",
                    "polarity",
                    "scope",
                    "confidence",
                    "note",
                }:
                    raise ValueError("malformed existing test assertion")
                if assertion["criterion_id"] not in criteria:
                    raise ValueError("unknown existing test criterion")
                if assertion["polarity"] not in {"positive", "negative"}:
                    raise ValueError("invalid existing test polarity")
                if assertion["scope"] != "clause" or assertion["confidence"] != "inferred":
                    raise ValueError("existing-test links must declare inferred clause scope")
                if not isinstance(assertion["note"], str) or not assertion["note"].strip():
                    raise ValueError("inferred coverage needs a confidence note")
                link = (assertion["criterion_id"], assertion["polarity"])
                if link in links:
                    raise ValueError("duplicate existing test assertion")
                links.add(link)
            records.append(record)
    recorded_files = {r["file"] for r in records}
    current_files = test_source_files(root)
    if current_files != recorded_files:
        raise ValueError(
            "test source file inventory differs: "
            f"unreviewed={sorted(current_files - recorded_files)}; "
            f"missing={sorted(recorded_files - current_files)}"
        )
    return sorted(records, key=lambda r: r["id"])


def coverage(criteria: list[dict[str, Any]], records: list[dict[str, Any]]) -> dict[str, Any]:
    """Count presence once per criterion and polarity, never once per parameter case."""
    links: dict[str, list[dict[str, Any]]] = defaultdict(list)
    for record in records:
        for assertion in record["assertions"]:
            links[assertion["criterion_id"]].append(
                {"test_id": record["id"], "layer": record["layer"], **assertion}
            )
    priorities: dict[str, dict[str, int]] = {}
    missing: dict[str, list[str]] = defaultdict(list)
    result = []
    for criterion in sorted(criteria, key=lambda c: c["id"]):
        cid = criterion["id"]
        polarities = {link["polarity"] for link in links[cid]}
        state = (
            "both"
            if len(polarities) == 2
            else "positive_only"
            if "positive" in polarities
            else "negative_only"
            if "negative" in polarities
            else "none"
        )
        priority = criterion["priority"]
        bucket = priorities.setdefault(
            priority,
            dict.fromkeys(
                (
                    "total",
                    "has_positive",
                    "has_negative",
                    "positive_only",
                    "negative_only",
                    "both",
                    "none",
                ),
                0,
            ),
        )
        bucket["total"] += 1
        bucket[state] += 1
        bucket["has_positive"] += "positive" in polarities
        bucket["has_negative"] += "negative" in polarities
        if priority == "P0" and state == "none":
            missing[cid.split("-")[0]].append(cid)
        result.append(
            {"criterion_id": cid, "priority": priority, "presence": state, "tests": links[cid]}
        )
    return {
        "basis": "Reviewed clause assertions; not execution or acceptance completion.",
        "counts": {
            "tests": len(records),
            "mapped_tests": sum(bool(r["assertions"]) for r in records),
            "unmapped_tests": sum(not r["assertions"] for r in records),
            "by_runner": dict(sorted(Counter(r["runner"] for r in records).items())),
            "by_layer": dict(sorted(Counter(r["layer"] for r in records).items())),
        },
        "priorities": dict(sorted(priorities.items())),
        "uncovered_p0_by_area": dict(sorted(missing.items())),
        "criteria": result,
        "tests": records,
    }


def markdown(report: dict[str, Any]) -> list[str]:
    counts = report["counts"]
    lines = [
        "## Existing assertion coverage",
        "",
        f"{counts['tests']} discovered tests; {counts['mapped_tests']} mapped, "
        f"{counts['unmapped_tests']} with no established criterion assertion.",
        "Clause-level positive/negative presence across actual layers; not a passing-test "
        "or full-criterion completion claim. Both contributes to each 'has' column.",
        "",
        "| Priority | Total | Has positive | Has negative | "
        "Positive only | Negative only | Both | None |",
        "| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |",
    ]
    for priority in ("P0", "P1"):
        p = report["priorities"][priority]
        lines.append(
            f"| {priority} | "
            + " | ".join(
                str(p[k])
                for k in (
                    "total",
                    "has_positive",
                    "has_negative",
                    "positive_only",
                    "negative_only",
                    "both",
                    "none",
                )
            )
            + " |"
        )
    lines.extend(["", "### P0 with no existing assertion, by area", ""])
    for area, ids in report["uncovered_p0_by_area"].items():
        lines.append(f"- **{area} ({len(ids)})**: " + ", ".join(ids) + ".")
    lines.append("")
    return lines
