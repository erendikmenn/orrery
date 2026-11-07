"""Agent traffic with the shape of a recorded run, for tests that stand in for one.

The figures are those of a real Claude Haiku run of the `fix-calc` scenario
(docs/testing/real-llm.md). Compared with the small fixtures, a run here takes seconds,
holds thousands of mostly cached tokens with their zero and reasoning fields, has a real
model, provider, thread and tags, a first-token time on every call and one session cost
on the last call. Tool turns have empty text, a failure is what the tool printed, and the
OTel side exports in batches, children before parents.

A real run states a cost or it does not: Claude reports one for the session, Codex none,
so orrery prices it. `CLAUDE` and `CODEX` are those two shapes.
"""

from __future__ import annotations

import datetime
import json
import uuid
from collections.abc import Sequence
from dataclasses import dataclass
from typing import Any

from langsmith import Client
from langsmith.run_trees import RunTree
from opentelemetry import trace
from opentelemetry.sdk.resources import Resource
from opentelemetry.sdk.trace import TracerProvider
from opentelemetry.sdk.trace.export import BatchSpanProcessor, SpanExporter
from opentelemetry.trace import Status, StatusCode

MODEL = "claude-haiku-5-5"
PROVIDER = "anthropic"
AGENT = "claude-code"
CLI_VERSION = "2.1.291"
# A session's cost really is a sum of doubles, and real figures have long tails (RL-001).
SESSION_COST = 0.018424799999999998
ANSWER = "Fixed `add` in calc.py — it now returns `a + b`, and NOTES.txt says “fixed”."
FAILED_READ = "<tool_use_error>File does not exist. Note: your current working directory is …"


@dataclass(frozen=True)
class Shape:
    """Who produced a run: its names on the wire, and the cost it states, if any."""

    model: str
    provider: str
    agent: str
    tag: str
    cost: float | None


CLAUDE = Shape(MODEL, PROVIDER, AGENT, "claude", SESSION_COST)
CODEX = Shape("gpt-6-luna", "openai", "codex", "codex", None)


@dataclass(frozen=True)
class Call:
    prompt_tokens: int  # Cached tokens included.
    cache_read: int
    cache_creation: int
    output: int
    reasoning: int
    first_token_ms: int
    duration_ms: int


# Three recorded calls. A run with more calls repeats the middle one.
FIRST = Call(2829, 2498, 329, 103, 0, 987, 1340)
MIDDLE = Call(2981, 2827, 152, 284, 0, 889, 1606)
LAST = Call(3510, 2979, 529, 46, 0, 659, 791)
TOOL_MS = 40


@dataclass(frozen=True)
class Tool:
    name: str
    arguments: dict[str, Any]
    output: str
    failed: bool = False


@dataclass(frozen=True)
class Sent:
    trace_id: str
    root_id: str
    calls: tuple[str, ...]
    tools: tuple[str, ...]


def calls_for(tools: Sequence[Tool]) -> list[Call]:
    """One call per tool, then the one that answers."""
    if not tools:
        return [LAST]
    return [FIRST, *[MIDDLE] * (len(tools) - 1), LAST]


def usage(call: Call, cost: float | None) -> dict[str, Any]:
    stated = {} if cost is None else {"total_cost": cost}
    return {
        "input_tokens": call.prompt_tokens,
        "output_tokens": call.output,
        "total_tokens": call.prompt_tokens + call.output,
        "input_token_details": {
            "cache_read": call.cache_read,
            "cache_creation": call.cache_creation,
        },
        "output_token_details": {"reasoning": call.reasoning},
        **stated,
    }


def cost_of(shape: Shape, final: bool) -> float | None:
    """A stated cost rides on the last call of a session, and a call before it says 0."""
    if shape.cost is None:
        return None
    return shape.cost if final else 0.0


def _ms(moment: datetime.datetime, amount: int) -> datetime.datetime:
    return moment + datetime.timedelta(milliseconds=amount)


def _timeline(
    start: datetime.datetime, tools: Sequence[Tool]
) -> tuple[
    list[tuple[datetime.datetime, datetime.datetime]], list[datetime.datetime], datetime.datetime
]:
    """When each call and tool starts, in the order an agent loop runs them."""
    spans, tool_starts = [], []
    moment = _ms(start, 300)
    plan = calls_for(tools)
    for index, call in enumerate(plan):
        end = _ms(moment, call.duration_ms)
        spans.append((moment, end))
        moment = end
        if index < len(tools):
            tool_starts.append(moment)
            moment = _ms(moment, TOOL_MS)
    return spans, tool_starts, _ms(moment, 120)


def default_start(tools: Sequence[Tool]) -> datetime.datetime:
    """Long enough ago for a whole run to have finished by now."""
    total = sum(call.duration_ms for call in calls_for(tools)) + TOOL_MS * len(tools) + 1000
    return datetime.datetime.now(datetime.UTC) - datetime.timedelta(milliseconds=total)


def send_langsmith(
    client: Client,
    project: str,
    prompt: str,
    tools: Sequence[Tool],
    answer: str = ANSWER,
    thread: str | None = None,
    shape: Shape = CLAUDE,
) -> Sent:
    """One agent run through the SDK's own run tree, with its real times."""
    start = default_start(tools)
    spans, tool_starts, end = _timeline(start, tools)
    session = thread or str(uuid.uuid4())
    root = RunTree(
        name=shape.agent,
        run_type="chain",
        inputs={"prompt": prompt},
        start_time=start,
        project_name=project,
        ls_client=client,
        extra={
            "metadata": {
                "thread_id": session,
                "ls_provider": shape.provider,
                "ls_model_name": shape.model,
                "cli_version": CLI_VERSION,
            }
        },
        tags=["recorded-shape", shape.tag],
    )
    root.post()
    plan = calls_for(tools)
    calls, tool_ids = [], []
    for index, call in enumerate(plan):
        final = index == len(plan) - 1
        previous = tools[index - 1] if index else None
        messages = (
            [{"role": "user", "content": prompt}]
            if previous is None
            else [{"role": "tool", "tool_call_id": f"toolu_{index}", "content": previous.output}]
        )
        child = root.create_child(
            name=shape.model,
            run_type="llm",
            inputs={"messages": messages},
            start_time=spans[index][0],
            extra={
                "metadata": {
                    "ls_provider": shape.provider,
                    "ls_model_name": shape.model,
                    "stop_reason": "end_turn" if final else "tool_use",
                }
            },
        )
        first = _ms(spans[index][0], call.first_token_ms)
        child.events = [{"name": "new_token", "time": first.isoformat()}]
        child.post()
        message = {"role": "assistant", "content": answer if final else ""}
        child.end(
            outputs={
                "messages": [message],
                "usage_metadata": usage(call, cost_of(shape, final)),
            },
            end_time=spans[index][1],
        )
        child.patch()
        calls.append(str(child.id))
    for index, tool in enumerate(tools):
        child = root.create_child(
            name=tool.name,
            run_type="tool",
            inputs=tool.arguments,
            start_time=tool_starts[index],
            extra={"metadata": {"tool_call_id": f"toolu_{index + 1}"}},
        )
        child.post()
        child.end(
            outputs={"output": tool.output},
            end_time=_ms(tool_starts[index], TOOL_MS),
            error=tool.output if tool.failed else None,
        )
        child.patch()
        tool_ids.append(str(child.id))
    root.end(outputs={"final_text": answer}, end_time=end)
    root.patch()
    return Sent(str(root.trace_id), str(root.id), tuple(calls), tuple(tool_ids))


def _ns(moment: datetime.datetime) -> int:
    return int(moment.timestamp() * 1_000_000) * 1000


def batch_provider(exporter: SpanExporter, service: str) -> TracerProvider:
    """A real application's provider: spans leave in batches, when they have ended."""
    tracer_provider = TracerProvider(
        resource=Resource.create({"service.name": service, "service.version": CLI_VERSION})
    )
    tracer_provider.add_span_processor(BatchSpanProcessor(exporter))
    return tracer_provider


def send_otel(
    exporter: SpanExporter,
    project_id: str,
    prompt: str,
    tools: Sequence[Tool],
    answer: str = ANSWER,
    thread: str | None = None,
    shape: Shape = CLAUDE,
) -> int:
    """One agent run as spans with GenAI attributes. Returns the OTel trace id."""
    start = default_start(tools)
    spans, tool_starts, end = _timeline(start, tools)
    tracer_provider = batch_provider(exporter, "recorded-shape")
    tracer = tracer_provider.get_tracer("orrery-e2e")
    root = tracer.start_span(
        f"invoke_agent {shape.agent}",
        start_time=_ns(start),
        attributes={
            "langsmith.trace.session_id": project_id,
            "gen_ai.operation.name": "invoke_agent",
            "gen_ai.provider.name": shape.provider,
            "gen_ai.request.model": shape.model,
            "gen_ai.agent.name": shape.agent,
            "gen_ai.conversation.id": thread or str(uuid.uuid4()),
            "gen_ai.input.messages": json.dumps(
                [{"role": "user", "content": prompt}], ensure_ascii=False
            ),
            "gen_ai.output.messages": json.dumps(
                [{"role": "assistant", "content": answer}], ensure_ascii=False
            ),
        },
    )
    context = trace.set_span_in_context(root)
    plan = calls_for(tools)
    for index, call in enumerate(plan):
        final = index == len(plan) - 1
        previous = tools[index - 1] if index else None
        messages = (
            [{"role": "user", "content": prompt}]
            if previous is None
            else [{"role": "tool", "tool_call_id": f"toolu_{index}", "content": previous.output}]
        )
        cost = cost_of(shape, final)
        span = tracer.start_span(
            f"chat {shape.model}",
            context=context,
            start_time=_ns(spans[index][0]),
            attributes={
                "langsmith.trace.session_id": project_id,
                "gen_ai.operation.name": "chat",
                "gen_ai.provider.name": shape.provider,
                "gen_ai.request.model": shape.model,
                "gen_ai.response.model": shape.model,
                "gen_ai.response.id": f"msg_{index}",
                "gen_ai.usage.input_tokens": call.prompt_tokens,
                "gen_ai.usage.output_tokens": call.output,
                "gen_ai.usage.cache_read.input_tokens": call.cache_read,
                "gen_ai.usage.cache_creation.input_tokens": call.cache_creation,
                "gen_ai.usage.reasoning.output_tokens": call.reasoning,
                "gen_ai.input.messages": json.dumps(messages, ensure_ascii=False),
                "gen_ai.output.messages": json.dumps(
                    [{"role": "assistant", "content": answer if final else ""}], ensure_ascii=False
                ),
                "gen_ai.response.finish_reasons": ("end_turn" if final else "tool_use",),
                "gen_ai.response.time_to_first_chunk": call.first_token_ms / 1000,
                **({} if cost is None else {"llm.cost.total": cost}),
            },
        )
        span.end(end_time=_ns(spans[index][1]))
    for index, tool in enumerate(tools):
        span = tracer.start_span(
            f"execute_tool {tool.name}",
            context=context,
            start_time=_ns(tool_starts[index]),
            attributes={
                "langsmith.trace.session_id": project_id,
                "gen_ai.operation.name": "execute_tool",
                "gen_ai.tool.name": tool.name,
                "gen_ai.tool.call.id": f"toolu_{index + 1}",
                "gen_ai.tool.call.arguments": json.dumps(tool.arguments, ensure_ascii=False),
                "gen_ai.tool.call.result": tool.output,
            },
        )
        if tool.failed:
            span.set_status(Status(StatusCode.ERROR, tool.output))
        span.end(end_time=_ns(_ms(tool_starts[index], TOOL_MS)))
    root.end(end_time=_ns(end))
    tracer_provider.force_flush()
    tracer_provider.shutdown()
    return root.get_span_context().trace_id
