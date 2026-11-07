"""The chat bridge, offline: real samples stand in for a CLI run, the HTTP is real."""

import json
from collections.abc import Iterator
from dataclasses import replace
from pathlib import Path
from typing import Any

import httpx
import pytest

from orrery_reality import bridge, claude
from orrery_reality.budget import HAIKU, LUNA, Budget, BudgetStop
from orrery_reality.fixtures import SAMPLES, finished
from orrery_reality.scenario import Scenario
from orrery_reality.transcript import Completed, RunRejected
from orrery_reality.truth import claude_totals

TOKEN = "fake-bridge-key"
USER = {"role": "user", "content": "Is 2 + 2 equal to 5?"}
SCHEMA = {"type": "object", "properties": {"correct": {"type": "boolean"}}}


class Cli:
    """A stand-in for one guarded CLI run, which records what it was given."""

    def __init__(self, directory: Path) -> None:
        self.directory = directory
        self.calls: list[tuple[str, Scenario]] = []
        self.failure: Exception | None = None
        self.edit: dict[str, Any] = {}

    def __call__(
        self, model: str, scenario: Scenario, run_id: str, budget: Budget, timeout: float
    ) -> Completed:
        self.calls.append((model, scenario))
        if self.failure is not None:
            raise self.failure
        done = finished("claude-haiku-stream.jsonl")
        record = claude.parse(done, scenario.prompt, "2.1.291")
        if self.edit:
            record = type(record)(**{**record.__dict__, **self.edit})
        directory = self.directory / run_id
        directory.mkdir()
        return Completed(record, tuple(line.text for line in done.lines), directory, {}, directory)


@pytest.fixture
def cli(tmp_path: Path) -> Cli:
    return Cli(tmp_path)


@pytest.fixture
def server(tmp_path: Path, cli: Cli) -> Iterator[bridge.Bridge]:
    with bridge.serving(
        bridge.Bridge(0, TOKEN, Budget(tmp_path / "state", tmp_path), "t", cli)
    ) as running:
        (tmp_path / "state").mkdir(exist_ok=True)
        yield running


def post(server: bridge.Bridge, body: dict[str, Any], token: str = TOKEN) -> httpx.Response:
    return httpx.post(
        server.url + "/chat/completions",
        json=body,
        headers={"Authorization": f"Bearer {token}"},
        timeout=10,
        trust_env=False,
    )


def code(response: httpx.Response) -> str:
    return str(response.json()["error"]["code"])


def test_a_lone_user_message_reaches_the_cli_unchanged_with_no_tools() -> None:
    call = bridge.translate({"model": HAIKU, "messages": [USER]})
    assert call.scenario.prompt == USER["content"]
    assert call.scenario.tools == ()
    assert call.scenario.writes is False
    assert call.scenario.max_turns == 1
    assert call.scenario.system is None


def test_system_text_is_the_system_prompt_and_a_dialogue_keeps_its_roles() -> None:
    call = bridge.translate(
        {
            "model": LUNA,
            "messages": [
                {"role": "system", "content": "Be brief."},
                {"role": "developer", "content": "Be exact."},
                {"role": "user", "content": [{"type": "text", "text": "one"}]},
                {"role": "assistant", "content": "two"},
                {"role": "user", "content": "three"},
            ],
        }
    )
    assert call.scenario.system == "Be brief.\n\nBe exact."
    assert call.scenario.prompt == "[user]\none\n\n[assistant]\ntwo\n\n[user]\nthree"


def test_a_schema_goes_to_the_cli_and_gets_room_for_its_tool_turn() -> None:
    call = bridge.translate(
        {
            "model": HAIKU,
            "messages": [USER],
            "response_format": {"type": "json_schema", "json_schema": {"schema": SCHEMA}},
        }
    )
    assert call.scenario.output_schema == SCHEMA
    assert call.scenario.max_turns == 3


def test_parameters_a_cli_cannot_honor_are_listed_as_ignored() -> None:
    call = bridge.translate(
        {
            "model": HAIKU,
            "messages": [USER],
            "temperature": 0,
            "max_tokens": 5,
            "seed": 1,
            "response_format": {"type": "json_object"},
        }
    )
    assert call.ignored == ("max_tokens", "seed", "temperature", "response_format.json_object")


@pytest.mark.parametrize(
    ("body", "expected"),
    [
        ({"model": "gpt-4o-mini", "messages": [USER]}, "model_not_permitted"),
        ({"model": "gpt-5.6-terra", "messages": [USER]}, "model_not_permitted"),
        ({"messages": [USER]}, "model_not_permitted"),
        ({"model": HAIKU, "messages": []}, "invalid_messages"),
        ({"model": HAIKU, "messages": [{"role": "system", "content": "x"}]}, "invalid_messages"),
        ({"model": HAIKU, "messages": [{"role": "narrator", "content": "x"}]}, "invalid_messages"),
        ({"model": HAIKU, "messages": [USER], "n": 2}, "unsupported_n"),
        (
            {
                "model": HAIKU,
                "messages": [
                    {"role": "user", "content": [{"type": "image_url", "image_url": {}}]},
                ],
            },
            "unsupported_content",
        ),
        (
            {"model": HAIKU, "messages": [USER], "response_format": {"type": "json_schema"}},
            "unsupported_response_format",
        ),
    ],
)
def test_a_request_that_cannot_be_bridged_is_refused_before_any_run(
    server: bridge.Bridge, cli: Cli, body: dict[str, Any], expected: str
) -> None:
    response = post(server, body)
    assert response.status_code == 400
    assert code(response) == expected
    assert not cli.calls
    assert server.rows()[-1]["code"] == expected


@pytest.mark.parametrize(
    "extra",
    [
        {"tools": [{"type": "function", "function": {"name": "lookup_order"}}]},
        {"functions": [{"name": "lookup_order"}]},
        {"tool_choice": "required"},
    ],
)
def test_tool_definitions_are_refused_rather_than_faked(
    server: bridge.Bridge, cli: Cli, extra: dict[str, Any]
) -> None:
    response = post(server, {"model": HAIKU, "messages": [USER], **extra})
    assert response.status_code == 400
    assert code(response) == "tool_calling_unsupported"
    assert not cli.calls


@pytest.mark.parametrize(
    "message",
    [
        {"role": "tool", "tool_call_id": "a", "content": "x"},
        {"role": "assistant", "content": "", "tool_calls": [{"id": "a"}]},
    ],
)
def test_a_tool_turn_in_the_history_is_refused(
    server: bridge.Bridge, cli: Cli, message: dict[str, Any]
) -> None:
    response = post(server, {"model": HAIKU, "messages": [USER, message]})
    assert code(response) == "tool_calling_unsupported"
    assert not cli.calls


def test_an_answer_carries_the_clis_own_text_and_terminal_totals(
    server: bridge.Bridge, cli: Cli
) -> None:
    response = post(server, {"model": HAIKU, "messages": [USER], "temperature": 0})
    assert response.status_code == 200
    body = response.json()
    stream = (SAMPLES / "claude-haiku-stream.jsonl").read_text().splitlines()
    totals = claude_totals(tuple(stream))
    assert body["model"] == HAIKU
    assert body["choices"][0]["message"]["content"] == totals.final_text
    assert body["usage"]["prompt_tokens"] == totals.prompt_tokens
    assert body["usage"]["completion_tokens"] == totals.output_tokens
    assert body["usage"]["total_tokens"] == totals.prompt_tokens + totals.output_tokens
    assert body["usage"]["prompt_tokens_details"]["cached_tokens"] == totals.cache_read_tokens
    [row] = server.rows()
    assert row["status"] == 200
    assert row["usage"] == body["usage"]
    assert row["cli_version"] == "2.1.291"
    assert row["ignored"] == ["temperature"]
    assert row["messages_sha256"] == bridge.digest([USER])
    assert (cli.directory / row["run"] / "bridge-response.json").is_file()


def test_a_run_without_model_calls_reports_no_usage_at_all(server: bridge.Bridge, cli: Cli) -> None:
    cli.edit = {"model_calls": ()}
    body = post(server, {"model": HAIKU, "messages": [USER]}).json()
    assert "usage" not in body
    assert server.rows()[-1]["usage"] is None


def test_stop_cuts_the_finished_text(server: bridge.Bridge, cli: Cli) -> None:
    cli.edit = {"final_text": "Thought: done\nObservation: invented"}
    body = post(server, {"model": HAIKU, "messages": [USER], "stop": ["\nObservation:"]}).json()
    assert body["choices"][0]["message"]["content"] == "Thought: done"


def test_a_stream_is_the_finished_answer_then_usage_then_done(server: bridge.Bridge) -> None:
    response = post(server, {"model": HAIKU, "messages": [USER], "stream": True})
    assert response.headers["content-type"] == "text/event-stream"
    events = [line[6:] for line in response.text.splitlines() if line.startswith("data: ")]
    assert events[-1] == "[DONE]"
    content, finish, usage = (json.loads(event) for event in events[:-1])
    assert content["object"] == "chat.completion.chunk"
    assert content["choices"][0]["delta"]["role"] == "assistant"
    assert content["choices"][0]["delta"]["content"]
    assert finish["choices"][0]["finish_reason"] == "stop"
    assert usage["choices"] == []
    assert usage["usage"]["prompt_tokens"] > 0


@pytest.mark.parametrize(
    ("failure", "expected"),
    [
        (BudgetStop("claude-haiku-5-5 used its 300 runs"), "budget_stop"),
        (RunRejected("init apiKeySource is 'x', not 'none'"), "run_rejected"),
    ],
)
def test_a_guard_refusal_is_a_status_orrery_does_not_retry(
    server: bridge.Bridge, cli: Cli, failure: Exception, expected: str
) -> None:
    cli.failure = failure
    response = post(server, {"model": HAIKU, "messages": [USER]})
    assert response.status_code == 403
    assert code(response) == expected


def test_a_failed_or_empty_run_is_an_error_and_never_an_answer(
    server: bridge.Bridge, cli: Cli
) -> None:
    cli.edit = {"error": "turn failed"}
    assert code(post(server, {"model": HAIKU, "messages": [USER]})) == "cli_error"
    cli.edit = {"final_text": ""}
    response = post(server, {"model": HAIKU, "messages": [USER]})
    assert response.status_code == 502
    assert code(response) == "cli_no_answer"


def test_a_defect_is_reported_by_type_without_its_text(server: bridge.Bridge, cli: Cli) -> None:
    cli.failure = KeyError("a prompt could be quoted here")
    response = post(server, {"model": HAIKU, "messages": [USER]})
    assert response.status_code == 500
    assert "prompt" not in response.text
    assert server.rows()[-1]["code"] == "KeyError"


def test_an_outage_answers_503_without_starting_a_run_then_ends(
    server: bridge.Bridge, cli: Cli
) -> None:
    server.outages = 1
    first = post(server, {"model": HAIKU, "messages": [USER]})
    assert first.status_code == 503
    assert not cli.calls
    assert post(server, {"model": HAIKU, "messages": [USER]}).status_code == 200


def test_a_route_the_bridge_does_not_serve_is_recorded(server: bridge.Bridge, cli: Cli) -> None:
    response = httpx.post(
        server.url + "/responses",
        json={"model": HAIKU, "input": "x"},
        headers={"Authorization": f"Bearer {TOKEN}"},
        trust_env=False,
    )
    assert response.status_code == 404
    assert not cli.calls
    assert server.rows()[-1]["path"] == "/v1/responses"


def test_only_the_dummy_key_can_spend_a_run(server: bridge.Bridge, cli: Cli) -> None:
    response = post(server, {"model": HAIKU, "messages": [USER]}, token="other")
    assert response.status_code == 401
    assert not cli.calls


def test_models_lists_exactly_the_permitted_ones(server: bridge.Bridge) -> None:
    response = httpx.get(
        server.url + "/models", headers={"Authorization": f"Bearer {TOKEN}"}, trust_env=False
    )
    assert {row["id"] for row in response.json()["data"]} == {
        "claude-haiku-5-5",
        "gpt-6-luna",
        "gpt-6.1-terra",
    }


def test_a_judge_that_reached_outside_its_box_is_on_the_ledger(
    server: bridge.Bridge, cli: Cli
) -> None:
    done = claude.parse(finished("claude-haiku-stream.jsonl"), "p", "v")
    tool = replace(done.tool_calls[0], arguments={"command": "rg --files /elsewhere"})
    cli.edit = {"tool_calls": (tool,)}
    answer = httpx.post(
        server.url + "/chat/completions",
        json={"model": HAIKU, "messages": [USER]},
        headers={"Authorization": f"Bearer {TOKEN}"},
    )
    assert answer.status_code == 200
    row = server.rows()[-1]
    assert row["tool_calls"] == [tool.name]
    assert row["outside_sandbox"] == [tool.call_id]


def test_the_server_listens_on_loopback_only(server: bridge.Bridge) -> None:
    assert server.server_address[0] == "127.0.0.1"


def test_a_restarted_bridge_does_not_reuse_a_runs_directory(tmp_path: Path, cli: Cli) -> None:
    budget = Budget(tmp_path / "state", tmp_path)
    (budget.directory / "runs" / "bridge-t-0001").mkdir(parents=True)
    (budget.directory / "runs" / "bridge-t-0002").mkdir()
    restarted = bridge.Bridge(0, TOKEN, budget, "t", cli)
    try:
        assert next(restarted.sequence) == 3
    finally:
        restarted.server_close()
