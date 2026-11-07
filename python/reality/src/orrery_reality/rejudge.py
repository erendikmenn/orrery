"""A stored verdict judged again when one of our rules turned out wrong. No stack, no model.

The reports keep what each check expected and observed, so a wrong rule costs a rerun of the
rule and not of the campaign. What was wrong is written down in `rejudge.json`, and a report
this changes is kept as it was under `rejudge/before/`. The log check runs again with it,
because a case's own window held no line at all.
"""

import json
import shutil
import time
from pathlib import Path
from typing import Any, cast

from orrery_oracle_live.normalize import iso

from orrery_oracle.model.canonical import dumps, loads
from orrery_oracle.report.render_html import render
from orrery_oracle.report.trace_report import LayerCheck, TraceReport

from . import compare, matrix, pipeline, stack
from .artifacts import read_case
from .difference import ORDER_ONLY
from .matrix import COMPARE
from .predict import Outcome, same_members, summary
from .profile import WORST_FIRST

UNMODELED = "; no oracle model for: "
THREADS = "D5 thread membership"


def judged_again(check: dict[str, Any]) -> dict[str, Any] | None:
    """A check whose verdict the old rule got wrong, as it should have read, or None.

    The old rule took a path with no field for a field with no model, so a list that only
    differs in its order passed for a gap. Thread membership is the one such list that
    really is a gap on OTLP, because it follows thread_id.
    """
    note = str(check.get("note") or "")
    head, found, named = note.partition(UNMODELED)
    if check["status"] == "spec_gap" and found and "" in named.split(","):
        if head.startswith(THREADS):
            return None
        fresh = {**check, "status": "fail", "note": head}
    elif check["status"] == "fail":
        fresh = dict(check)
    else:
        return None
    if ORDER_ONLY not in head and same_members(check.get("expected"), check.get("observed")):
        fresh["note"] = f"{head}; {ORDER_ONLY}"
    return None if fresh == check else fresh


def rebuilt(value: dict[str, Any]) -> TraceReport:
    """A stored report as the oracle's own type, so verdict and rendering stay the oracle's."""
    checks = tuple(
        LayerCheck(
            int(str(check["layer"]).removeprefix("L")),
            check["status"],
            check.get("expected"),
            check.get("observed"),
            str(check.get("note") or ""),
            check.get("ms"),
            tuple(check.get("artifacts") or ()),
        )
        for check in value["layers"]
    )
    repro = value["repro"]
    return TraceReport(
        value["scenario"],
        value["title"],
        value["inputs"],
        checks,
        repro["command"],
        repro["oplog"],
        workspace_id=value["workspace_id"],
        seed=value["seed"],
        lane=value["lane"],
        commit=value["commit"],
    )


def rejudge_case(item: dict[str, Any], before: Path) -> list[dict[str, Any]]:
    """One case and its report. Returns what changed; a case with no change is left alone."""
    case = item["case"]
    path = Path(case["directory"]) / f"oracle-{case['channel']}.json"
    value = cast(dict[str, Any], loads(path.read_text(encoding="utf-8")))
    changes = []
    for index, check in enumerate(value["layers"]):
        fresh = judged_again(check)
        if fresh is not None:
            value["layers"][index] = fresh
            changes.append(
                {
                    "case": case["label"],
                    "layer": check["layer"],
                    "note": fresh["note"],
                    "status": [check["status"], fresh["status"]],
                }
            )
    if not changes:
        return []
    before.mkdir(parents=True, exist_ok=True)
    shutil.copy2(path, before / f"{case['label']}.json")
    report = rebuilt(value)
    fresh_value = report.to_json()
    path.write_text(dumps(fresh_value) + "\n", encoding="utf-8")
    path.with_suffix(".html").write_text(render(report), encoding="utf-8")
    gaps = dict(item["oracle"].get("coverage_gaps") or {})
    excused = sum(row["status"] == ["spec_gap", "fail"] for row in changes)
    if "" in gaps:
        gaps[""] -= excused
    outcome = Outcome(fresh_value, gaps, item["oracle"].get("unmodeled_input") or {})
    item["oracle"] = summary(outcome)
    for layer, counts in item["oracle"]["layers"].items():
        worst = next((name for name in WORST_FIRST if counts.get(name)), "unchecked")
        item["layers"].setdefault(layer, {})["oracle"] = {"verdict": worst}
    return changes


def recount_facts(item: dict[str, Any]) -> None:
    """Ground truth as rows that could have disagreed."""
    case = item["case"]
    path = Path(case["directory"]) / f"comparison-{case['channel']}.json"
    if case["kind"] == "real" and "ground_truth_facts" in item and path.exists():
        item["ground_truth_facts"] = compare.facts_in(json.loads(path.read_text(encoding="utf-8")))


def run(tag: str) -> dict[str, Any]:
    home = COMPARE / tag
    cases = [read_case(path) for path in sorted((home / "cases").glob("*.json"))]
    changes: list[dict[str, Any]] = []
    for item in cases:
        changes += rejudge_case(item, home / "rejudge" / "before")
        recount_facts(item)
    matrix.log_check(cases, stack.DIRECTORY / "server.log")
    index = json.loads((home / "index.json").read_text(encoding="utf-8"))
    finished = matrix.moment_of({"timestamp": index["finished"].replace("Z", "+00:00")})
    window = matrix.write_log_window(home, cases, finished)
    for item in cases:
        matrix.write_case(home, item)
    result = {
        "tag": tag,
        "at": iso(time.time_ns() // 1000),
        "revision": pipeline.revision(),
        "checks_changed": len(changes),
        "cases_changed": len({row["case"] for row in changes}),
        "changes": changes,
    }
    record = home / "rejudge.json"
    if changes or not record.exists():  # A later pass that found nothing keeps what was found.
        record.write_text(json.dumps(result, indent=1) + "\n", encoding="utf-8")
    return {key: value for key, value in result.items() if key != "changes"} | {"logs": window}
