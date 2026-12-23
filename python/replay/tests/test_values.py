"""Recorded JSON back into what the agent's functions take and return."""

from __future__ import annotations

import dataclasses
import datetime
from typing import Any, TypedDict

import pytest
from openai import OpenAI
from pydantic import BaseModel

from orrery_replay import RecordedError
from orrery_replay._errors import CannotGiveBack
from orrery_replay._values import (
    answer,
    bind,
    call_with,
    changed,
    chat_completion,
    difference,
    is_openai_chat,
    printable,
    without_usage,
)


@dataclasses.dataclass
class Hit:
    title: str
    at: datetime.date


class Page(BaseModel):
    hits: list[Hit]


class Row(TypedDict):
    output: int


class Opaque:
    pass


def returning(annotation: Any) -> Any:
    def fn() -> Any: ...

    fn.__annotations__ = {"return": annotation}
    return fn


def bare():  # type: ignore[no-untyped-def]
    ...


@pytest.mark.parametrize(
    ("fn", "outputs", "expected"),
    [
        # Without an annotation the agent gets the JSON, unwrapped.
        (bare, {"output": [1, 2]}, [1, 2]),
        (bare, {"a": 1, "output": 2}, {"a": 1, "output": 2}),
        (returning(Any), {"output": None}, None),
        (returning(None), {"output": None}, None),
        (returning(tuple[int, ...]), {"output": [1, 2]}, (1, 2)),
        (returning(str | None), {"output": "x"}, "x"),
        (
            returning(Hit),
            {"output": {"title": "a", "at": "2026-12-23"}},
            Hit("a", datetime.date(2026, 12, 23)),
        ),
        (
            returning(Page),
            {"hits": [{"title": "a", "at": "2026-12-23"}]},
            Page(hits=[Hit("a", datetime.date(2026, 12, 23))]),
        ),
        # The SDK records a dictionary as it is, also one with this only key.
        (returning(dict[str, int]), {"output": 1}, {"output": 1}),
        (returning(Row), {"output": 1}, {"output": 1}),
        (returning(dict[str, int] | None), {"output": None}, None),
        (returning(dict[str, int] | None), {"a": 1}, {"a": 1}),
    ],
)
def test_an_answer_comes_back_as_the_function_returned_it(
    fn: Any, outputs: dict[str, Any], expected: Any
) -> None:
    found = answer(fn, outputs)
    assert found == expected
    assert type(found) is type(expected)


@pytest.mark.parametrize(
    ("fn", "outputs"),
    [
        (returning(int), {"output": "many"}),
        (returning(Opaque), {"output": "<Opaque object at 0x1>"}),
        (returning("Missing"), {"output": 1}),
    ],
)
def test_an_answer_that_does_not_fit_is_refused(fn: Any, outputs: dict[str, Any]) -> None:
    with pytest.raises(CannotGiveBack):
        answer(fn, outputs)


def test_a_chat_completion_comes_back_with_its_usage() -> None:
    recorded = {
        "id": "c",
        "object": "chat.completion",
        "created": 1,
        "model": "m",
        "choices": [
            {"index": 0, "finish_reason": "stop", "message": {"role": "assistant", "content": "a"}}
        ],
        "usage_metadata": {"input_tokens": 3, "output_tokens": 2, "total_tokens": 5},
    }
    found = chat_completion(recorded)
    assert found.choices[0].message.content == "a"
    assert (found.usage.prompt_tokens, found.usage.completion_tokens) == (3, 2)
    # A provider that answers outside OpenAI's types is read as the client does.
    recorded["choices"][0]["finish_reason"] = "eos"  # type: ignore[index]
    assert chat_completion(recorded).choices[0].message.content == "a"
    with pytest.raises(CannotGiveBack):
        chat_completion({"object": "chat.completion", "choices": []})
    recorded["choices"][0]["message"]["parsed"] = {}  # type: ignore[index]
    with pytest.raises(CannotGiveBack, match="parse"):
        chat_completion(recorded)


def test_only_the_chat_call_of_the_openai_client_is_known() -> None:
    client = OpenAI(api_key="none")
    assert is_openai_chat(client.chat.completions.create)
    assert not is_openai_chat(client.completions.create)
    assert not is_openai_chat(client.chat.completions.parse)
    assert not is_openai_chat(client.responses.create)


def test_changed_arguments_replace_those_of_the_same_name() -> None:
    def fn(a: int, /, b: str = "b", *rest: int, c: Hit | None = None, **more: Any) -> None: ...

    hit = {"title": "t", "at": "2026-12-23"}
    args, kwargs = bind(fn, (1, "x", 2), {"d": 4}, {"b": "y", "c": hit, "e": 5})
    assert args == (1, "y", 2)
    assert kwargs == {"c": Hit("t", datetime.date(2026, 12, 23)), "d": 4, "e": 5}
    assert bind(fn, (1,), {}, {"a": 2, "rest": [3, 4]})[0] == (2,)
    with pytest.raises(CannotGiveBack, match="argument a"):
        bind(fn, (1,), {}, {"a": "many"})
    with pytest.raises(CannotGiveBack, match="no argument named z"):
        bind(lambda a: a, (1,), {}, {"z": 1})
    assert changed({"a": 1, "b": {"x": 1, "y": 2}}, {"a": 1.0, "b": {"y": 2, "x": 1}}) == {"a": 1.0}


def test_the_agent_is_called_with_its_own_defaults() -> None:
    client = Opaque()

    def agent(question: str, client: Any = client, limit: int = 3) -> None: ...

    recorded = {"question": "q", "client": repr(client), "limit": 5}
    # What was recorded for the client is no client: the default stays.
    assert call_with(agent, recorded) == (("q",), {"limit": 5})


def test_a_difference_names_the_first_place() -> None:
    before = {"messages": [{"role": "user", "content": "a"}], "model": "m"}
    after = {"messages": [{"role": "user", "content": "b"}], "model": "m"}
    assert difference(before, before) is None
    assert difference(before, after) == 'messages[0].content was "a", now "b"'
    assert difference({"a": 1}, {"b": 1}) == "a is gone"
    assert difference({}, {"b": 1}) == "b is new"
    assert difference({"a": [1]}, {"a": [1, 2]}) == "a has 2 items, not 1"
    assert difference({"a": 1}, {"a": 1.0}) == "a was 1, now 1.0"
    long = difference({"a": "x" * 500}, {"a": "\x1b[2J"})
    assert long is not None
    assert len(long) < 200
    assert "\x1b" not in long


def test_text_cannot_redraw_the_terminal() -> None:
    assert printable("açik öğe\n\x1b[2J\u202e\x9b") == "açik öğe\n\\u001b[2J\\u202e\\u009b"


def test_usage_is_left_out_of_what_an_answered_step_shows() -> None:
    outputs = {
        "text": "a",
        "usage_metadata": {"input_tokens": 1},
        "llm_output": {"token_usage": {"total_tokens": 1}, "model": "m"},
    }
    assert without_usage(outputs) == {"text": "a", "llm_output": {"model": "m"}}
    assert "usage_metadata" in outputs


@pytest.mark.parametrize(
    ("recorded", "said"),
    [
        ("ValueError('no page')\n\nTraceback (most recent call last):\n…", "no page"),
        ('ValueError("it\'s gone")', "it's gone"),
        ("KeyError('page')", "'page'"),
        ("HTTPError(404, 'gone')", "HTTPError(404, 'gone')"),
        ("the tool said no", "the tool said no"),
        ("Odd(__import__('os'))", "Odd(__import__('os'))"),
    ],
)
def test_a_recorded_failure_says_what_the_original_said(recorded: str, said: str) -> None:
    assert str(RecordedError(recorded)) == said
