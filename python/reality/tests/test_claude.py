"""Claude driver cases against a real scrubbed stream."""

import json
from decimal import Decimal
from pathlib import Path
from typing import Any

import pytest

from orrery_reality import claude
from orrery_reality.budget import HAIKU, BudgetStop
from orrery_reality.fixtures import SAMPLES, finished, opened_budget
from orrery_reality.process import Finished, Line
from orrery_reality.scenario import BIG_OUTPUT, FIX_CALC, Scenario
from orrery_reality.transcript import NativeOtlp, RunRejected, events_of
from orrery_reality.truth import claude_totals

SAMPLE = "claude-haiku-stream.jsonl"
SCHEMA = {"type": "object", "properties": {"correct": {"type": "boolean"}}}


def sample_events() -> list[dict[str, Any]]:
    return events_of(tuple((SAMPLES / SAMPLE).read_text().splitlines()))


def test_arguments_never_bypass_permissions_and_scope_writes_to_the_sandbox() -> None:
    argv = claude.arguments(FIX_CALC)
    assert argv[argv.index("--model") + 1] == "claude-haiku-5-5"
    assert not [arg for arg in argv if "dangerously" in arg or "bypass" in arg]
    assert argv[argv.index("--allowedTools") + 1 :][:2] == ["Edit(./**)", "Write(./**)"]
    assert argv[argv.index("--tools") + 1] == "Read,Edit,Write"
    assert "--strict-mcp-config" in argv
    assert "--include-partial-messages" in argv


def test_a_read_only_scenario_allows_no_writes() -> None:
    argv = claude.arguments(BIG_OUTPUT)
    assert "--allowedTools" not in argv
    assert argv[argv.index("--tools") + 1] == "Read"


def test_the_big_scenario_crosses_the_offload_line() -> None:
    assert len(BIG_OUTPUT.files["wide.txt"].encode()) > 65536


def test_environment_disables_parent_memory_and_drops_provider_settings(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    for name in ("ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_BASE_URL"):
        monkeypatch.setenv(name, "value")
    env = claude.environment(None)
    assert env["CLAUDE_CODE_DISABLE_CLAUDE_MDS"] == "1"
    assert env["CLAUDE_CODE_DISABLE_AUTO_MEMORY"] == "1"
    assert not [name for name in env if name.startswith("ANTHROPIC_")]
    assert "OTEL_TRACES_EXPORTER" not in env


def test_native_export_sends_traces_only_to_the_given_endpoint() -> None:
    env = claude.environment(NativeOtlp("http://127.0.0.1:49500/v1/traces", {"a": "b", "c": "d"}))
    assert env["OTEL_EXPORTER_OTLP_TRACES_ENDPOINT"] == "http://127.0.0.1:49500/v1/traces"
    assert env["OTEL_EXPORTER_OTLP_TRACES_HEADERS"] == "a=b,c=d"
    assert "OTEL_METRICS_EXPORTER" not in env
    assert "OTEL_LOGS_EXPORTER" not in env


def test_real_stream_passes_the_guards() -> None:
    claude.check_stream(sample_events())


def test_api_key_source_other_than_none_fails_the_run() -> None:
    events = sample_events()
    events[0]["apiKeySource"] = "ANTHROPIC_API_KEY"
    with pytest.raises(RunRejected, match="apiKeySource"):
        claude.check_stream(events)


def test_other_init_model_fails_the_run() -> None:
    events = sample_events()
    events[0]["model"] = "claude-other"
    with pytest.raises(RunRejected, match="init model"):
        claude.check_stream(events)


def test_message_from_another_model_fails_the_run() -> None:
    events = sample_events()
    message = next(event for event in events if event["type"] == "assistant")
    message["message"]["model"] = "claude-other"
    with pytest.raises(RunRejected, match="assistant message"):
        claude.check_stream(events)


def test_result_usage_of_another_model_fails_the_run() -> None:
    events = sample_events()
    result = next(event for event in events if event["type"] == "result")
    result["modelUsage"]["claude-other"] = {}
    with pytest.raises(RunRejected, match="other models"):
        claude.check_stream(events)


@pytest.mark.parametrize(
    ("event", "stderr"),
    [
        ({"type": "rate_limit_event", "rate_limit_info": {"status": "rejected"}}, ""),
        ({"type": "rate_limit_event", "rate_limit_info": {"status": "allowed_warning"}}, ""),
        ({"type": "result", "api_error_status": 429}, ""),
        ({"type": "result", "is_error": True, "result": "You've hit your limit"}, ""),
        ({"type": "system", "subtype": "api_retry", "error_status": 429}, ""),
        ({"type": "system", "subtype": "status"}, "Usage limit reached"),
    ],
)
def test_any_limit_message_is_detected(event: dict[str, Any], stderr: str) -> None:
    assert claude.limit_message([event], stderr) is not None


def test_a_healthy_stream_names_no_limit() -> None:
    assert claude.limit_message(sample_events(), "") is None


def test_model_text_about_limits_is_not_a_limit_message() -> None:
    event = {"type": "result", "is_error": False, "result": "added a rate limit to the API"}
    assert claude.limit_message([event], "") is None


def test_parser_groups_blocks_into_calls_and_pairs_every_tool() -> None:
    record = claude.parse(finished(SAMPLE), "prompt", "2.1.291")
    assert len(record.model_calls) == 3
    assert [tool.name for tool in record.tool_calls] == ["Read", "Edit", "Write"]
    assert all(tool.end_us >= tool.start_us and tool.output for tool in record.tool_calls)
    assert record.model_calls[0].tool_call_ids == (record.tool_calls[0].call_id,)
    assert record.unmapped == ()


def test_per_call_usage_sums_to_the_result_totals() -> None:
    record = claude.parse(finished(SAMPLE), "prompt", "2.1.291")
    totals = claude_totals(tuple((SAMPLES / SAMPLE).read_text().splitlines()))
    assert record.usage.prompt_total == totals.prompt_tokens
    assert record.usage.cache_read == totals.cache_read_tokens
    assert record.usage.cache_creation == totals.cache_creation_tokens
    assert record.usage.output == totals.output_tokens


def test_start_of_stream_usage_is_not_mistaken_for_the_final_count() -> None:
    record = claude.parse(finished(SAMPLE), "prompt", "2.1.291")
    placeholders = [
        event["message"]["usage"]["output_tokens"]
        for event in sample_events()
        if event["type"] == "assistant"
    ]
    assert record.usage.output > sum(placeholders)


def test_reported_cost_and_final_text_are_preserved() -> None:
    record = claude.parse(finished(SAMPLE), "prompt", "2.1.291")
    result = sample_events()[-1]
    assert record.cost_usd == Decimal(str(result["total_cost_usd"]))
    assert record.final_text == result["result"]
    assert record.error is None


def test_stream_without_a_result_is_rejected() -> None:
    run = finished(SAMPLE)
    cut = type(run)(run.lines[:-1], "", 0, False, run.started_us, run.ended_us)
    with pytest.raises(RunRejected, match="no result"):
        claude.parse(cut, "prompt", "2.1.291")


def test_unknown_events_are_listed_not_dropped() -> None:
    run = finished(SAMPLE)
    extra = type(run.lines[0])(1, json.dumps({"type": "new_kind"}))
    longer = type(run)((extra, *run.lines), "", 0, False, run.started_us, run.ended_us)
    assert claude.parse(longer, "prompt", "2.1.291").unmapped == ("new_kind",)


def test_a_refused_budget_starts_no_process(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    budget = opened_budget(tmp_path, tmp_path)
    budget.stop("claude", "limit")
    monkeypatch.setattr(claude, "version", lambda: "1")

    def forbidden(*_args: Any, **_kwargs: Any) -> None:
        raise AssertionError("process started")

    monkeypatch.setattr(claude, "run_streaming", forbidden)
    with pytest.raises(BudgetStop):
        claude.execute(FIX_CALC, "r", budget=budget, state=tmp_path)


def test_a_limit_message_during_a_run_stops_claude_permanently(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    budget = opened_budget(tmp_path, tmp_path)
    run = finished(SAMPLE)
    text = json.dumps({"type": "rate_limit_event", "rate_limit_info": {"status": "rejected"}})
    limited = type(run)(
        (*run.lines, type(run.lines[0])(1, text)), "", 0, False, run.started_us, run.ended_us
    )
    monkeypatch.setattr(claude, "version", lambda: "1")
    monkeypatch.setattr(claude, "run_streaming", lambda *_args, **_kwargs: limited)
    with pytest.raises(RunRejected, match="rejected"):
        claude.execute(FIX_CALC, "r", budget=budget, state=tmp_path)
    assert budget.stopped("claude") is not None
    assert budget.used(HAIKU) == 1


def plain_run(*lines: str, stderr: str = "", returncode: int = 1) -> Finished:
    return Finished(tuple(Line(1, line) for line in lines), stderr, returncode, False, 1, 2)


@pytest.mark.parametrize(
    "run",
    [
        plain_run("You've hit your limit"),
        plain_run("You've hit your limit", stderr="rate limit reached"),
        plain_run('{"type": "system", "subtype": "init"}', "usage limit reached"),
        plain_run(stderr="usage limit reached"),
    ],
)
def test_a_limit_printed_as_plain_text_stops_claude(
    run: Finished, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    budget = opened_budget(tmp_path, tmp_path)
    monkeypatch.setattr(claude, "version", lambda: "1")
    monkeypatch.setattr(claude, "run_streaming", lambda *_args, **_kwargs: run)
    with pytest.raises(RunRejected, match="names a limit"):
        claude.execute(FIX_CALC, "r", budget=budget, state=tmp_path)
    assert budget.stopped("claude") is not None
    assert budget.summary()["stops"][0]["provider"] == "claude"


def test_a_model_writing_about_limits_stops_nothing() -> None:
    assert claude.plain_limit(('{"text": "the rate limit of the API"}',)) is None


def test_a_cli_that_dies_on_its_arguments_is_not_a_failed_guard(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    budget = opened_budget(tmp_path, tmp_path)
    run = plain_run(stderr="Error: --json-schema is not a valid JSON Schema")
    monkeypatch.setattr(claude, "version", lambda: "1")
    monkeypatch.setattr(claude, "run_streaming", lambda *_args, **_kwargs: run)
    with pytest.raises(RunRejected, match="exited with rc=1 before its stream started"):
        claude.execute(FIX_CALC, "r", budget=budget, state=tmp_path)
    assert budget.stopped("claude") is None


def test_paid_overage_stops_claude_although_the_status_is_allowed() -> None:
    event = {
        "type": "rate_limit_event",
        "rate_limit_info": {"status": "allowed", "isUsingOverage": True},
    }
    assert claude.limit_message([event], "") == "rate_limit_event is using paid overage"


def test_claude_gets_the_system_prompt_no_tools_and_the_schema() -> None:
    scenario = Scenario(
        "b", "p", {}, tools=(), writes=False, max_turns=3, system="Be brief.", output_schema=SCHEMA
    )
    argv = claude.arguments(scenario)
    assert argv[argv.index("--system-prompt") + 1] == "Be brief."
    assert argv[argv.index("--tools") + 1] == ""
    assert json.loads(argv[argv.index("--json-schema") + 1]) == SCHEMA
    assert "--allowedTools" not in argv


def test_a_scenario_without_those_fields_keeps_the_default_arguments() -> None:
    argv = claude.arguments(Scenario("b", "p", {}))
    assert "--json-schema" not in argv
    assert claude.SYSTEM_PROMPT in argv
