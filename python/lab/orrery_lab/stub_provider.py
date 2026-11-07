"""A loopback OpenAI-compatible provider scripted for the Pydantic AI app.

No key and no spending: the conversation is fixed. It calls the lookup tool,
then gives a `final_result` the app's output type refuses, which forces
Pydantic AI's validation retry, then gives a valid one. Usage has the shape a
real provider reports, with nonzero cached, reasoning and audio details, so
everything the framework derives from it reaches orrery.

A stub proves the trace path, not provider behaviour: passing against it does
not re-admit a framework. Standard library only.
"""

from __future__ import annotations

import json
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from types import TracebackType
from typing import Any, Self

LOOKUP_TOOL = "lookup_order"
OUTPUT_TOOL = "final_result"
STEPS = 3


def usage(step: int) -> dict[str, Any]:
    """OpenAI's usage object; a later step has a longer prompt and a larger cached part."""
    prompt, completion = 84 + 40 * step, 15 + step
    return {
        "prompt_tokens": prompt,
        "completion_tokens": completion,
        "total_tokens": prompt + completion,
        "prompt_tokens_details": {"cached_tokens": 16 * (step + 1), "audio_tokens": 2},
        "completion_tokens_details": {
            "reasoning_tokens": 4 + step,
            "audio_tokens": 1,
            "accepted_prediction_tokens": 0,
            "rejected_prediction_tokens": 0,
        },
    }


def scripted_call(step: int, order_id: int, status: str) -> tuple[str, dict[str, Any]]:
    """The tool the model calls at ``step``, with its arguments."""
    if step == 0:
        return LOOKUP_TOOL, {"order_id": order_id}
    # An int where the output type wants a string: the retry the app must survive.
    return (OUTPUT_TOOL, {"status": 42}) if step == 1 else (OUTPUT_TOOL, {"status": status})


def scripted_reply(body: dict[str, Any], order_id: int, status: str) -> dict[str, Any]:
    """The reply to a chat request. The history decides the step, so nothing is stateful."""
    offered = {tool["function"]["name"] for tool in body.get("tools", [])}
    if not {LOOKUP_TOOL, OUTPUT_TOOL} <= offered:
        raise ValueError(f"the request offers {sorted(offered)}")
    step = sum(message.get("role") == "assistant" for message in body["messages"])
    if step >= STEPS:
        raise ValueError(f"the script has {STEPS} steps; this request is step {step}")
    name, arguments = scripted_call(step, order_id, status)
    call = {
        "id": f"call_{step}",
        "type": "function",
        "function": {"name": name, "arguments": json.dumps(arguments)},
    }
    return {
        "id": f"chatcmpl-stub-{step}",
        "object": "chat.completion",
        "created": 1,
        "model": body["model"],
        "choices": [
            {
                "index": 0,
                "message": {"role": "assistant", "content": None, "tool_calls": [call]},
                "finish_reason": "tool_calls",
            }
        ],
        "usage": usage(step),
    }


class Handler(BaseHTTPRequestHandler):
    server: StubProvider

    def log_message(self, format: str, *args: Any) -> None:
        pass

    def do_POST(self) -> None:
        body = json.loads(self.rfile.read(int(self.headers["content-length"])))
        self.server.requests.append(body)
        try:
            status, reply = 200, self.server.reply(body)
            self.server.calls.append({"usage": reply["usage"]})
        except ValueError as error:
            status, reply = 400, {"error": {"type": "stub_script", "message": str(error)}}
        data = json.dumps(reply).encode()
        self.send_response(status)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


class StubProvider(ThreadingHTTPServer):
    """``with StubProvider(order_id, status) as stub:`` serves ``stub.url``.

    ``requests`` holds every request body. ``calls`` holds one row per answered
    call, shaped like the gateway's ledger for ``audit_usage.audit``.
    """

    def __init__(self, order_id: int, status: str) -> None:
        super().__init__(("127.0.0.1", 0), Handler)
        self.order_id = order_id
        self.status = status
        self.requests: list[dict[str, Any]] = []
        self.calls: list[dict[str, Any]] = []
        self.thread = threading.Thread(target=self.serve_forever, daemon=True)

    @property
    def url(self) -> str:
        return f"http://127.0.0.1:{self.server_port}/v1"

    def reply(self, body: dict[str, Any]) -> dict[str, Any]:
        return scripted_reply(body, self.order_id, self.status)

    def __enter__(self) -> Self:
        self.thread.start()
        return self

    def __exit__(
        self,
        kind: type[BaseException] | None,
        error: BaseException | None,
        traceback: TracebackType | None,
    ) -> None:
        self.shutdown()
        self.thread.join()
        self.server_close()
