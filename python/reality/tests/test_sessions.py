"""Turns, kills and sub-agents, parsed from streams shaped as the real CLIs wrote them."""

import json
from dataclasses import replace
from decimal import Decimal
from pathlib import Path
from typing import Any

import pytest

from orrery_reality import adapters, claude, codex, truth
from orrery_reality.budget import LUNA
from orrery_reality.process import Finished, Line
from orrery_reality.scenario import Scenario
from orrery_reality.transcript import ModelCall, RunRecord, ToolCall, Usage


def finished(events: list[dict[str, Any]], killed: str | None = None) -> Finished:
    lines = tuple(
        Line(1_000 + index * 10, json.dumps(event, separators=(",", ":")))
        for index, event in enumerate(events)
    )
    return Finished(lines, "", 0, False, 1_000, 2_000, killed)


INIT = {"type": "system", "subtype": "init", "session_id": "s", "model": claude.HAIKU}


def message(identity: str, parent: str | None, *content: dict[str, Any]) -> dict[str, Any]:
    usage = {"input_tokens": 2, "output_tokens": 5}
    return {
        "type": "assistant",
        "parent_tool_use_id": parent,
        "message": {"id": identity, "model": claude.HAIKU, "content": content, "usage": usage},
    }


def result(cost: float, **extra: Any) -> dict[str, Any]:
    return {
        "type": "result",
        "subtype": "success",
        "num_turns": 1,
        "result": "ok",
        "total_cost_usd": cost,
        "usage": {"input_tokens": 2, "output_tokens": 5},
        **extra,
    }


def test_a_session_splits_at_each_turn_and_costs_what_each_turn_added() -> None:
    events = [
        INIT,
        message("m1", None, {"type": "text", "text": "a"}),
        result(0.25),
        INIT,
        message("m2", None, {"type": "text", "text": "b"}),
        result(0.75),
    ]
    scenario = Scenario("s", "first", {}, turns=("second",))
    parts = claude.records(finished(events), scenario, "1")
    assert [part[0].prompt for part in parts] == ["first", "second"]
    assert [part[0].cost_usd for part in parts] == [Decimal("0.25"), Decimal("0.5")]
    assert [part[2] for part in parts] == [Decimal(0), Decimal("0.25")]
    assert truth.claude_totals(parts[1][1], parts[1][2]).cost_usd == Decimal("0.5")  # type: ignore[union-attr]


def test_a_notification_result_stays_with_its_turn() -> None:
    events = [
        INIT,
        result(0.1),
        result(0.2, origin={"kind": "task-notification"}),
        INIT,
        result(0.3),
    ]
    lines = finished(events).lines
    assert [len(piece) for piece in claude.turn_slices(lines, 2)] == [3, 2]


def test_a_killed_claude_stream_leaves_open_calls_and_tools_and_no_totals() -> None:
    tool = {"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "x"}}
    start = {
        "type": "stream_event",
        "event": {"type": "message_start", "message": {"id": "m2", "usage": {"input_tokens": 3}}},
    }
    events = [INIT, message("m1", None, tool), start]
    run = claude.parse(finished(events, "SIGKILL"), "p", "1")
    assert run.stopped == "SIGKILL"
    assert run.final_text == ""
    assert run.cost_usd is None
    assert [tool.open for tool in run.tool_calls] == [True]
    assert [tool.is_error for tool in run.tool_calls] == [False]
    assert [call.open for call in run.model_calls] == [True, True]
    assert truth.claude_totals(tuple(line.text for line in finished(events).lines)) is None


def test_a_sub_agents_work_is_kept_under_the_tool_that_started_it() -> None:
    agent = {"type": "tool_use", "id": "t1", "name": "Agent", "input": {"prompt": "go"}}
    inner = {"type": "tool_use", "id": "t2", "name": "Read", "input": {}}
    events = [
        INIT,
        message("m1", None, agent),
        message("m2", "t1", inner),
        message("m3", None, {"type": "text", "text": "done"}),
        result(0.1),
    ]
    run = claude.parse(finished(events), "p", "1")
    assert {call.call_id: call.parent_tool_id for call in run.model_calls} == {
        "m1": None,
        "m2": "t1",
        "m3": None,
    }
    assert {tool.call_id: tool.parent_tool_id for tool in run.tool_calls} == {
        "t1": None,
        "t2": "t1",
    }
    assert adapters.owners(run) == [None, "t1"]
    assert [item.call.call_id for item in adapters.plan(run)] == ["m1", "m3"]
    nested = adapters.plan(run, "t1")
    assert nested[0].messages[0]["content"] == "go"
    assert run.top_usage.output == 10
    assert run.usage.output == 15


def test_cost_rides_on_the_agents_last_call_and_never_on_a_sub_agents() -> None:
    usage = Usage(1, 0, 0, 1, None)
    base = ModelCall("a", "m", "", usage, 1, 2, None, None, ())
    run = RunRecord(
        "claude",
        "m",
        "1",
        "s",
        "p",
        "",
        None,
        1,
        9,
        (
            base,
            replace(base, call_id="b", start_us=3, end_us=4, parent_tool_id="t"),
            replace(base, call_id="c", start_us=5, end_us=6),
        ),
        (ToolCall("t", "Agent", {"prompt": "x"}, "", False, 2, 5),),
        Decimal("0.5"),
    )
    assert [item.cost for item in adapters.plan(run)] == [Decimal(0), Decimal("0.5")]
    assert [item.cost for item in adapters.plan(run, "t")] == [Decimal(0)]


def test_a_resumed_codex_session_reports_what_this_turn_added() -> None:
    done = {
        "type": "turn.completed",
        "usage": {"input_tokens": 90, "cached_input_tokens": 70, "output_tokens": 9},
    }
    totals = truth.codex_totals((json.dumps(done),), (60, 50, 0, 6))
    assert (totals.prompt_tokens, totals.cache_read_tokens, totals.output_tokens) == (30, 20, 3)


def test_a_resumed_turn_takes_its_sandbox_by_configuration() -> None:
    scenario = Scenario("s", "p", {}, writes=False)
    argv = codex.arguments(LUNA, scenario, Path("/box"), None, None, "thread-1")
    assert argv[2:4] == ["resume", "thread-1"]
    assert 'sandbox_mode="read-only"' in argv
    assert "--sandbox" not in argv
    assert "-C" not in argv


def test_a_killed_codex_run_keeps_the_tool_in_flight_open() -> None:
    item = {"id": "i1", "type": "command_execution", "command": "x", "status": "in_progress"}
    events = [
        {"type": "thread.started", "thread_id": "t"},
        {"type": "item.started", "item": item},
    ]
    run = codex.parse(finished(events, "SIGKILL"), codex.Rollout(), "p", "1", LUNA)
    assert run.stopped == "SIGKILL"
    assert [(tool.open, tool.is_error) for tool in run.tool_calls] == [(True, False)]


def test_a_sub_agent_thread_is_found_by_its_parent_in_the_rollouts(tmp_path: Path) -> None:
    meta = {"type": "session_meta", "payload": {"id": "child", "parent_thread_id": "t"}}
    other = {"type": "session_meta", "payload": {"id": "x", "parent_thread_id": "y"}}
    (tmp_path / "rollout-a-child.jsonl").write_text(json.dumps(meta) + "\n")
    (tmp_path / "rollout-b-x.jsonl").write_text(json.dumps(other) + "\n")
    assert codex.child_threads("t", tmp_path, 0) == ["child"]


@pytest.mark.parametrize(
    "scenario", [Scenario("s", "p", {}, tools=("Read",), allow=("Bash(ls *)",))]
)
def test_extra_allow_rules_reach_the_command_line(scenario: Scenario) -> None:
    argv = claude.arguments(scenario)
    allowed = argv[argv.index("--allowedTools") + 1 :]
    assert allowed[-1] == "Bash(ls *)"
    assert "--input-format" not in argv
