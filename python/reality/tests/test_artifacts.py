"""A campaign's evidence stays readable after it moved to another machine."""

import json
from pathlib import Path

import pytest

from orrery_reality import artifacts, difference
from orrery_reality.budget import STATE


@pytest.mark.parametrize(
    "recorded",
    [
        "/Users/someone/Projects/orrery-wt/real-llm/target/real-llm/runs/a/ledger-otel.jsonl",
        "/home/dev/Projects/orrery-wt/real-llm/target/real-llm/runs/a/ledger-otel.jsonl",
    ],
)
def test_a_path_of_any_machine_lands_under_this_state(recorded: str) -> None:
    assert artifacts.state_path(recorded) == STATE / "runs/a/ledger-otel.jsonl"


def test_the_innermost_state_directory_is_the_one_that_counts() -> None:
    recorded = "/x/target/real-llm/merge/tree/target/real-llm/runs/a"
    assert artifacts.state_path(recorded) == STATE / "runs/a"


def test_a_path_outside_any_state_stays_what_it_is(tmp_path: Path) -> None:
    assert artifacts.state_path(tmp_path / "ledger.jsonl") == tmp_path / "ledger.jsonl"


def test_the_state_directory_itself_is_the_state() -> None:
    assert artifacts.state_path("/Users/someone/w/target/real-llm") == STATE


def test_a_stored_case_comes_back_with_paths_of_this_machine(tmp_path: Path) -> None:
    run = "/Users/someone/w/target/real-llm/runs/a"
    case = {"label": "x", "directory": run, "ledger": run + "/ledger-otel.jsonl"}
    (tmp_path / "cases").mkdir()
    (tmp_path / "cases/x.json").write_text(json.dumps({"case": case, "layers": {}}))
    read = artifacts.read_case(tmp_path / "cases/x.json")
    assert read["case"] == {
        "label": "x",
        "directory": str(STATE / "runs/a"),
        "ledger": str(STATE / "runs/a/ledger-otel.jsonl"),
    }
    assert difference.load(tmp_path)[0]["case"]["directory"] == str(STATE / "runs/a")
