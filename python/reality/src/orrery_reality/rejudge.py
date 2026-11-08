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
    """One case and its report. Returns what changed; a case with no change is left alone.

    It starts from the kept report if there is one, and a case's summary says when it is done,
    so a pass that was stopped between the two goes on, and a finished case stays as it is.
    """
    case = item["case"]
    if item["oracle"].get("rejudged"):
        return []
    path = Path(case["directory"]) / f"oracle-{case['channel']}.json"
    kept = before / f"{case['label']}.json"
    source = kept if kept.exists() else path
    value = cast(dict[str, Any], loads(source.read_text(encoding="utf-8")))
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
    if not kept.exists():
        shutil.copy2(path, kept)
    report = rebuilt(value)
    fresh_value = report.to_json()
    path.write_text(dumps(fresh_value) + "\n", encoding="utf-8")
    path.with_suffix(".html").write_text(render(report), encoding="utf-8")
    gaps = dict(item["oracle"].get("coverage_gaps") or {})
    excused = sum(row["status"] == ["spec_gap", "fail"] for row in changes)
    if "" in gaps:
        gaps[""] -= excused
    outcome = Outcome(fresh_value, gaps, item["oracle"].get("unmodeled_input") or {})
    item["oracle"] = {**summary(outcome), "rejudged": True}
    for layer, counts in item["oracle"]["layers"].items():
        held = item["layers"].get(layer, {})
        if "oracle" in held:  # A later stage replaced L11 and on, and left no verdict there.
            worst = next((name for name in WORST_FIRST if counts.get(name)), "unchecked")
            held["oracle"] = {"verdict": worst}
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
    found = home / "rejudge" / "changes.jsonl"
    found.parent.mkdir(parents=True, exist_ok=True)
    for item in cases:
        changes = rejudge_case(item, home / "rejudge" / "before")
        recount_facts(item)
        with found.open("a", encoding="utf-8") as kept:
            kept.writelines(json.dumps(row) + "\n" for row in changes)
        if changes:
            matrix.write_case(home, item)
    matrix.log_check(cases, stack.DIRECTORY / "server.log")
    index = json.loads((home / "index.json").read_text(encoding="utf-8"))
    finished = matrix.moment_of({"timestamp": index["finished"].replace("Z", "+00:00")})
    window = matrix.write_log_window(home, cases, finished)
    for item in cases:
        matrix.write_case(home, item)
    rows = [json.loads(line) for line in found.read_text(encoding="utf-8").splitlines()]
    result = {
        "tag": tag,
        "at": iso(time.time_ns() // 1000),
        "revision": pipeline.revision(),
        "checks_changed": len(rows),
        "cases_changed": len({row["case"] for row in rows}),
        "changes": rows,
    }
    (home / "rejudge.json").write_text(json.dumps(result, indent=1) + "\n", encoding="utf-8")
    return {key: value for key, value in result.items() if key != "changes"} | {"logs": window}
