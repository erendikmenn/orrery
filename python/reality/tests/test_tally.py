"""A case counts once per layer, with the worst thing that happened to it there."""

import json
from dataclasses import replace
from pathlib import Path
from typing import Any

import pytest

from orrery_reality import claude, tally, transcript
from orrery_reality.fixtures import finished


def case(channel: str = "langsmith") -> dict[str, Any]:
    return {
        "case": {"kind": "real", "channel": channel},
        "closed_roots": 1,
        "oracle": {"layers": {"L3": {"pass": 4, "fail": 1}, "L5": {"pass": 2, "spec_gap": 1}}},
        "layers": {
            "L11": {
                "jobs": {"created": 1, "roots_on_the_wire": 1, "by_status": {"succeeded": 1}},
                "oracle": {},
            },
            "L12": {"jobs": {"feedback_rows": 1}},
            "L14": {"replay": {"same_reads": False}},
            "L15": {"logs": {"warnings_and_errors": 0, "payload_text_in_logs": 0}},
        },
    }


def test_the_worst_status_of_a_layer_stands_for_the_case() -> None:
    table = tally.layer_table([case()])
    assert table["L3"]["langsmith"] == {"fail": 1}
    assert table["L5"]["langsmith"] == {"spec_gap": 1}
    assert table["L0"]["langsmith"] == {"did not run": 1}


def test_probed_layers_come_from_the_campaigns_own_checks() -> None:
    table = tally.layer_table([case()])
    assert table["L11"]["langsmith"] == {"pass": 1}
    assert table["L12"]["langsmith"] == {"pass": 1}
    assert table["L14"]["langsmith"] == {"fail": 1}
    assert table["L15"]["langsmith"] == {"pass": 1}


def test_a_log_window_with_no_line_in_it_checked_nothing() -> None:
    item = case()
    item["log_window_lines"] = 0
    assert tally.probe_status("L15", item) == "unchecked"
    item["log_window_lines"] = 3
    assert tally.probe_status("L15", item) == "pass"
    item["layers"]["L15"]["logs"]["warnings_and_errors"] = 1
    assert tally.probe_status("L15", item) == "fail"


@pytest.mark.parametrize(
    ("scenario", "outcome", "counted"),
    [
        ("fix-calc", {"as_expected": True, "misses": []}, ["as_expected"]),
        ("fix-calc", {"as_expected": False, "misses": ["x"]}, ["not_as_expected"]),
        ("fix-calc", {"as_expected": None, "misses": []}, []),
        ("burst", {"as_expected": True, "misses": []}, ["not_asserted"]),
        ("burst", {"as_expected": None, "misses": [], "not_asserted": True}, ["not_asserted"]),
        ("burst", {"as_expected": None, "misses": []}, []),
    ],
)
def test_a_scenario_that_asserts_nothing_counts_as_neither(
    scenario: str, outcome: dict[str, Any], counted: list[str]
) -> None:
    assert tally.outcome_of(scenario, outcome) == counted


def test_a_judge_is_held_to_the_sandbox_only_where_it_said_something(tmp_path: Path) -> None:
    rows = [
        {"judge": "j", "scenario": "fix-calc", "verdict": True, "expected": True},
        {"judge": "j", "scenario": "fix-calc", "verdict": False, "expected": True},
        {"judge": "j", "scenario": "burst", "verdict": True, "expected": True},
        {"judge": "j", "scenario": "burst", "verdict": False, "expected": True},
        {"judge": "j", "scenario": "burst", "verdict": None, "expected": True},
    ]
    (tmp_path / "judge.json").write_text(json.dumps(rows))
    table = tally.judge_table(tmp_path)
    assert table["by_judge"]["j"] == {
        "roots": 5,
        "agree_sandbox": 1,
        "disagree_sandbox": 1,
        "agree_scenario": 1,
        "disagree_scenario": 1,
        "no_verdict": 1,
    }
    assert [row["basis"] for row in table["disagreements"]] == ["sandbox", "scenario"]


def test_tools_are_counted_with_sub_agents_and_rechecked_against_their_box(tmp_path: Path) -> None:
    box = "/w/target/real-llm/sandbox/run-a"
    run = claude.parse(finished("claude-haiku-stream.jsonl"), "prompt", "v")
    tools = (
        replace(run.tool_calls[0], arguments={"file_path": box + "/calc.py"}),
        replace(run.tool_calls[1], arguments={"command": "tail -n 5 /elsewhere/overflow.txt"}),
    )
    directory = tmp_path / "compare-t-s-m-1"
    directory.mkdir()
    value = transcript.to_json(replace(run, tool_calls=tools))
    (directory / "record.json").write_text(json.dumps(value))
    table = tally.tool_table([directory])
    assert table["with_sub_agents"] == {run.model: 2}
    assert [row["tool"] for row in table["outside_sandbox"]] == [tools[1].name]


def test_a_twin_is_held_only_to_the_models_it_stands_for(tmp_path: Path) -> None:
    (tmp_path / "cases").mkdir()

    def kept(kind: str, source: str, value: int) -> None:
        item = {
            "case": {
                "kind": kind,
                "label": f"{source}-{kind}",
                "source": source,
                "scenario": "fix-calc",
                "channel": "langsmith",
            },
            "layers": {"L0": {"tokens": {"prompt": value}}},
            "oracle": {},
        }
        (tmp_path / "cases" / f"{source}.json").write_text(json.dumps(item))

    kept("mock", "e2e-langsmith", 7)
    kept("mock", "recorded-langsmith", 9_000)
    kept("real", tally.HAIKU, 9_000)
    kept("real", tally.LUNA, 53_000)
    rows = tally.twin_table(tmp_path)
    by_twin = {(row["twin"], tuple(row["models"])): row["mock_unrealistic"] for row in rows}
    assert by_twin[("e2e-langsmith", (tally.HAIKU,))] == 1
    assert by_twin[("recorded-langsmith", (tally.HAIKU,))] == 0


def test_a_probe_that_never_ran_says_so() -> None:
    item = case()
    del item["layers"]["L14"]
    item["layers"]["L11"].pop("jobs")
    assert tally.probe_status("L14", item) == "did not run"
    assert tally.probe_status("L11", item) == "did not run"


def test_a_job_left_unfinished_fails_its_layer() -> None:
    item = case()
    item["layers"]["L11"]["jobs"]["by_status"] = {"succeeded": 1, "dead": 1}
    assert tally.probe_status("L11", item) == "fail"


def test_a_tag_does_not_find_the_tag_that_starts_with_it(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(tally, "STATE", tmp_path)
    for tag, scenario in (("field", "a"), ("field-linux", "a")):
        directory = tmp_path / "runs" / f"compare-{tag}-{scenario}"
        directory.mkdir(parents=True)
        (directory / "capture.json").write_text(json.dumps({"job": {"tag": tag}}))
    assert [path.name for path in tally.run_directories("field")] == ["compare-field-a"]


def test_a_reservation_belongs_to_its_tag_alone() -> None:
    jobs = {"compare-field-burst-m-1", "compare-field-turns-m-2"}
    assert tally.owned("compare-field-burst-m-1/agent-3", jobs, "field")
    assert tally.owned("compare-field-turns-m-2.3", jobs, "field")
    assert tally.owned("bridge-campaign-field-0007", jobs, "field")
    assert not tally.owned("bridge-campaign-field-linux-0007", jobs, "field")
    assert not tally.owned("compare-field-linux-burst-m-1", jobs, "field")
