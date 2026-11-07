"""A loopback OpenAI-compatible /v1/chat/completions answered by a real CLI.

Orrery's LLM proxy speaks only OpenAI-compatible HTTP and the subscription CLIs
speak none, so this test-only server stands between them. Every request is one
guarded CLI run: the same drivers, budget ledger and model checks as any other
run, in a fresh sandbox. Claude gets no tools there. Codex has no such switch, only
its read-only sandbox, so a judge can still run a shell command and read the disk,
sibling sandboxes included. The ledger names each tool used and each call that
named a path outside the box, so such an answer can be told from a plain one.

It claims nothing the CLI did not do:

- `usage` is the CLI's own terminal total, cache included, so it also counts the
  CLI's system prompt. A run that reported no usage gets no `usage` object.
- `tools`, tool messages and tool calls are refused. A CLI runs its own tools and
  has no way to hand a call back, so an answer would have to be made up.
- Sampling parameters and `max_tokens` cannot reach the model. They are ignored
  and listed in the ledger, and only `stop` is applied, to the finished text.
- A stream is the whole finished answer in one chunk, so it says nothing about
  first-token latency.
- A guard stop is a 403, which orrery does not retry, so no retry can spend a run.
"""

import hmac
import itertools
import json
import threading
import time
from collections.abc import Callable, Iterator
from contextlib import contextmanager
from dataclasses import dataclass
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any

from . import claude, codex, transcript, truth
from .budget import HAIKU, PROVIDERS, Budget, BudgetStop
from .scenario import Scenario
from .stack import wait_free
from .transcript import Completed, RunRejected, events_of

MAX_BODY_BYTES = 4 * 1024 * 1024
CLI_TIMEOUT_S = 110.0  # Below the proxy's 120 s, so a slow CLI is an answer and not a hang.
PARALLEL_RUNS = 4
SANDBOX_FILES = {"README.txt": "An empty synthetic project for one bridged call.\n"}
HANDLED = {"model", "messages", "response_format", "stop", "stream", "stream_options", "n"}
TOOL_FIELDS = ("tools", "functions", "tool_choice", "function_call")

Runner = Callable[[str, Scenario, str, Budget, float], Completed]


class Refused(Exception):
    """A request the bridge will not answer: no invented reply, an honest error."""

    def __init__(self, status: int, code: str, message: str) -> None:
        super().__init__(message)
        self.status = status
        self.code = code
        self.message = message


@dataclass(frozen=True)
class Call:
    """One chat request, translated for a CLI."""

    model: str
    scenario: Scenario
    stops: tuple[str, ...]
    stream: bool
    ignored: tuple[str, ...]


def text_of(content: Any) -> str:
    """Text content, as a string or text parts. Anything else cannot reach a CLI's stdin."""
    if isinstance(content, str):
        return content
    if isinstance(content, list) and all(
        isinstance(part, dict) and part.get("type") == "text" for part in content
    ):
        return "".join(str(part.get("text", "")) for part in content)
    raise Refused(400, "unsupported_content", "only text message content can be bridged")


def conversation(messages: Any) -> tuple[str | None, str]:
    """System text and the prompt. A lone user message passes through unchanged."""
    if not isinstance(messages, list) or not messages:
        raise Refused(400, "invalid_messages", "messages must be a non-empty array")
    system: list[str] = []
    turns: list[tuple[str, str]] = []
    for message in messages:
        if not isinstance(message, dict):
            raise Refused(400, "invalid_messages", "each message must be an object")
        role = message.get("role")
        if role in ("tool", "function") or message.get("tool_calls"):
            raise Refused(400, "tool_calling_unsupported", "a CLI cannot resume a tool call")
        if role in ("system", "developer"):
            system.append(text_of(message.get("content")))
        elif role in ("user", "assistant"):
            turns.append((str(role), text_of(message.get("content"))))
        else:
            raise Refused(400, "invalid_messages", "unknown message role")
    if not turns:
        raise Refused(400, "invalid_messages", "messages hold no user or assistant turn")
    if len(turns) == 1 and turns[0][0] == "user":
        prompt = turns[0][1]
    else:
        prompt = "\n\n".join(f"[{role}]\n{text}" for role, text in turns)
    return "\n\n".join(system) or None, prompt


def translate(body: dict[str, Any]) -> Call:
    model = body.get("model")
    if model not in PROVIDERS:
        raise Refused(400, "model_not_permitted", "this model is not a permitted tester or judge")
    if any(body.get(name) for name in TOOL_FIELDS):
        raise Refused(400, "tool_calling_unsupported", "a CLI cannot return native tool calls")
    if body.get("n", 1) != 1:
        raise Refused(400, "unsupported_n", "a CLI run gives one answer")
    system, prompt = conversation(body.get("messages"))
    schema: dict[str, Any] | None = None
    ignored = sorted(body.keys() - HANDLED - set(TOOL_FIELDS))
    response_format = body.get("response_format") or {"type": "text"}
    kind = response_format.get("type")
    if kind == "json_schema":
        schema = (response_format.get("json_schema") or {}).get("schema")
        if not isinstance(schema, dict):
            raise Refused(400, "unsupported_response_format", "json_schema holds no schema")
    elif kind == "json_object":
        ignored.append("response_format.json_object")
    elif kind != "text":
        raise Refused(400, "unsupported_response_format", "unknown response_format type")
    stop = body.get("stop") or ()
    return Call(
        str(model),
        Scenario(
            "bridge",
            prompt,
            SANDBOX_FILES,
            tools=(),
            writes=False,
            max_turns=1 if schema is None else 3,  # Claude's structured answer takes a tool turn.
            system=system,
            output_schema=schema,
        ),
        (stop,) if isinstance(stop, str) else tuple(stop),
        bool(body.get("stream")),
        tuple(ignored),
    )


def cut_at_stop(text: str, stops: tuple[str, ...]) -> str:
    found = [text.index(stop) for stop in stops if stop and stop in text]
    return text[: min(found)] if found else text


def usage_of(model: str, completed: Completed) -> dict[str, Any] | None:
    """The CLI's terminal totals, read from its raw stream. No totals, no usage object."""
    read = truth.claude_totals if model == HAIKU else truth.codex_totals
    totals = read(completed.lines)
    if totals is None or not completed.record.model_calls or totals.turns == 0:
        return None
    usage: dict[str, Any] = {
        "prompt_tokens": totals.prompt_tokens,
        "completion_tokens": totals.output_tokens,
        "total_tokens": totals.prompt_tokens + totals.output_tokens,
        "prompt_tokens_details": {"cached_tokens": totals.cache_read_tokens},
    }
    reasoning = completed.record.usage.reasoning
    if reasoning is not None:
        usage["completion_tokens_details"] = {"reasoning_tokens": reasoning}
    return usage


def answer_text(call: Call, completed: Completed) -> str:
    text = completed.record.final_text
    if call.scenario.output_schema is not None and call.model == HAIKU:
        # The result text of a structured run is the object the CLI validated.
        result = next(e for e in reversed(events_of(completed.lines)) if e.get("type") == "result")
        if "structured_output" in result:
            text = json.dumps(result["structured_output"], ensure_ascii=False)
    return cut_at_stop(text, call.stops)


def execute(
    model: str, scenario: Scenario, run_id: str, budget: Budget, timeout: float
) -> Completed:
    if model == HAIKU:
        return claude.execute(
            scenario, run_id, budget=budget, timeout_s=timeout, state=budget.directory
        )
    return codex.execute(
        model, scenario, run_id, budget=budget, timeout_s=timeout, state=budget.directory
    )


def digest(value: Any) -> str:
    """The identity of a JSON value, so a stored run can be matched to the call that served it."""
    canonical = json.dumps(value, sort_keys=True, ensure_ascii=False, separators=(",", ":"))
    return truth.sha256(canonical)


class Bridge(ThreadingHTTPServer):
    daemon_threads = True

    def __init__(
        self,
        port: int,
        token: str,
        budget: Budget,
        label: str,
        runner: Runner = execute,
        timeout_s: float = CLI_TIMEOUT_S,
    ) -> None:
        if port:
            wait_free(port)
        super().__init__(("127.0.0.1", port), Handler)
        self.token = token
        self.budget = budget
        self.label = label
        self.runner = runner
        self.timeout_s = timeout_s
        self.slots = threading.BoundedSemaphore(PARALLEL_RUNS)
        # A restart goes on from the runs that exist: a run's directory is never reused.
        made = sum(1 for _ in (budget.directory / "runs").glob(f"bridge-{label}-*"))
        self.sequence = itertools.count(made + 1)
        self.outages = 0  # The next requests answer 503, as a provider outage would.
        self.ledger_path: Path = budget.directory / "bridge.jsonl"
        self.ledger_lock = threading.Lock()

    @property
    def url(self) -> str:
        return f"http://127.0.0.1:{self.server_port}/v1"

    def record(self, row: dict[str, Any]) -> None:
        full = {"at_us": time.time_ns() // 1000, "label": self.label, **row}
        with self.ledger_lock, self.ledger_path.open("a", encoding="utf-8") as ledger:
            ledger.write(json.dumps(full, sort_keys=True) + "\n")

    def rows(self) -> list[dict[str, Any]]:
        """This server's calls, as the ledger holds them."""
        if not self.ledger_path.exists():
            return []
        lines = self.ledger_path.read_text(encoding="utf-8").splitlines()
        return [row for row in map(json.loads, lines) if row["label"] == self.label]

    def run(self, call: Call, run_id: str) -> Completed:
        """One guarded run. A guard's refusal is final: retrying could only spend more."""
        try:
            with self.slots:
                return self.runner(call.model, call.scenario, run_id, self.budget, self.timeout_s)
        except BudgetStop as stop:
            raise Refused(403, "budget_stop", str(stop)) from None
        except RunRejected as rejected:
            raise Refused(403, "run_rejected", str(rejected)) from None
        except ValueError as defect:  # A stream cut short by a timeout does not decode.
            raise Refused(502, "cli_stream_defect", str(defect)) from None

    def complete(self, body: dict[str, Any]) -> tuple[dict[str, Any], bool]:
        """The chat completion of one request, with whether it was asked to stream."""
        started = time.monotonic()
        row: dict[str, Any] = {"model": body.get("model"), "request_sha256": digest(body)}
        try:
            if self.outages > 0:
                self.outages -= 1
                raise Refused(503, "injected_outage", "the provider is unavailable")
            call = translate(body)
            run_id = f"bridge-{self.label}-{next(self.sequence):04d}"
            row.update(
                {
                    "run": run_id,
                    "messages_sha256": digest(body["messages"]),
                    "schema": call.scenario.output_schema is not None,
                    "stream": call.stream,
                    "ignored": list(call.ignored),
                }
            )
            completed = self.run(call, run_id)
            record = completed.record
            row.update(
                {
                    "cli_version": record.cli_version,
                    "tool_calls": [tool.name for tool in record.tool_calls],
                    "outside_sandbox": truth.outside_sandbox(record, completed.sandbox),
                }
            )
            if record.error is not None:
                raise Refused(502, "cli_error", "the CLI run ended in an error")
            text = answer_text(call, completed)
            if not text:
                raise Refused(502, "cli_no_answer", "the CLI run ended without an answer")
            answer: dict[str, Any] = {
                "id": "chatcmpl-" + run_id,
                "object": "chat.completion",
                "created": int(time.time()),
                "model": call.model,
                "choices": [
                    {
                        "index": 0,
                        "message": {"role": "assistant", "content": text},
                        "finish_reason": "stop",
                    }
                ],
            }
            usage = usage_of(call.model, completed)
            if usage is not None:
                answer["usage"] = usage
            directory = completed.directory
            (directory / "bridge-request.json").write_text(json.dumps(body), encoding="utf-8")
            (directory / "bridge-response.json").write_text(json.dumps(answer), encoding="utf-8")
            (directory / "record.json").write_text(
                json.dumps(transcript.to_json(record)) + "\n", encoding="utf-8"
            )
            row.update({"status": 200, "usage": usage, "answer_sha256": truth.sha256(text)})
            return answer, call.stream
        except Refused as refused:
            row.update({"status": refused.status, "code": refused.code})
            raise
        except Exception as defect:  # Reported by type: its text could quote a prompt.
            row.update({"status": 500, "code": type(defect).__name__})
            raise Refused(500, "bridge_defect", type(defect).__name__) from None
        finally:
            row["duration_ms"] = round((time.monotonic() - started) * 1000)
            self.record(row)


def stream_chunks(answer: dict[str, Any]) -> Iterator[bytes]:
    """The finished answer as Server-Sent Events: content, finish, then usage."""
    base = {key: answer[key] for key in ("id", "created", "model")}
    base["object"] = "chat.completion.chunk"
    message = answer["choices"][0]["message"]
    chunks: list[dict[str, Any]] = [
        {"index": 0, "delta": message, "finish_reason": None},
        {"index": 0, "delta": {}, "finish_reason": "stop"},
    ]
    for choice in chunks:
        yield b"data: " + json.dumps({**base, "choices": [choice]}).encode() + b"\n\n"
    if "usage" in answer:
        last = {**base, "choices": [], "usage": answer["usage"]}
        yield b"data: " + json.dumps(last).encode() + b"\n\n"
    yield b"data: [DONE]\n\n"


class Handler(BaseHTTPRequestHandler):
    server: Bridge
    protocol_version = "HTTP/1.1"

    def log_message(self, format: str, *args: Any) -> None:
        pass  # A request line is harmless, but nothing here should ever print a prompt.

    def _send(self, status: int, value: dict[str, Any]) -> None:
        payload = json.dumps(value).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    def _error(self, refused: Refused) -> None:
        kind = "invalid_request_error" if refused.status < 500 else "server_error"
        error = {"message": refused.message, "type": kind, "code": refused.code}
        self._send(refused.status, {"error": error})

    def _authorized(self) -> bool:
        given = self.headers.get("Authorization", "")
        return hmac.compare_digest(given.encode(), f"Bearer {self.server.token}".encode())

    def do_GET(self) -> None:
        if self.path != "/v1/models":
            self._error(Refused(404, "not_found", "unknown route"))
        elif not self._authorized():
            self._error(Refused(401, "invalid_api_key", "the bridge's dummy key is required"))
        else:
            models = [{"id": model, "object": "model"} for model in PROVIDERS]
            self._send(200, {"object": "list", "data": models})

    def do_POST(self) -> None:
        try:
            size = int(self.headers.get("Content-Length", 0))
            if not 0 < size <= MAX_BODY_BYTES:
                self.close_connection = True
                raise Refused(413, "invalid_size", "the body must be 1 byte to 4 MiB")
            raw = self.rfile.read(size)
            if self.path != "/v1/chat/completions":
                self.server.record({"status": 404, "code": "unsupported_route", "path": self.path})
                raise Refused(404, "unsupported_route", "only chat completions are bridged")
            if not self._authorized():
                raise Refused(401, "invalid_api_key", "the bridge's dummy key is required")
            try:
                body = json.loads(raw)
            except ValueError:
                raise Refused(400, "invalid_json", "the body is not JSON") from None
            if not isinstance(body, dict):
                raise Refused(400, "invalid_json", "the body is not a JSON object")
            answer, streaming = self.server.complete(body)
        except Refused as refused:
            self._error(refused)
            return
        if not streaming:
            self._send(200, answer)
            return
        self.close_connection = True
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Connection", "close")
        self.end_headers()
        for chunk in stream_chunks(answer):
            self.wfile.write(chunk)


@contextmanager
def serving(bridge: Bridge) -> Iterator[Bridge]:
    thread = threading.Thread(target=bridge.serve_forever, daemon=True)
    thread.start()
    try:
        yield bridge
    finally:
        bridge.shutdown()
        bridge.server_close()
        thread.join(timeout=10)
