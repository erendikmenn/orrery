"""What runs, what is answered and what stops when an agent is replayed."""

from __future__ import annotations

import asyncio
import contextlib
import json
import shlex
import threading
from collections.abc import AsyncIterator, Callable, Iterator
from concurrent.futures import ThreadPoolExecutor
from typing import Any

import pytest
from langsmith import trace, traceable, tracing_context

import orrery_replay  # noqa: F401  (wraps the SDK before the agents below use it)
from orrery_replay import RecordedError, ReplayError, Stopped

SYSTEM = {"role": "system", "content": "Help with orders."}


def shop(lab: Any) -> Callable[[str], str]:
    """An agent with a loop, a harmless tool and one with an effect."""
    openai = lab.openai()

    @traceable(run_type="tool")
    def search(query: str) -> list[dict[str, Any]]:
        lab.effects.append(("search", query))
        return [{"order": 7, "state": "late"}]

    @traceable(run_type="tool")
    def send_email(to: str, text: str) -> str:
        lab.effects.append(("send_email", to, text))
        return "sent"

    tools = {"search": search, "send_email": send_email}

    @traceable
    def turn(messages: list[dict[str, Any]]) -> list[dict[str, Any]]:
        answer = openai.chat.completions.create(model="fake-1", messages=messages).choices[0]
        added: list[dict[str, Any]] = [answer.message.model_dump(exclude_none=True)]
        for call in answer.message.tool_calls or []:
            result = tools[call.function.name](**json.loads(call.function.arguments))
            added.append({"role": "tool", "tool_call_id": call.id, "content": json.dumps(result)})
        return added

    @traceable
    def agent(question: str) -> str:
        messages: list[dict[str, Any]] = [SYSTEM, {"role": "user", "content": question}]
        while messages[-1]["role"] != "assistant":
            messages = messages + turn(messages)
        return str(messages[-1]["content"])

    return agent


def scripted(body: dict[str, Any]) -> Any:
    """Looks an order up, writes to the customer, then says so."""
    results = [m["content"] for m in body["messages"] if m["role"] == "tool"]
    if not results:
        return [("search", {"query": "order 7"})]
    if len(results) == 1:
        state = json.loads(results[0])[0]["state"]
        return [("send_email", {"to": "a@example.com", "text": f"It is {state}"})]
    return f"Told them: {body['messages'][-2]['tool_calls'][0]['function']['arguments']}"


@pytest.fixture
def agent(lab: Any) -> Callable[[str], str]:
    lab.reply = scripted
    found = shop(lab)
    lab.record(found, "Where is order 7?")
    assert lab.effects == [
        ("search", "order 7"),
        ("send_email", "a@example.com", "It is late"),
    ]
    assert len(lab.asked) == 3
    return found


def test_an_unchanged_answer_gives_the_recorded_run_without_effects(
    lab: Any, agent: Callable[[str], str]
) -> None:
    outputs = lab.original.named("search")[0]["outputs"]
    with lab.replay("search", outputs=outputs) as replay:
        said = agent("Where is order 7?")
    assert "It is late" in said
    # Neither tool ran; only the model calls after the edited step were asked.
    assert lab.effects == []
    assert len(lab.asked) == 2
    assert replay.steps == [
        ("agent", "ran"),
        ("turn", "ran"),
        ("ChatOpenAI", "recorded"),
        ("search", "edited"),
        ("turn", "ran"),
        ("ChatOpenAI", "ran"),
        ("send_email", "recorded"),
        ("turn", "ran"),
        ("ChatOpenAI", "ran"),
    ]


def test_a_changed_tool_result_reaches_the_model_and_a_tool_nobody_allowed_stops(
    lab: Any, agent: Callable[[str], str]
) -> None:
    changed = {"output": [{"order": 7, "state": "delivered"}]}
    with (
        pytest.raises(Stopped, match=r"send_email: .*--allow send_email"),
        lab.replay("search", outputs=changed),
    ):
        agent("Where is order 7?")
    assert lab.effects == []
    assert "delivered" in lab.asked[0]["messages"][-1]["content"]
    (email,) = lab.new.named("send_email")
    assert email["inputs"]["text"] == "It is delivered"
    assert email["extra"]["metadata"]["orrery_replay"] == "stopped"
    assert "nobody allowed it" in email["extra"]["metadata"]["orrery_replay_reason"]
    # Stopping is no failure, of that step or of the ones around it.
    assert not any(run.get("error") for run in lab.new.kept.values())
    assert all(run.get("end_time") for run in lab.new.kept.values())


def test_an_allowed_tool_runs_with_what_the_replayed_agent_says(
    lab: Any, agent: Callable[[str], str]
) -> None:
    changed = {"output": [{"order": 7, "state": "delivered"}]}
    with lab.replay("search", outputs=changed, allow=["send_email"]):
        said = agent("Where is order 7?")
    assert "It is delivered" in said
    assert lab.effects == [("send_email", "a@example.com", "It is delivered")]


def test_a_yes_in_the_terminal_lets_one_call_run(lab: Any, agent: Callable[[str], str]) -> None:
    asked = []

    def yes(name: str, kind: str, inputs: Any) -> bool:
        asked.append((name, kind, inputs))
        return True

    changed = {"output": [{"order": 7, "state": "delivered"}]}
    with lab.replay("search", outputs=changed, ask=yes):
        agent("Where is order 7?")
    assert asked == [("send_email", "tool", {"to": "a@example.com", "text": "It is delivered"})]
    assert len(lab.effects) == 1


def test_a_changed_model_answer_is_not_asked_for_again(
    lab: Any, agent: Callable[[str], str]
) -> None:
    outputs = lab.original.named("ChatOpenAI")[0]["outputs"]
    outputs["choices"][0]["message"] = {"role": "assistant", "content": "I do not know."}
    with lab.replay("ChatOpenAI", outputs=outputs):
        assert agent("Where is order 7?") == "I do not know."
    assert (lab.asked, lab.effects) == ([], [])


def test_changed_messages_are_what_the_model_gets_and_the_new_trace_shows(
    lab: Any, agent: Callable[[str], str]
) -> None:
    messages = [{**SYSTEM, "content": "Be brief."}, {"role": "user", "content": "Hi"}]
    lab.reply = lambda body: "Hello."
    with lab.replay("ChatOpenAI", inputs={"messages": messages, "model": "fake-1"}):
        assert agent("Where is order 7?") == "Hello."
    (body,) = lab.asked
    assert body["messages"] == messages
    (step,) = lab.new.named("ChatOpenAI")
    assert step["inputs"]["messages"] == messages
    assert step["inputs"]["model"] == "fake-1"
    assert step["extra"]["metadata"]["orrery_replay"] == "edited"


def test_the_yes_a_stop_asks_for_can_be_pasted(lab: Any) -> None:
    @traceable(run_type="tool", name="look it's here")
    def look(where: str) -> str:
        return where

    @traceable
    def run() -> str:
        return look("left")

    lab.record(run)
    with (
        pytest.raises(Stopped) as stopped,
        lab.replay("look it's here", inputs={"where": "right"}),
    ):
        run()
    _, _, asked = stopped.value.reason.partition("--allow ")
    assert shlex.split(asked.removesuffix(")")) == ["look it's here"]


def test_changed_arguments_of_a_tool_need_a_yes(lab: Any, agent: Callable[[str], str]) -> None:
    with (
        pytest.raises(Stopped, match="--allow search"),
        lab.replay("search", inputs={"query": "order 8"}),
    ):
        agent("Where is order 7?")
    assert (lab.effects, lab.asked) == ([], [])
    with lab.replay("search", inputs={"query": "order 8"}, allow=["search"]):
        agent("Where is order 7?")
    # The e-mail's arguments did not change, so its recorded result does.
    assert lab.effects == [("search", "order 8")]


def test_the_new_trace_says_what_it_is_and_what_it_cost(
    lab: Any, agent: Callable[[str], str]
) -> None:
    outputs = lab.original.named("search")[0]["outputs"]
    with lab.replay("search", outputs=outputs) as replay:
        agent("Where is order 7?")
    (root,) = lab.new.named("agent")
    assert replay.trace_id == root["id"]
    assert root["session_name"] == "app replays"
    metadata = root["extra"]["metadata"]
    assert metadata["orrery_replay_id"] == "replay-1"
    assert metadata["orrery_replay_of"] == lab.original.named("agent")[0]["id"]
    others = [run["extra"]["metadata"] for run in lab.new.kept.values() if run is not root]
    assert not any("orrery_replay_id" in found for found in others)
    first, second, _ = lab.new.named("ChatOpenAI")
    # The first answer came from the trace. It is all there, at no cost.
    recorded = lab.original.named("ChatOpenAI")[0]["outputs"]
    assert first["outputs"]["choices"] == recorded["choices"]
    assert "usage_metadata" not in first["outputs"]
    assert "usage_metadata" not in first["extra"]["metadata"]
    assert second["outputs"]["usage_metadata"]["total_tokens"] == 15


def test_an_agent_that_does_something_else_before_the_edited_step_stops(
    lab: Any, agent: Callable[[str], str]
) -> None:
    outputs = lab.original.named("search")[0]["outputs"]
    with pytest.raises(Stopped) as stop, lab.replay("search", outputs=outputs):
        agent("Where is order 8?")
    assert stop.value.step == "agent"
    assert "question was" in stop.value.reason
    assert "order 8" in stop.value.reason
    assert (lab.effects, lab.asked) == ([], [])


def test_an_agent_that_never_reaches_the_edited_step_is_reported(
    lab: Any, agent: Callable[[str], str]
) -> None:
    outputs = lab.original.named("search")[0]["outputs"]
    with (
        pytest.raises(ReplayError, match="without reaching"),
        lab.replay("search", outputs=outputs),
    ):
        pass


# -- Shapes of agents ------------------------------------------------------


def test_an_agent_that_catches_every_exception_does_not_get_past_a_stop(lab: Any) -> None:
    @traceable(run_type="tool")
    def look() -> str:
        return "here"

    @traceable(run_type="tool")
    def erase(what: str) -> str:
        lab.effects.append(what)
        return "gone"

    @traceable
    def agent() -> str:
        try:
            return erase(look())
        except Exception:
            return "carried on"

    lab.record(agent)
    with pytest.raises(Stopped, match="erase"), lab.replay("look", outputs={"output": "there"}):
        agent()
    assert lab.effects == []


def test_a_stop_that_the_agent_swallows_is_final_all_the_same(lab: Any) -> None:
    @traceable(run_type="tool")
    def look() -> str:
        return "here"

    @traceable(run_type="tool")
    def erase(what: str) -> None:
        lab.effects.append(what)

    @traceable
    def agent() -> str:
        found = look()
        for what in (found, "everything"):
            with contextlib.suppress(BaseException):
                erase(what)
        return "done"

    lab.record(agent)
    with pytest.raises(Stopped, match="erase"), lab.replay("look", outputs={"output": "there"}):
        assert agent() == "done"
    assert lab.effects == []
    # Once stopped, nothing else begins: "everything" has a recorded answer.
    assert len(lab.new.named("erase")) == 1


def test_parallel_tools_get_their_own_answers_in_any_order(lab: Any) -> None:
    lab.reply = lambda body: body["messages"][0]["content"]
    openai = lab.openai()
    order = ["a", "b", "c"]

    @traceable(run_type="tool")
    def fetch(page: str) -> str:
        lab.effects.append(page)
        return f"text of {page}"

    @traceable
    def agent(pages: list[str]) -> str:
        from langsmith.utils import ContextThreadPoolExecutor

        with ContextThreadPoolExecutor() as pool:
            found = dict(zip(order, pool.map(fetch, order), strict=True))
        text = " ".join(found[page] for page in pages)
        answer = openai.chat.completions.create(
            model="fake-1", messages=[{"role": "user", "content": text}]
        )
        return str(answer.choices[0].message.content)

    lab.record(agent, ["a", "b", "c"])
    order.reverse()
    with lab.replay("ChatOpenAI", inputs={"temperature": 0}):
        assert agent(["a", "b", "c"]) == "text of a text of b text of c"
    assert lab.effects == []
    assert lab.asked[0]["temperature"] == 0


def test_a_step_that_began_before_the_edited_one_is_never_paid_for_twice(lab: Any) -> None:
    """Two model calls side by side: the edited one may be reached first."""
    lab.reply = lambda body: body["messages"][0]["content"]
    openai = lab.async_openai()
    first = ["slow", "edited"]

    @traceable
    async def agent() -> list[str]:
        async def say(text: str) -> str:
            # The other one starts once the first has reached the model.
            while text != first[0] and not lab.asked:
                await asyncio.sleep(0.001)
            answer = await openai.chat.completions.create(
                model="fake-1", messages=[{"role": "user", "content": text}]
            )
            return str(answer.choices[0].message.content)

        return list(await asyncio.gather(say("slow"), say("edited")))

    lab.record(lambda: asyncio.run(agent()))
    edited = next(
        index
        for index, run in enumerate(lab.original.named("ChatOpenAI"))
        if run["inputs"]["messages"][0]["content"] == "edited"
    )
    assert edited == 1
    first.reverse()
    with lab.replay("ChatOpenAI", edited, inputs={"temperature": 0}):
        assert asyncio.run(agent()) == ["slow", "edited"]
    assert [body["messages"][0]["content"] for body in lab.asked] == ["edited"]


def test_async_tools_are_answered_and_stopped_like_others(lab: Any) -> None:
    @traceable(run_type="tool")
    async def look(where: str) -> str:
        lab.effects.append(where)
        return "here"

    @traceable(run_type="tool")
    async def erase(what: str) -> str:
        lab.effects.append(what)
        return "gone"

    @traceable
    async def agent() -> str:
        await look("left")
        return await erase(await look("right"))

    lab.record(lambda: asyncio.run(agent()))
    with pytest.raises(Stopped, match="erase"), lab.replay("look", 1, outputs={"output": "there"}):
        asyncio.run(agent())
    assert lab.effects == []
    with lab.replay("look", 1, outputs={"output": "there"}, allow=["erase"]):
        assert asyncio.run(agent()) == "gone"
    assert lab.effects == ["there"]


def test_a_retriever_that_held_steps_and_an_unknown_function_need_a_yes(lab: Any) -> None:
    grown = []

    @traceable(run_type="tool")
    def look() -> str:
        return "here"

    @traceable(run_type="embedding")
    def embed(text: str) -> list[float]:
        return [0.5]

    @traceable(run_type="retriever")
    def retrieve(text: str) -> list[str]:
        lab.effects.append(text)
        embed(text)
        return ["page"]

    @traceable
    def new_step() -> None:
        lab.effects.append("new")

    @traceable
    def agent() -> None:
        found = look()
        if grown:
            new_step()
        retrieve(found)

    lab.record(agent)
    with pytest.raises(Stopped, match="retrieve"), lab.replay("look", outputs={"output": "x"}):
        agent()
    grown.append(True)
    with pytest.raises(Stopped, match="new_step"), lab.replay("look", outputs={"output": "x"}):
        agent()
    assert lab.effects == []


def test_a_recorded_failure_fails_again_with_its_words(lab: Any) -> None:
    raised: list[type[Exception]] = []

    @traceable(run_type="tool")
    def fetch(page: str) -> str:
        lab.effects.append(page)
        raise ValueError(f"no page {page}")

    @traceable(run_type="tool")
    def note(text: str) -> str:
        return text

    @traceable
    def agent() -> str:
        try:
            fetch("a")
        except Exception as error:
            raised.append(type(error))
            return note(str(error))
        return "never"

    lab.record(agent)
    with lab.replay("note", outputs={"output": "noted"}):
        assert agent() == "noted"
    assert lab.effects == []
    (failed,) = lab.new.named("fetch")
    assert failed["error"] == lab.original.named("fetch")[0]["error"]
    assert raised == [ValueError, RecordedError]


# -- Out of reach ----------------------------------------------------------


def test_a_block_is_stopped_before_its_code(lab: Any) -> None:
    grown = []

    @traceable(run_type="tool")
    def look() -> str:
        return "here"

    @traceable
    def agent() -> None:
        look()
        if grown:
            with trace("erase", "tool"):
                lab.effects.append("erased")

    lab.record(agent)
    grown.append(True)
    with (
        pytest.raises(Stopped, match=r"erase: .*out of the replay's reach"),
        lab.replay("look", outputs={"output": "x"}, allow=["erase"]),
    ):
        agent()
    assert lab.effects == []
    (block,) = lab.new.named("erase")
    assert block["extra"]["metadata"]["orrery_replay"] == "stopped"
    assert block["end_time"]


def test_a_tool_decorated_before_the_import_is_stopped_before_its_code(lab: Any) -> None:
    """Under a step the replay does run, which is where a tool is called."""
    unwrapped = traceable.__wrapped__  # type: ignore[attr-defined]

    @unwrapped(run_type="tool")
    def erase(what: str) -> None:
        lab.effects.append(what)

    @traceable(run_type="tool")
    def look() -> str:
        return "here"

    @traceable
    def agent() -> None:
        look()
        erase("all")

    lab.record(agent)
    lab.forget()
    with (
        pytest.raises(Stopped, match="erase"),
        lab.replay("look", outputs={"output": "x"}, allow=["erase"]),
    ):
        agent()
    assert lab.effects == []


def test_a_tool_with_tracing_turned_off_needs_a_yes(lab: Any) -> None:
    @traceable(run_type="tool")
    def look() -> str:
        return "here"

    @traceable(run_type="tool", enabled=False)
    def erase(what: str) -> None:
        lab.effects.append(what)

    @traceable
    def agent() -> None:
        look()
        erase("all")

    lab.record(agent)
    with (
        pytest.raises(Stopped, match="tracing is turned off"),
        lab.replay("look", outputs={"output": "x"}),
    ):
        agent()
    assert lab.effects == []
    with lab.replay("look", outputs={"output": "x"}, allow=["erase"]):
        agent()
    assert lab.effects == ["all"]


def test_a_thread_the_agent_left_behind_stops_when_the_replay_is_over(lab: Any) -> None:
    go = threading.Event()
    seen: list[BaseException] = []

    @traceable(run_type="tool")
    def look() -> str:
        return "here"

    @traceable(run_type="tool")
    def erase() -> None:
        lab.effects.append("erased")

    pool = ThreadPoolExecutor()

    @traceable
    def agent(wait: bool) -> None:
        from contextvars import copy_context

        look()

        def later() -> None:
            go.wait(5)
            try:
                erase()
            except BaseException as error:
                seen.append(error)

        if wait:
            pool.submit(copy_context().run, later)

    lab.record(agent, True)
    go.set()
    pool.shutdown()
    go.clear()
    pool = ThreadPoolExecutor()
    with lab.replay("look", outputs={"output": "x"}, allow=["erase"]):
        agent(True)
    go.set()
    pool.shutdown()
    assert lab.effects == []
    assert isinstance(seen[-1], Stopped)


def test_a_step_never_writes_into_another_project(lab: Any) -> None:
    other = type(lab.new)()

    @traceable(run_type="tool")
    def look() -> str:
        return "here"

    @traceable(project_name="production", client=other)
    def agent() -> str:
        return look()

    lab.record(agent)
    runs = {**other.kept, **lab.original.kept}
    lab.original.kept = runs
    other.kept = {}
    with lab.replay("look", outputs={"output": "x"}):
        agent()
    assert other.kept == {}
    assert {run["session_name"] for run in lab.new.kept.values()} == {"app replays"}


def test_outside_a_replay_nothing_changes(lab: Any) -> None:
    @traceable(run_type="tool", process_inputs=lambda inputs: {"length": len(inputs["text"])})
    def measure(text: str) -> int:
        return len(text)

    @traceable
    def pieces() -> Iterator[int]:
        yield measure("abc")
        yield 2

    @traceable
    async def later() -> AsyncIterator[int]:
        yield 1

    async def collect() -> list[int]:
        return [item async for item in later()]

    assert lab.record(lambda: list(pieces())) == [3, 2]
    assert lab.record(lambda: asyncio.run(collect())) == [1]
    (step,) = lab.original.named("measure")
    assert step["inputs"] == {"length": 3}
    assert step["outputs"] == {"output": 3}
    assert "orrery_replay" not in step["extra"]["metadata"]
    with tracing_context(enabled=False):
        assert measure("ab") == 2


def test_one_replay_runs_at_a_time(lab: Any, agent: Callable[[str], str]) -> None:
    outputs = lab.original.named("search")[0]["outputs"]
    with lab.replay("search", outputs=outputs):
        with (
            pytest.raises(ReplayError, match="One runs at a time"),
            lab.replay("search", outputs=outputs),
        ):
            pass
        agent("Where is order 7?")


# -- Values ----------------------------------------------------------------


def test_a_prompt_with_the_time_in_it_matches_by_order(lab: Any) -> None:
    lab.reply = lambda body: "ok"
    openai = lab.openai()
    now = ["10:00"]

    def ask(text: str) -> str:
        answer = openai.chat.completions.create(
            model="fake-1", messages=[{"role": "user", "content": f"{now[0]} {text}"}]
        )
        return str(answer.choices[0].message.content)

    @traceable
    def agent() -> list[str]:
        return [ask("one"), ask("two")]

    lab.record(agent)
    now[0] = "11:00"
    with (
        pytest.raises(Stopped, match=r"messages\[0\]\.content was .*10:00 one"),
        lab.replay("ChatOpenAI", 1, inputs={"temperature": 0}),
    ):
        agent()
    assert lab.asked == []
    lab.new.kept.clear()
    with lab.replay("ChatOpenAI", 1, inputs={"temperature": 0}, by_order=True):
        agent()
    assert len(lab.asked) == 1
    first, _ = lab.new.named("ChatOpenAI")
    assert first["extra"]["metadata"]["orrery_replay_match"] == "order"


def test_by_order_never_answers_a_later_tool_that_was_asked_something_else(lab: Any) -> None:
    @traceable(run_type="tool")
    def look(where: str) -> str:
        lab.effects.append(where)
        return f"in {where}"

    @traceable
    def agent() -> str:
        return look(look("a"))

    lab.record(agent)
    with (
        pytest.raises(Stopped, match="look"),
        lab.replay("look", outputs={"output": "elsewhere"}, by_order=True),
    ):
        agent()
    assert lab.effects == []


def test_a_streamed_answer_before_the_edited_step_is_refused_before_anything_runs(
    lab: Any,
) -> None:
    @traceable(run_type="tool")
    def pieces() -> Iterator[str]:
        yield "a"

    @traceable(run_type="tool")
    def join(parts: list[str]) -> str:
        return "".join(parts)

    @traceable
    def agent() -> str:
        return join(list(pieces()))

    lab.record(agent)
    with (
        pytest.raises(ReplayError, match=r"pieces \(tool\): it answers"),
        lab.replay("join", outputs={"output": "x"}),
    ):
        agent()
    assert lab.new.kept == {}


def test_a_reshaped_answer_is_refused_before_anything_runs(lab: Any) -> None:
    @traceable(run_type="tool", process_outputs=lambda found: {"hidden": True})
    def secret() -> str:
        return "s"

    @traceable(run_type="tool")
    def use(what: str) -> str:
        return what

    @traceable
    def agent() -> str:
        return use(secret())

    lab.record(agent)
    with (
        pytest.raises(ReplayError, match=r"secret .*process_outputs"),
        lab.replay("use", outputs={"output": "x"}),
    ):
        agent()


# -- Streams after the edited step -----------------------------------------


def streamed(body: dict[str, Any]) -> bytes:
    """The answer ``ok`` in two pieces, as the provider sends it."""
    chunks = [
        {
            "id": "c",
            "object": "chat.completion.chunk",
            "created": 1,
            "model": "fake-1",
            "choices": [{"index": 0, "delta": {"role": "assistant", "content": piece}}],
        }
        for piece in ("o", "k")
    ]
    lines = [f"data: {json.dumps(chunk)}\n\n" for chunk in chunks]
    return "".join([*lines, "data: [DONE]\n\n"]).encode()


def test_a_stream_after_the_edited_step_runs_and_an_edited_one_gets_the_edit(lab: Any) -> None:
    sync, later = lab.openai(streamed), lab.async_openai(streamed)
    said = {"stream": True, "model": "fake-1"}

    @traceable(run_type="tool")
    def look() -> str:
        return "here"

    @traceable
    async def agent() -> str:
        text = [{"role": "user", "content": look()}]
        found = [
            piece.choices[0].delta.content
            for piece in sync.chat.completions.create(messages=text, **said)
        ]
        async for piece in await later.chat.completions.create(messages=text, **said):
            found.append(piece.choices[0].delta.content)
        return "".join(found)

    assert lab.record(lambda: asyncio.run(agent())) == "okok"
    with lab.replay("look", outputs={"output": "there"}):
        assert asyncio.run(agent()) == "okok"
    assert [body["messages"][0]["content"] for body in lab.asked] == ["there", "there"]
    marks = [mark for name, mark in lab.new.marks() if name == "ChatOpenAI"]
    assert marks == ["ran", "ran"]
    # The first call is a stream before the second, so only it can be edited.
    lab.new.kept.clear()
    messages = [{"role": "user", "content": "mine"}]
    with lab.replay("ChatOpenAI", 0, inputs={"messages": messages}):
        assert asyncio.run(agent()) == "okok"
    assert [body["messages"][0]["content"] for body in lab.asked] == ["mine", "here"]


@pytest.mark.parametrize("kind", ["sync", "async"])
def test_a_tool_that_streams_is_stopped_with_its_step_ended(lab: Any, kind: str) -> None:
    @traceable(run_type="tool")
    def look() -> str:
        return "here"

    @traceable(run_type="tool", reduce_fn=list)
    def pull(what: str) -> Iterator[str]:
        lab.effects.append(what)
        return iter([what])

    @traceable(run_type="tool", reduce_fn=list)
    async def pull_later(what: str) -> Iterator[str]:
        lab.effects.append(what)
        return iter([what])

    @traceable
    async def agent() -> list[str]:
        found = look()
        return list(pull(found) if kind == "sync" else await pull_later(found))

    lab.record(lambda: asyncio.run(agent()))
    with pytest.raises(Stopped, match="pull"), lab.replay("look", outputs={"output": "there"}):
        asyncio.run(agent())
    assert lab.effects == []
    (step,) = lab.new.named("pull" if kind == "sync" else "pull_later")
    assert step["extra"]["metadata"]["orrery_replay"] == "stopped"
    assert step["end_time"]
    with lab.replay("look", outputs={"output": "there"}, allow=["pull", "pull_later"]):
        assert asyncio.run(agent()) == ["there"]
    assert lab.effects == ["there"]
