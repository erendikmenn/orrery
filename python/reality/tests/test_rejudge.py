"""A stored verdict is judged again from what the report kept, and the rest stays as it was."""

import json
from pathlib import Path
from typing import Any

import pytest

from orrery_oracle.report.trace_report import LayerCheck, TraceReport
from orrery_reality import predict, rejudge
from orrery_reality.difference import ORDER_ONLY

BLANK = "; no oracle model for: "


def check(status: str, note: str, expected: Any = None, observed: Any = None) -> dict[str, Any]:
    return {
        "layer": "L9",
        "status": status,
        "note": note,
        "expected": expected,
        "observed": observed,
    }


def test_a_list_that_only_changed_order_was_never_a_gap() -> None:
    old = check("spec_gap", "D3/D4 native query all" + BLANK, ["a", "b"], ["b", "a"])
    fresh = rejudge.judged_again(old)
    assert fresh is not None
    assert fresh["status"] == "fail"
    assert fresh["note"] == f"D3/D4 native query all; {ORDER_ONLY}"


def test_a_status_that_named_no_field_was_never_a_gap() -> None:
    fresh = rejudge.judged_again(check("spec_gap", "C1 response status" + BLANK, 200, 500))
    assert fresh is not None
    assert fresh["status"] == "fail"
    assert fresh["note"] == "C1 response status"


def test_thread_membership_stays_a_gap() -> None:
    old = check("spec_gap", "D5 thread membership" + BLANK, ["t"], [])
    assert rejudge.judged_again(old) is None


@pytest.mark.parametrize(
    "old",
    [
        check("spec_gap", "V1 detail" + BLANK + "model,run_type", {"model": 1}, {"model": 2}),
        check("pass", "D3/D4 native query all", ["a"], ["a"]),
        check("spec_gap", "V1 detail; the oracle respelled an error that is JSON text", "a", "b"),
    ],
)
def test_a_verdict_the_old_rule_had_right_is_left_alone(old: dict[str, Any]) -> None:
    assert rejudge.judged_again(old) is None


def test_a_failure_that_was_only_an_order_says_so_now() -> None:
    fresh = rejudge.judged_again(check("fail", "D3/D4 native query all", ["a", "b"], ["b", "a"]))
    assert fresh is not None
    assert fresh["status"] == "fail"
    assert ORDER_ONLY in fresh["note"]


def stored_report(directory: Path, status: str, note: str) -> Path:
    report = TraceReport(
        "native",
        "t",
        [],
        (
            LayerCheck(3, "pass", 1, 1, "stored"),
            LayerCheck(9, status, ["a", "b"], ["b", "a"], note),  # type: ignore[arg-type]
        ),
        "cmd",
        "oplog",
        workspace_id="w",
    )
    path = directory / "oracle-native.json"
    path.write_text(predict.dumps(report.to_json()) + "\n", encoding="utf-8")
    return path


def stored_case(directory: Path) -> dict[str, Any]:
    return {
        "case": {
            "kind": "real",
            "label": "s--m--1--native",
            "channel": "native",
            "directory": str(directory),
        },
        "layers": {"L9": {"oracle": {"verdict": "spec_gap"}}},
        "oracle": {
            "verdict": "spec_gap",
            "first_failing_boundary": None,
            "layers": {"L9": {"spec_gap": 1}},
            "failures": [],
            "coverage_gaps": {"": 1, "model": 2},
            "unmodeled_input": {},
        },
    }


def test_a_rejudged_case_carries_the_new_verdict_through_every_summary(tmp_path: Path) -> None:
    path = stored_report(tmp_path, "spec_gap", "D3/D4 native query all" + BLANK)
    kept = path.read_bytes()
    item = stored_case(tmp_path)
    changes = rejudge.rejudge_case(item, tmp_path / "before")
    assert [row["status"] for row in changes] == [["spec_gap", "fail"]]
    assert item["oracle"]["verdict"] == "fail"
    assert item["oracle"]["first_failing_boundary"] == "state→query"
    assert item["oracle"]["coverage_gaps"] == {"": 0, "model": 2}
    assert item["oracle"]["failures"] == [[f"L9 D3/D4 native query all; {ORDER_ONLY}: ", 1]] or (
        item["oracle"]["failures"] == [(f"L9 D3/D4 native query all; {ORDER_ONLY}: ", 1)]
    )
    assert item["layers"]["L9"]["oracle"]["verdict"] == "fail"
    assert json.loads(path.read_text(encoding="utf-8"))["verdict"] == "fail"
    assert (tmp_path / "before/s--m--1--native.json").read_bytes() == kept
    assert path.with_suffix(".html").exists()


def test_a_rejudged_case_gets_no_verdict_a_later_stage_took_away(tmp_path: Path) -> None:
    stored_report(tmp_path, "spec_gap", "D3/D4 native query all" + BLANK)
    item = stored_case(tmp_path)
    item["layers"]["L11"] = {"jobs": {"created": 1}}
    rejudge.rejudge_case(item, tmp_path / "before")
    assert "L11" in item["oracle"]["layers"]
    assert item["layers"]["L11"] == {"jobs": {"created": 1}}


def test_a_second_pass_changes_nothing(tmp_path: Path) -> None:
    stored_report(tmp_path, "spec_gap", "D3/D4 native query all" + BLANK)
    item = stored_case(tmp_path)
    assert rejudge.rejudge_case(item, tmp_path / "before")
    assert rejudge.rejudge_case(item, tmp_path / "before") == []


def test_a_pass_stopped_before_its_case_was_saved_goes_on_from_the_kept_report(
    tmp_path: Path,
) -> None:
    stored_report(tmp_path, "spec_gap", "D3/D4 native query all" + BLANK)
    rejudge.rejudge_case(stored_case(tmp_path), tmp_path / "before")
    item = stored_case(tmp_path)  # The report is rewritten, and the case on disk is not.
    changes = rejudge.rejudge_case(item, tmp_path / "before")
    assert [row["status"] for row in changes] == [["spec_gap", "fail"]]
    assert item["oracle"]["verdict"] == "fail"
    assert item["oracle"]["coverage_gaps"] == {"": 0, "model": 2}


def test_ground_truth_counts_only_rows_that_could_disagree(tmp_path: Path) -> None:
    rows = [
        {"fact": "root.end_us", "ok": True},
        {"fact": "trace.total_cost (no CLI value)", "ok": True},
    ]
    (tmp_path / "comparison-otel.json").write_text(json.dumps(rows))
    item = {
        "case": {"kind": "real", "channel": "otel", "directory": str(tmp_path)},
        "ground_truth_facts": 2,
    }
    rejudge.recount_facts(item)
    assert item["ground_truth_facts"] == 1
