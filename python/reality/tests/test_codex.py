"""Codex driver cases against a real scrubbed stream and rollout extract."""

import json
import shutil
from dataclasses import replace
from pathlib import Path
from typing import Any

import pytest

from orrery_reality import codex
from orrery_reality.budget import LUNA, TERRA, BudgetStop
from orrery_reality.fixtures import SAMPLES, finished, opened_budget
from orrery_reality.process import Line
from orrery_reality.scenario import FIX_CALC, Scenario
from orrery_reality.transcript import NativeOtlp, RunRejected
from orrery_reality.truth import codex_totals

STREAM = "codex-terra-stream.jsonl"
ROLLOUT = "codex-terra-rollout.jsonl"


@pytest.fixture
def sessions(tmp_path: Path) -> Path:
    path = tmp_path / "sessions"
    path.mkdir()
    shutil.copy(SAMPLES / ROLLOUT, path / "rollout-2026-thread.jsonl")
    return path


def fake_cli(directory: Path, script: str) -> None:
    path = directory / "codex"
    path.write_text("#!/bin/sh\n" + script + "\n")
    path.chmod(0o755)


def test_the_version_comes_from_the_cli_on_path(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    fake_cli(tmp_path, "echo 'codex-cli 9.8.7'")
    monkeypatch.setenv("PATH", str(tmp_path))
    assert codex.version() == "9.8.7"


def test_a_run_is_refused_without_a_cli_on_path(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("PATH", str(tmp_path))
    with pytest.raises(RunRejected, match="not on PATH"):
        codex.version()


@pytest.mark.parametrize("script", ["exit 1", "exit 0"])
def test_a_cli_that_cannot_say_its_version_refuses_the_run(
    script: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    fake_cli(tmp_path, script)
    monkeypatch.setenv("PATH", str(tmp_path))
    with pytest.raises(RunRejected, match="no version"):
        codex.version()


def test_arguments_use_the_cli_on_path_and_the_required_switches() -> None:
    argv = codex.arguments(TERRA, FIX_CALC, Path("/box"), None)
    assert argv[0] == "codex"
    assert argv[1:3] == ["exec", "--json"]
    assert argv[argv.index("--model") + 1] == "gpt-6.1-terra"
    assert argv[argv.index("--sandbox") + 1] == "workspace-write"
    assert argv[argv.index("-C") + 1] == "/box"
    assert argv[-1] == "-"
    for switch in ("--skip-git-repo-check", "plugins", "skill_search"):
        assert switch in argv
    assert "model_reasoning_effort=low" in argv
    assert not [arg for arg in argv if "dangerously" in arg]


def test_a_read_only_scenario_gets_the_read_only_sandbox() -> None:
    scenario = type(FIX_CALC)("r", "p", {}, writes=False)
    argv = codex.arguments(LUNA, scenario, Path("/box"), None)
    assert argv[argv.index("--sandbox") + 1] == "read-only"


def test_native_export_is_a_per_run_override_with_the_headers() -> None:
    native = NativeOtlp("http://127.0.0.1:25500/v1/traces", {"x-workspace-id": "w"})
    overrides = codex.otel_overrides(native)
    exporter = overrides[-1]
    assert exporter.startswith("otel.trace_exporter={otlp-http={")
    assert '"x-workspace-id"="w"' in exporter
    assert 'endpoint="http://127.0.0.1:25500/v1/traces"' in exporter


def test_rollout_gives_the_session_model_and_per_response_usage(sessions: Path) -> None:
    rollout = codex.read_rollout("thread", sessions)
    assert rollout.models == {TERRA}
    assert len(rollout.responses) == 3
    codex.check_session(rollout, TERRA)


def test_a_session_on_another_model_fails_the_run(sessions: Path) -> None:
    rollout = codex.read_rollout("thread", sessions)
    with pytest.raises(RunRejected, match="session models"):
        codex.check_session(rollout, LUNA)


def test_a_missing_rollout_fails_the_run(tmp_path: Path) -> None:
    with pytest.raises(RunRejected, match="found 0"):
        codex.read_rollout("nothing", tmp_path)


def test_parser_totals_equal_the_turn_completed_usage(sessions: Path) -> None:
    rollout = codex.read_rollout("thread", sessions)
    record = codex.parse(finished(STREAM), rollout, "prompt", "v", TERRA)
    totals = codex_totals(tuple((SAMPLES / STREAM).read_text().splitlines()))
    assert record.usage.prompt_total == totals.prompt_tokens
    assert record.usage.cache_read == totals.cache_read_tokens
    assert record.usage.output == totals.output_tokens
    assert record.final_text == totals.final_text
    assert len(record.tool_calls) == totals.tool_calls
    assert record.cost_usd is None
    assert record.unmapped == ()


def noted(*notices: dict[str, Any]) -> Any:
    """The sample stream with these lines after its first, which names the thread."""
    done = finished(STREAM)
    extra = tuple(Line(done.lines[0].at_us, json.dumps(item)) for item in notices)
    lines = (done.lines[0], *extra, *done.lines[1:])
    return replace(done, lines=lines)


def test_a_dropped_websocket_is_not_a_failed_run(sessions: Path) -> None:
    rollout = codex.read_rollout("thread", sessions)
    done = noted(
        {"type": "error", "message": "Reconnecting... 2/5 (unexpected status 403 Forbidden)"},
        {
            "type": "item.completed",
            "item": {
                "id": "notice",
                "type": "error",
                "message": "Falling back from WebSockets to HTTPS transport. status 403",
            },
        },
    )
    assert codex.parse(done, rollout, "prompt", "v", TERRA).error is None


def test_a_real_error_on_the_stream_stays_an_error(sessions: Path) -> None:
    rollout = codex.read_rollout("thread", sessions)
    done = noted({"type": "error", "message": "You've hit your usage limit."})
    assert "usage limit" in str(codex.parse(done, rollout, "prompt", "v", TERRA).error)


def test_tool_failure_comes_from_the_exit_code() -> None:
    item = {"id": "i", "type": "command_execution", "exit_code": 2, "status": "failed"}
    assert codex._tool(item, 1, 2).is_error


def test_a_refused_budget_starts_no_process(
    tmp_path: Path, sessions: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    budget = opened_budget(tmp_path, sessions)
    budget.stop("codex", "credits")
    monkeypatch.setattr(codex, "version", lambda: "1")
    monkeypatch.setattr(codex, "sandbox_refusal", lambda _: None)

    def forbidden(*_args: Any, **_kwargs: Any) -> None:
        raise AssertionError("process started")

    monkeypatch.setattr(codex, "run_streaming", forbidden)
    with pytest.raises(BudgetStop):
        codex.execute(LUNA, FIX_CALC, "r", budget=budget, state=tmp_path, sessions=sessions)


def sandbox_cli(directory: Path, works: bool) -> None:
    fails = "echo 'bwrap: loopback: Failed RTM_NEWADDR' >&2; exit 1"
    fake_cli(directory, 'test "$1" = sandbox || exit 9\n' + ("exit 0" if works else fails))


def test_a_sandbox_that_starts_refuses_nothing(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    sandbox_cli(tmp_path, True)
    monkeypatch.setenv("PATH", f"{tmp_path}:/usr/bin:/bin")
    assert codex.sandbox_refusal(tmp_path) is None


def test_a_sandbox_that_cannot_start_says_why(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    sandbox_cli(tmp_path, False)
    monkeypatch.setenv("PATH", f"{tmp_path}:/usr/bin:/bin")
    assert codex.sandbox_refusal(tmp_path) == "bwrap: loopback: Failed RTM_NEWADDR"


def test_work_that_needs_tools_is_refused_before_anything_is_counted(
    tmp_path: Path, sessions: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    budget = opened_budget(tmp_path, sessions)
    monkeypatch.setattr(codex, "version", lambda: "1")
    monkeypatch.setattr(codex, "sandbox_refusal", lambda _: "no namespace")
    with pytest.raises(RunRejected, match="no namespace"):
        codex.execute(LUNA, FIX_CALC, "r", budget=budget, state=tmp_path, sessions=sessions)
    assert budget.used(LUNA) == 0
    assert not (tmp_path / "runs/r").exists()


def test_a_judges_answer_needs_no_sandbox(
    tmp_path: Path, sessions: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    budget = opened_budget(tmp_path, sessions)
    budget.stop("codex", "credits")
    monkeypatch.setattr(codex, "version", lambda: "1")

    def forbidden(_: Path) -> str:
        raise AssertionError("sandbox probed")

    monkeypatch.setattr(codex, "sandbox_refusal", forbidden)
    scenario = Scenario("judge", "p", {}, tools=(), writes=False)
    with pytest.raises(BudgetStop):
        codex.execute(LUNA, scenario, "r", budget=budget, state=tmp_path, sessions=sessions)


def exec_call(start: int, output: Any, end: int | None = 2_000_000) -> dict[str, Any]:
    tool = {"id": "call_1", "name": "exec", "input": "await tools.exec_command()", "start": start}
    return tool if end is None else {**tool, "output": output, "end": end}


def code_mode_run(*tools: dict[str, Any], killed: str | None = None) -> Any:
    base = finished(STREAM)
    done = replace(base, killed=killed, ended_us=9_000_000)
    rollout = codex.Rollout(tools={str(index): tool for index, tool in enumerate(tools)})
    return codex.parse(done, rollout, "p", "0.167.0", TERRA).tool_calls


def test_a_call_of_the_code_mode_tool_comes_from_the_rollout() -> None:
    output = [{"type": "input_text", "text": "Script completed\n"}, {"text": "4 passed\n"}]
    calls = [call for call in code_mode_run(exec_call(1_500_000, output)) if call.name == "exec"]
    assert len(calls) == 1
    assert calls[0].output == "Script completed\n4 passed\n"
    assert (calls[0].start_us, calls[0].end_us) == (1_500_000, 2_000_000)
    assert not calls[0].is_error
    assert not calls[0].open


def test_a_failed_script_is_a_failed_tool() -> None:
    output = [{"type": "input_text", "text": "Script failed\nExit code: 1\n"}]
    calls = [call for call in code_mode_run(exec_call(1_500_000, output)) if call.name == "exec"]
    assert calls[0].is_error


def test_a_session_keeps_the_code_mode_calls_of_earlier_turns_out() -> None:
    calls = code_mode_run(exec_call(999_999, "Script completed\n"))
    assert [call for call in calls if call.name == "exec"] == []


def test_a_code_mode_call_a_kill_cut_short_stays_open() -> None:
    calls = code_mode_run(exec_call(1_500_000, None, end=None), killed="SIGKILL")
    call = next(call for call in calls if call.name == "exec")
    assert call.open
    assert not call.is_error
    assert call.end_us == 9_000_000


def test_codex_gets_the_system_prompt_and_schema_as_run_overrides(tmp_path: Path) -> None:
    scenario = Scenario("b", "p", {}, tools=(), writes=False, system='Be "brief".')
    argv = codex.arguments(LUNA, scenario, tmp_path, None, tmp_path / "schema.json")
    assert argv[argv.index("--sandbox") + 1] == "read-only"
    assert argv[argv.index("--output-schema") + 1] == str(tmp_path / "schema.json")
    assert 'developer_instructions="Be \\"brief\\"."' in argv
    assert argv[-1] == "-"


def test_a_scenario_without_those_fields_keeps_the_default_arguments(tmp_path: Path) -> None:
    argv = codex.arguments(LUNA, Scenario("b", "p", {}), tmp_path, None)
    assert "--output-schema" not in argv
    assert not [arg for arg in argv if arg.startswith("developer_instructions")]
