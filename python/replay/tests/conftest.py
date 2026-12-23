"""An agent recorded and replayed without orrery: what a step sends is kept here."""

from __future__ import annotations

import json
from collections.abc import Callable, Collection, Iterator
from contextlib import contextmanager
from typing import Any

import httpx
import langsmith
import pytest
from langsmith import tracing_context
from langsmith.wrappers import wrap_openai
from openai import AsyncOpenAI, OpenAI

import orrery_replay
from orrery_replay import _record, _replay, _session, _values


class Kept(langsmith.Client):
    """A client that keeps each run, merged as orrery merges its events."""

    def __init__(self) -> None:
        super().__init__(
            api_url="http://127.0.0.1:1", api_key="none", auto_batch_tracing=False, info={}
        )
        self.kept: dict[str, dict[str, Any]] = {}

    def create_run(self, name: str, inputs: Any, run_type: Any, **kwargs: Any) -> None:
        self._keep(kwargs["id"], {**kwargs, "name": name, "inputs": inputs, "run_type": run_type})

    def update_run(self, run_id: Any, **kwargs: Any) -> None:
        self._keep(run_id, kwargs)

    def _keep(self, run_id: Any, fields: dict[str, Any]) -> None:
        run = self.kept.setdefault(str(run_id), {"id": str(run_id)})
        sent = {k: v for k, v in fields.items() if v is not None and k != "id"}
        if not sent.get("outputs") and not sent.get("end_time"):
            sent.pop("outputs", None)
        run.update(_values.as_json(sent))

    def named(self, name: str) -> list[dict[str, Any]]:
        runs = sorted(self.kept.values(), key=lambda run: run["dotted_order"].split(".")[-1])
        return [run for run in runs if run["name"] == name]

    def marks(self) -> list[tuple[str, str]]:
        runs = sorted(self.kept.values(), key=lambda run: run["dotted_order"].split(".")[-1])
        return [(run["name"], run["extra"]["metadata"].get("orrery_replay")) for run in runs]


class Lab:
    """Records an agent once, then replays it from an edited step."""

    def __init__(self) -> None:
        self.original = Kept()
        self.new = Kept()
        # Requests that reached the model, and the calls of tools with effects.
        self.asked: list[dict[str, Any]] = []
        self.effects: list[Any] = []
        self.reply: Callable[[dict[str, Any]], Any] = lambda body: "ok"

    def record(self, agent: Callable[..., Any], *args: Any, **kwargs: Any) -> Any:
        with tracing_context(enabled=True, client=self.original, project_name="app"):
            return agent(*args, **kwargs)

    def forget(self) -> None:
        self.asked.clear()
        self.effects.clear()

    def recording(
        self,
        step: str,
        index: int = 0,
        *,
        inputs: dict[str, Any] | None = None,
        outputs: dict[str, Any] | None = None,
    ) -> _record.Recording:
        run = self.original.named(step)[index]
        return _record.record(
            {
                "id": "replay-1",
                "trace_id": run["trace_id"],
                "run_id": run["id"],
                "project_name": "app replays",
                "inputs": inputs,
                "outputs": outputs,
            },
            json.loads(json.dumps(list(self.original.kept.values()))),
        )

    @contextmanager
    def replay(
        self,
        step: str,
        index: int = 0,
        *,
        inputs: dict[str, Any] | None = None,
        outputs: dict[str, Any] | None = None,
        allow: Collection[str] = (),
        by_order: bool = False,
        ask: Callable[[str, str, Any], bool] | None = None,
    ) -> Iterator[orrery_replay.Replay]:
        self.forget()
        recording = self.recording(step, index, inputs=inputs, outputs=outputs)
        session = _session.Session(recording, self.new, allow, by_order, ask or _nobody)
        with _replay.run(session) as running:
            session.check_functions()
            yield running

    # -- The model -----------------------------------------------------------

    def _transport(self, stream: Callable[[dict[str, Any]], bytes] | None) -> httpx.MockTransport:
        def answer(request: httpx.Request) -> httpx.Response:
            body = json.loads(request.content)
            self.asked.append(body)
            if stream is not None:
                headers = {"content-type": "text/event-stream"}
                return httpx.Response(200, content=stream(body), headers=headers)
            return httpx.Response(200, json=completion(self.reply(body)))

        return httpx.MockTransport(answer)

    def openai(self, stream: Callable[[dict[str, Any]], bytes] | None = None) -> OpenAI:
        transport = self._transport(stream)
        return wrap_openai(
            OpenAI(api_key="none", http_client=httpx.Client(transport=transport), max_retries=0)
        )

    def async_openai(self, stream: Callable[[dict[str, Any]], bytes] | None = None) -> AsyncOpenAI:
        client = httpx.AsyncClient(transport=self._transport(stream))
        return wrap_openai(AsyncOpenAI(api_key="none", http_client=client, max_retries=0))


def _nobody(name: str, kind: str, inputs: Any) -> bool:
    return False


def completion(message: Any) -> dict[str, Any]:
    """A chat completion that says ``message``, or calls the tools it lists."""
    if isinstance(message, str):
        said: dict[str, Any] = {"role": "assistant", "content": message}
    else:
        said = {
            "role": "assistant",
            "content": None,
            "tool_calls": [
                {
                    "id": f"call_{index}",
                    "type": "function",
                    "function": {"name": name, "arguments": json.dumps(arguments)},
                }
                for index, (name, arguments) in enumerate(message)
            ],
        }
    return {
        "id": "chatcmpl-1",
        "object": "chat.completion",
        "created": 1,
        "model": "fake-1",
        "choices": [{"index": 0, "finish_reason": "stop", "message": said}],
        "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15},
    }


@pytest.fixture
def lab() -> Lab:
    return Lab()
