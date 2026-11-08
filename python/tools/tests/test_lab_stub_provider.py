"""The scripted conversation of the lab's stub provider, and how the lab starts an app."""

from __future__ import annotations

import importlib
import json
import sys
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any

import pytest

LAB = Path(__file__).resolve().parents[2] / "lab"
sys.path.insert(0, str(LAB))
runner = importlib.import_module("orrery_lab.runner")
stub_provider = importlib.import_module("orrery_lab.stub_provider")
StubProvider = stub_provider.StubProvider

TOOLS = [
    {"type": "function", "function": {"name": name}}
    for name in (stub_provider.LOOKUP_TOOL, stub_provider.OUTPUT_TOOL)
]


def request(history: list[str]) -> dict[str, Any]:
    return {
        "model": "stub",
        "tools": TOOLS,
        "messages": [{"role": role, "content": ""} for role in history],
    }


def call(reply: dict[str, Any]) -> tuple[str, dict[str, Any]]:
    function = reply["choices"][0]["message"]["tool_calls"][0]["function"]
    return function["name"], json.loads(function["arguments"])


def post(url: str, body: dict[str, Any]) -> Any:
    return urllib.request.urlopen(
        urllib.request.Request(
            url + "/chat/completions",
            data=json.dumps(body).encode(),
            headers={"content-type": "application/json"},
        ),
        timeout=10,
    )


@pytest.mark.parametrize(
    ("history", "expected"),
    [
        (["user"], ("lookup_order", {"order_id": 42})),
        (["user", "assistant", "tool"], ("final_result", {"status": 42})),
        (
            ["user", "assistant", "tool", "assistant", "tool"],
            ("final_result", {"status": "shipped"}),
        ),
    ],
)
def test_the_history_chooses_the_step(
    history: list[str], expected: tuple[str, dict[str, Any]]
) -> None:
    assert call(stub_provider.scripted_reply(request(history), 42, "shipped")) == expected


def test_the_refused_output_is_not_what_the_app_wants() -> None:
    _, refused = stub_provider.scripted_call(1, 42, "shipped")
    _, accepted = stub_provider.scripted_call(2, 42, "shipped")
    assert not isinstance(refused["status"], str)
    assert accepted == {"status": "shipped"}


def test_a_request_past_the_script_is_refused() -> None:
    history = ["user", *["assistant", "tool"] * stub_provider.STEPS]
    with pytest.raises(ValueError, match="3 steps"):
        stub_provider.scripted_reply(request(history), 42, "shipped")


def test_a_request_without_the_tools_is_refused() -> None:
    with pytest.raises(ValueError, match="offers"):
        stub_provider.scripted_reply({**request(["user"]), "tools": []}, 42, "shipped")


@pytest.mark.parametrize("step", range(stub_provider.STEPS))
def test_usage_has_a_real_shape_with_nonzero_details(step: int) -> None:
    usage = stub_provider.usage(step)
    assert usage["total_tokens"] == usage["prompt_tokens"] + usage["completion_tokens"]
    prompt, completion = usage["prompt_tokens_details"], usage["completion_tokens_details"]
    assert 0 < prompt["cached_tokens"] < usage["prompt_tokens"]
    assert prompt["audio_tokens"] > 0
    assert 0 < completion["reasoning_tokens"] < usage["completion_tokens"]
    assert completion["audio_tokens"] > 0


def test_the_server_records_what_it_answers() -> None:
    with StubProvider(42, "shipped") as stub, post(stub.url, request(["user"])) as response:
        reply = json.load(response)
    assert call(reply)[0] == "lookup_order"
    assert stub.requests == [request(["user"])]
    assert stub.calls == [{"usage": stub_provider.usage(0)}]


def test_the_server_answers_a_broken_script_with_an_error() -> None:
    with StubProvider(42, "shipped") as stub, pytest.raises(urllib.error.HTTPError) as caught:
        post(stub.url, {**request(["user"]), "tools": []})
    assert caught.value.code == 400
    assert json.load(caught.value)["error"]["type"] == "stub_script"
    assert stub.calls == []


def test_an_app_child_gets_no_key_and_no_inherited_tracing_settings(tmp_path: Path) -> None:
    source = {
        "PATH": "/bin",
        "OPENAI_API_KEY": "fake",
        "ANTHROPIC_API_KEY": "fake",
        "OPENROUTER_API_KEY": "fake",
        "LANGSMITH_ENDPOINT": "http://example.invalid",
        "LANGCHAIN_TRACING_V2": "true",
        "OTEL_EXPORTER_OTLP_ENDPOINT": "http://example.invalid",
    }
    environment = runner.app_environment(
        source,
        gateway="http://127.0.0.1:1/v1",
        model="stub",
        case=4,
        result=tmp_path / "result.json",
        crewai_storage=tmp_path / "crewai",
    )
    assert environment["PATH"] == "/bin"
    assert environment["ORRERY_LAB_GATEWAY"] == "http://127.0.0.1:1/v1"
    assert environment["ORRERY_LAB_CASE"] == "1"
    assert environment["ORRERY_LAB_RESULT"] == str(tmp_path / "result.json")
    assert environment["PYTHONPATH"].split(":")[0] == str(LAB)
    assert environment["CREWAI_STORAGE_DIR"] == str(tmp_path / "crewai")
    assert not {name for name in environment if name.endswith("_API_KEY")}
    assert not {name for name in environment if name.startswith(("LANGSMITH_", "LANGCHAIN_"))}
    assert "OTEL_EXPORTER_OTLP_ENDPOINT" not in environment


def test_an_app_starts_in_its_own_locked_project() -> None:
    assert runner.app_command("vercel") == ["node", "js/lab/app.mjs"]
    command = runner.app_command("crewai")
    assert command[:4] == ["uv", "run", "--project", "python/lab/envs/crewai"]
    assert "--locked" in command
    assert command[-3:] == ["-m", "orrery_lab.run_app", "crewai"]
    assert runner.app_command("langchain")[3] == "python/lab"
