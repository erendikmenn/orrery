"""The command, and what it reads from orrery (over a transport of the test)."""

from __future__ import annotations

import io
import json
import sys
from collections.abc import Callable, Iterator
from pathlib import Path
from typing import Any

import httpx
import langsmith
import pytest
from langsmith import traceable

import orrery_replay
from orrery_replay import ReplayError, _hook, _record, _session
from orrery_replay.__main__ import FAILED, REFUSED, STOPPED, main

AGENT = """
from langsmith import traceable

RAN = []


@traceable(run_type="tool")
def look(where: str) -> str:
    RAN.append(where)
    return "here"


@traceable(run_type="tool")
def erase(what: str) -> str:
    RAN.append(what)
    if what == "nothing":
        raise ValueError("nothing to erase")
    return f"erased {what}"


@traceable
def run(where: str) -> str:
    return erase(look(where))


def plain(other: str) -> str:
    return other


number = 1
"""


@pytest.fixture
def orrery(
    lab: Any, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> Iterator[Callable[..., None]]:
    """An orrery that holds one replay of the agent in ``shop.py``."""
    (tmp_path / "shop.py").write_text(AGENT)
    monkeypatch.chdir(tmp_path)
    monkeypatch.syspath_prepend(str(tmp_path))
    monkeypatch.setattr(langsmith, "Client", lambda: lab.new)
    monkeypatch.setattr(_hook, "_closed", False)
    monkeypatch.setenv("LANGSMITH_TRACING", "false")
    import shop  # type: ignore[import-not-found]

    lab.record(shop.run, "left")
    shop.RAN.clear()
    recording: list[_record.Recording] = []
    monkeypatch.setattr(_record, "read", lambda client, replay_id: recording[-1])

    def holds(step: str, **edit: Any) -> None:
        recording.append(lab.recording(step, **edit))
        _hook._closed = False

    yield holds
    del sys.modules["shop"]


def test_the_command_runs_the_agent_and_says_what_runs_again(
    orrery: Callable[..., None], lab: Any, capsys: pytest.CaptureFixture[str]
) -> None:
    import shop

    orrery("look", outputs={"output": "there"})
    assert main(["replay-1", "shop:run", "--allow", "erase"]) == 0
    said = capsys.readouterr()
    assert said.out == "erased there\n"
    assert "the answer of look (tool) changed" in said.err
    assert "Code of run that no step traces runs again" in said.err
    assert "May run again: erase." in said.err
    assert "1 edited, 2 ran" in said.err
    assert shop.RAN == ["there"]
    # The process was for this replay only.
    with (
        pytest.raises(orrery_replay.Stopped, match="over"),
        langsmith.tracing_context(enabled=True, client=lab.new),
    ):
        shop.look("left")


def test_the_command_stops_without_a_yes_and_reports_an_agent_that_fails(
    orrery: Callable[..., None], capsys: pytest.CaptureFixture[str]
) -> None:
    import shop

    orrery("look", outputs={"output": "there"})
    assert main(["replay-1", "shop:run"]) == STOPPED
    assert "Stopped at erase: " in capsys.readouterr().err
    assert shop.RAN == []
    orrery("look", outputs={"output": "nothing"})
    assert main(["replay-1", "shop:run", "--allow", "erase"]) == FAILED
    said = capsys.readouterr()
    assert "ValueError: nothing to erase" in said.err
    assert "New trace: " in said.err
    assert said.out == ""


@pytest.mark.parametrize(
    ("agent", "said"),
    [
        ("shop", "write it as module:function"),
        ("shopp:run", "no module shopp here"),
        ("shop:walk", "has no function walk"),
        ("shop:number", "has no function number"),
        ("shop:plain", "cannot be called with what the trace recorded"),
    ],
)
def test_the_command_names_an_agent_it_cannot_call(
    orrery: Callable[..., None], capsys: pytest.CaptureFixture[str], agent: str, said: str
) -> None:
    orrery("look", outputs={"output": "there"})
    assert main(["replay-1", agent]) == REFUSED
    assert said in capsys.readouterr().err


class Terminal(io.StringIO):
    def isatty(self) -> bool:
        return True


@pytest.mark.parametrize(("typed", "runs"), [("y\n", True), ("\n", False), ("", False)])
def test_the_terminal_shows_the_call_and_takes_only_a_yes(
    monkeypatch: pytest.MonkeyPatch, typed: str, runs: bool
) -> None:
    shown = Terminal()
    monkeypatch.setattr(sys, "stdin", Terminal(typed))
    monkeypatch.setattr(sys, "stderr", shown)
    call = {"to": "ş@example.com\x1b[2J", "text": "x" * 9000}
    assert _session.ask_in_terminal("send_email", "tool", call) is runs
    text = shown.getvalue()
    assert "send_email (tool) wants to run with:" in text
    assert "ş@example.com" in text
    assert "\x1b" not in text
    assert "more characters" in text


def test_without_a_terminal_the_answer_is_no(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(sys, "stdin", io.StringIO("y\n"))
    assert _session.ask_in_terminal("send_email", "tool", {}) is False


# -- Reading from orrery ---------------------------------------------------


def served(
    monkeypatch: pytest.MonkeyPatch, answer: Callable[[httpx.Request], httpx.Response]
) -> None:
    real = httpx.Client

    def client(**kwargs: Any) -> httpx.Client:
        return real(**kwargs, transport=httpx.MockTransport(answer))

    monkeypatch.setattr(_record.httpx, "Client", client)


def test_the_replay_and_every_page_of_its_trace_are_read(
    lab: Any, monkeypatch: pytest.MonkeyPatch
) -> None:
    @traceable(run_type="tool")
    def look() -> str:
        return "here"

    @traceable
    def agent() -> str:
        return look()

    lab.record(agent)
    runs = list(lab.original.kept.values())
    replay = {
        "id": "replay-1",
        "trace_id": runs[0]["trace_id"],
        "run_id": lab.original.named("look")[0]["id"],
        "project_name": "app replays",
        "inputs": None,
        "outputs": {"output": "there"},
    }
    seen = []

    def answer(request: httpx.Request) -> httpx.Response:
        headers = request.headers
        assert headers["x-workspace-id"] == headers["x-tenant-id"] == workspace
        seen.append((request.method, request.url.path, headers.get("x-api-key")))
        if request.method == "GET":
            return httpx.Response(200, json=replay)
        body = json.loads(request.content)
        assert body["trace"] == replay["trace_id"]
        if "cursor" not in body:
            return httpx.Response(200, json={"runs": runs[:1], "cursors": {"next": "more"}})
        assert body["cursor"] == "more"
        return httpx.Response(200, json={"runs": runs[1:], "cursors": {"next": None}})

    served(monkeypatch, answer)
    workspace = "00000000-0000-4000-8000-000000000001"
    client = langsmith.Client(
        api_url="http://orrery.test/langsmith", api_key="key", workspace_id=workspace, info={}
    )
    recording = _record.read(client, "replay-1")
    assert [step.name for step in recording.steps] == ["agent", "look"]
    assert recording.outputs == {"output": "there"}
    assert seen == [
        ("GET", "/api/v1/replays/replay-1", "key"),
        ("POST", "/langsmith/runs/query", "key"),
        ("POST", "/langsmith/runs/query", "key"),
    ]
    replay["project_name"] = None
    with pytest.raises(ReplayError, match="was deleted"):
        _record.read(client, "replay-1")


@pytest.mark.parametrize(
    ("status", "said"),
    [(404, "no replay"), (400, "no replay"), (401, "LANGSMITH_API_KEY"), (503, "answered 503")],
)
def test_a_refusal_of_orrery_is_named(
    monkeypatch: pytest.MonkeyPatch, status: int, said: str
) -> None:
    served(monkeypatch, lambda request: httpx.Response(status))
    client = langsmith.Client(api_url="http://orrery.test/langsmith", api_key="key", info={})
    with pytest.raises(ReplayError, match=said) as refused:
        _record.read(client, "replay-1")
    assert "key" not in str(refused.value).replace("LANGSMITH_API_KEY", "")


def test_another_endpoint_than_orrerys_is_named() -> None:
    client = langsmith.Client(api_url="http://smith.test/api", api_key="key", info={})
    with pytest.raises(ReplayError, match="ends in /langsmith"):
        _record.read(client, "replay-1")


@pytest.mark.parametrize(
    ("change", "said"),
    [
        ({"extra": {"metadata": {}}}, "not recorded by LangSmith's @traceable"),
        ({"extra": {"metadata": {"ls_method": "trace"}}}, "with trace"),
        ({"outputs": None, "end_time": None}, "no recorded answer"),
        ({"run_type": "llm", "inputs": {"stream": True}}, "as a stream"),
        ({"run_type": "llm", "name": "ChatAnthropic"}, "Anthropic"),
        ({"run_type": "llm", "outputs": {"object": "response"}}, "Responses API"),
        ({"run_type": "llm", "outputs": {"object": "chat.completion"}}, "no chat completion"),
    ],
)
def test_a_step_the_trace_cannot_answer_is_named_before_anything_runs(
    lab: Any, change: dict[str, Any], said: str
) -> None:
    @traceable(run_type="tool")
    def first() -> str:
        return "a"

    @traceable(run_type="tool")
    def second() -> str:
        return "b"

    @traceable
    def agent() -> None:
        first()
        second()

    lab.record(agent)
    step = lab.original.named("first")[0]
    step.update(change)
    with pytest.raises(ReplayError, match=said):
        _record.check(lab.recording("second", outputs={"output": "x"}))
    # The same step after the edited one is not needed.
    if step["extra"]["metadata"].get("ls_method") == "traceable":
        _record.check(lab.recording("agent", inputs={}))
