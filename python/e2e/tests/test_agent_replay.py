"""An agent recorded into orrery and run again from an edited step
(``orrery-replay``, ADR 0045), each time in a process of its own.

The model is a server of this test, and the tools write what they did to a
file: what ran is counted there, not read from the marks of the new trace.
"""

from __future__ import annotations

import json
import subprocess
import sys
import threading
import time
from collections.abc import Iterator
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any

import pytest

from orrery_e2e import api
from orrery_e2e import langsmith as ls

pytestmark = pytest.mark.e2e

# Past the size at which orrery moves a payload to the blob store.
LONG = "ğ€ " * 40_000

AGENT = """
import json, os

from langsmith import traceable
from langsmith.wrappers import wrap_openai
from openai import OpenAI

openai = wrap_openai(OpenAI(base_url=os.environ["MODEL_URL"], api_key="none", max_retries=0))


def did(what):
    with open(os.environ["EFFECTS"], "a") as effects:
        effects.write(json.dumps(what) + "\\n")


@traceable(run_type="retriever")
def manual(topic: str) -> dict:
    did(["manual", topic])
    return {"topic": topic, "text": LONG_TEXT, "score": 1.0, "zeta": [1, 2.5e-7], "alpha": None}


@traceable(run_type="tool")
def search(query: str) -> list[dict]:
    did(["search", query])
    return [{"order": 7, "state": "late"}]


@traceable(run_type="tool")
def send_email(to: str, text: str) -> str:
    did(["send_email", to, text])
    return "sent"


TOOLS = {"search": search, "send_email": send_email}


@traceable
def turn(messages):
    said = openai.chat.completions.create(model="fake-1", messages=messages).choices[0].message
    added = [said.model_dump(exclude_none=True)]
    for call in said.tool_calls or []:
        result = TOOLS[call.function.name](**json.loads(call.function.arguments))
        added.append({"role": "tool", "tool_call_id": call.id, "content": json.dumps(result)})
    return added


@traceable
def run(question: str) -> str:
    known = manual("orders")
    messages = [{"role": "system", "content": known["text"]}]
    messages.append({"role": "user", "content": question})
    while messages[-1]["role"] != "assistant":
        messages = messages + turn(messages)
    return messages[-1]["content"]
""".replace("LONG_TEXT", repr(LONG))


class Model(ThreadingHTTPServer):
    """Looks the order up, writes to the customer, then says what it wrote."""

    def __init__(self) -> None:
        super().__init__(("127.0.0.1", 0), Answer)
        self.asked: list[dict[str, Any]] = []


class Answer(BaseHTTPRequestHandler):
    server: Model

    def do_POST(self) -> None:
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.server.asked.append(body)
        found = [json.loads(m["content"]) for m in body["messages"] if m["role"] == "tool"]
        said: dict[str, Any] = {"role": "assistant", "content": None}
        if not found:
            said["tool_calls"] = [called("search", query="order 7")]
        elif len(found) == 1:
            text = f"Your order is {found[0][0]['state']}"
            said["tool_calls"] = [called("send_email", to="a@example.com", text=text)]
        else:
            said["content"] = body["messages"][-2]["tool_calls"][0]["function"]["arguments"]
        answer = json.dumps(
            {
                "id": "chatcmpl-1",
                "object": "chat.completion",
                "created": 1,
                "model": "fake-1",
                "choices": [{"index": 0, "finish_reason": "stop", "message": said}],
                "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15},
            }
        ).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(answer)))
        self.end_headers()
        self.wfile.write(answer)

    def log_message(self, *args: object) -> None:
        pass


def called(name: str, **arguments: Any) -> dict[str, Any]:
    function = {"name": name, "arguments": json.dumps(arguments)}
    return {"id": f"call_{name}", "type": "function", "function": function}


@pytest.fixture
def model() -> Iterator[Model]:
    server = Model()
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    yield server
    server.shutdown()
    server.server_close()
    thread.join()


class Shop:
    """The agent's own folder and environment, recorded once into ``endpoint``."""

    def __init__(self, endpoint: str, key: str | None, model: Model, folder: Path) -> None:
        self.endpoint, self.key, self.model, self.folder = endpoint, key, model, folder
        self.project = ls.unique_project("replay")
        self.effects = folder / "effects.jsonl"
        (folder / "shop.py").write_text(AGENT)
        self.env = {
            **ls.subprocess_env(endpoint, self.project),
            "MODEL_URL": f"http://127.0.0.1:{model.server_port}/v1",
            "EFFECTS": str(self.effects),
        }
        if key is not None:
            self.env["LANGSMITH_API_KEY"] = key
        done = self.python("-c", "import shop; print(shop.run('Where is order 7?'))")
        assert done.returncode == 0, done.stderr
        assert "Your order is late" in done.stdout
        self.steps = self.wait_for(self.project, 9)
        self.trace_id = next(s["trace_id"] for s in self.steps if s["name"] == "run")
        self.forget()

    def python(self, *args: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [sys.executable, *args],
            cwd=self.folder,
            env=self.env,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            timeout=60,
            check=False,
        )

    def replay(self, replay_id: str, *options: str) -> subprocess.CompletedProcess[str]:
        return self.python("-m", "orrery_replay", replay_id, "shop:run", *options)

    def forget(self) -> None:
        self.effects.unlink(missing_ok=True)
        self.model.asked.clear()

    def did(self) -> list[Any]:
        if not self.effects.exists():
            return []
        return [json.loads(line) for line in self.effects.read_text().splitlines()]

    def step(self, name: str, index: int = 0) -> dict[str, Any]:
        found = sorted(
            (s for s in self.steps if s["name"] == name), key=lambda s: str(s["start_time"])
        )
        return dict(found[index])

    def edit(self, name: str, index: int = 0, **edit: Any) -> dict[str, Any]:
        body = {"trace_id": self.trace_id, "run_id": self.step(name, index)["id"], **edit}
        return dict(api.post(self.endpoint, "/replays", body, key=self.key))

    def wait_for(self, project: str, count: int, **query: Any) -> list[dict[str, Any]]:
        """The runs of ``project``, once ``count`` of them have ended."""
        deadline = time.monotonic() + 20
        while True:
            projects = api.get(self.endpoint, "/projects", key=self.key, name_contains=project)[
                "items"
            ]
            runs = [
                run
                for found in projects
                if found["name"] == project
                for run in self._query(found["id"], **query)
            ]
            if len(runs) >= count and all(run["end_time"] for run in runs):
                return runs
            assert time.monotonic() < deadline, [run["name"] for run in runs]
            time.sleep(0.2)

    def _query(self, project_id: str, **query: Any) -> list[dict[str, Any]]:
        return api.query_runs(self.endpoint, project_id, key=self.key, **query)

    def replayed(self, replay_id: str, count: int) -> list[tuple[str, str]]:
        """Name and mark of each step of the replay's trace, found as the page does."""
        root = {"op": "metadata", "key": "orrery_replay_id", "value": replay_id}
        (found,) = self.wait_for(f"{self.project} replays", 1, filter=root)
        assert found["name"] == "run"
        assert found["metadata"]["orrery_replay_of"] == self.trace_id
        whole = {"op": "eq", "field": "trace_id", "value": found["trace_id"]}
        runs = self.wait_for(f"{self.project} replays", count, filter=whole)
        assert len(runs) == count
        runs.sort(key=lambda run: str(run["start_time"]))
        return [(run["name"], run["metadata"]["orrery_replay"]) for run in runs]


@pytest.fixture
def shop(orrery_endpoint: str, model: Model, tmp_path: Path) -> Shop:
    return Shop(orrery_endpoint, None, model, tmp_path)


def test_the_same_answer_again_gives_the_same_run_without_effects(shop: Shop) -> None:
    """Nothing changed, so everything has to match what orrery stored: long
    texts, numbers and keys in another order."""
    manual = api.run(shop.endpoint, shop.step("manual")["id"])
    assert manual["outputs"]["offloaded"] is True
    replay = shop.edit("search", outputs={"output": [{"order": 7, "state": "late"}]})
    assert replay["project_name"] == f"{shop.project} replays"
    done = shop.replay(replay["id"])
    assert done.returncode == 0, done.stderr
    assert "Your order is late" in done.stdout
    assert shop.did() == []
    assert len(shop.model.asked) == 2
    assert shop.replayed(replay["id"], 10) == [
        ("run", "ran"),
        ("manual", "recorded"),
        ("turn", "ran"),
        ("ChatOpenAI", "recorded"),
        ("search", "edited"),
        ("turn", "ran"),
        ("ChatOpenAI", "ran"),
        ("send_email", "recorded"),
        ("turn", "ran"),
        ("ChatOpenAI", "ran"),
    ]


def test_a_changed_result_stops_at_the_email_until_it_is_allowed(shop: Shop) -> None:
    replay = shop.edit("search", outputs={"output": [{"order": 7, "state": "delivered"}]})
    done = shop.replay(replay["id"])
    assert done.returncode == 3, done.stderr
    assert "Stopped at send_email: " in done.stderr
    assert "--allow send_email" in done.stderr
    assert shop.did() == []
    assert len(shop.model.asked) == 1
    assert shop.replayed(replay["id"], 8)[-1] == ("send_email", "stopped")

    done = shop.replay(replay["id"], "--allow", "send_email")
    assert done.returncode == 0, done.stderr
    assert "Your order is delivered" in done.stdout
    assert shop.did() == [["send_email", "a@example.com", "Your order is delivered"]]


def test_changed_messages_with_a_key_of_a_workspace(
    auth_orrery: tuple[str, str, str], model: Model, tmp_path: Path
) -> None:
    endpoint, key, _ = auth_orrery
    shop = Shop(endpoint, key, model, tmp_path)
    messages = [{"role": "user", "content": "Only look it up."}]
    replay = shop.edit("ChatOpenAI", inputs={"messages": messages})
    done = shop.replay(replay["id"])
    assert done.returncode == 0, done.stderr
    # Its search and its e-mail equal the recorded ones, so neither ran.
    assert shop.did() == []
    assert shop.model.asked[0]["messages"] == messages
    # The paid part is what the new trace reports: the first answer cost
    # nothing before, the three asked for now did.
    assert len(shop.model.asked) == 3
    done = shop.python("-m", "orrery_replay", str(shop.trace_id), "shop:run")
    assert done.returncode == 2
    assert "no replay" in done.stderr
    del shop.env["LANGSMITH_API_KEY"]
    done = shop.replay(replay["id"])
    assert done.returncode == 2
    assert "Check LANGSMITH_API_KEY" in done.stderr
