"""Turn a real run into traces, once per channel, with the SDK that owns the channel.

Both channels produce the same flat tree: one agent root with its model calls
and tool calls as children, in the order the CLI reported them. Each model call
carries the messages that were new to it, so all text is sent exactly once.

A CLI reports cost for the session, never per call. The whole figure rides on
the last model call and the others report zero, because a call with no cost at
all would be priced by orrery and the trace total would stop being the CLI's.
"""

import json
from dataclasses import dataclass
from datetime import UTC, datetime, timedelta
from decimal import Decimal
from typing import Any
from uuid import UUID

import langsmith
from langsmith.run_trees import RunTree
from opentelemetry import trace
from opentelemetry.exporter.otlp.proto.http.trace_exporter import OTLPSpanExporter
from opentelemetry.sdk.resources import Resource
from opentelemetry.sdk.trace import Span, TracerProvider
from opentelemetry.sdk.trace.export import BatchSpanProcessor
from opentelemetry.trace import Status, StatusCode

from orrery_oracle.model.ids import otel_ids

from .transcript import ModelCall, RunRecord, ToolCall

PROVIDER = {"claude": "anthropic", "codex": "openai"}
AGENT = {"claude": "claude-code", "codex": "codex-exec"}
EPOCH = datetime(1970, 1, 1, tzinfo=UTC)


@dataclass(frozen=True)
class Emitted:
    """Identifiers of one channel's trace, so its stored form can be read back."""

    channel: str
    trace_id: str
    root_id: str
    calls: dict[str, str]
    tools: dict[str, str]


@dataclass(frozen=True)
class PlannedCall:
    call: ModelCall
    messages: list[dict[str, Any]]
    cost: Decimal | None


def plan(run: RunRecord) -> list[PlannedCall]:
    """Give each model call the prompt or the tool results it was the first to see.

    Claude links a tool to the call that asked for it, and its tools can finish
    before that call's stream closes, so the link decides. Codex has no link,
    so the next call to end after a tool finished receives its result.
    """
    calls = sorted(run.model_calls, key=lambda call: call.end_us)
    inbox: list[list[ToolCall]] = [[] for _ in calls]
    asked = {tool_id: i for i, call in enumerate(calls) for tool_id in call.tool_call_ids}
    for tool in sorted(run.tool_calls, key=lambda tool: tool.end_us):
        index = asked[tool.call_id] + 1 if tool.call_id in asked else None
        if index is None:
            index = next((i for i, call in enumerate(calls) if call.end_us > tool.end_us), None)
        if index is not None and index < len(calls):
            inbox[index].append(tool)
    result = []
    for index, call in enumerate(calls):
        messages: list[dict[str, Any]] = (
            [{"role": "user", "content": run.prompt}] if index == 0 else []
        )
        messages += [
            {"role": "tool", "tool_call_id": tool.call_id, "content": tool.output}
            for tool in inbox[index]
        ]
        cost = None
        if run.cost_usd is not None:
            cost = run.cost_usd if index == len(calls) - 1 else Decimal(0)
        result.append(PlannedCall(call, messages, cost))
    return result


def _moment(microseconds: int) -> datetime:
    return EPOCH + timedelta(microseconds=microseconds)


def _usage_metadata(item: PlannedCall) -> dict[str, Any]:
    usage = item.call.usage
    details: dict[str, Any] = {
        "input_tokens": usage.prompt_total,
        "output_tokens": usage.output,
        "total_tokens": usage.total,
        "input_token_details": {
            "cache_read": usage.cache_read,
            "cache_creation": usage.cache_creation,
        },
    }
    if usage.reasoning is not None:
        details["output_token_details"] = {"reasoning": usage.reasoning}
    if item.cost is not None:
        details["total_cost"] = float(item.cost)
    return details


def _assistant(call: ModelCall) -> dict[str, Any]:
    message: dict[str, Any] = {"role": "assistant", "content": call.text}
    if call.tool_call_ids:
        message["tool_calls"] = [{"id": call_id} for call_id in call.tool_call_ids]
    return message


def _root_metadata(run: RunRecord) -> dict[str, Any]:
    return {
        "thread_id": run.session_id,
        "ls_provider": PROVIDER[run.provider],
        "ls_model_name": run.model,
        "cli_version": run.cli_version,
    }


def emit_langsmith(run: RunRecord, endpoint: str, project: str, workspace: str) -> Emitted:
    """Post the run through the real langsmith client; the recorder sees what it serializes."""
    client = langsmith.Client(api_url=endpoint + "/langsmith", api_key=None, workspace_id=workspace)
    metadata = _root_metadata(run)
    root = RunTree(
        name=AGENT[run.provider],
        run_type="chain",
        inputs={"prompt": run.prompt},
        start_time=_moment(run.started_us),
        project_name=project,
        ls_client=client,
        extra={"metadata": metadata},
        tags=["orrery-reality", run.provider],
    )
    root.post()
    calls: dict[str, str] = {}
    tools: dict[str, str] = {}
    for item in plan(run):
        call = item.call
        child = root.create_child(
            name=call.model,
            run_type="llm",
            inputs={"messages": item.messages},
            start_time=_moment(call.start_us),
            extra={
                "metadata": {
                    "ls_provider": PROVIDER[run.provider],
                    "ls_model_name": call.model,
                    "stop_reason": call.stop_reason,
                }
            },
        )
        if call.first_token_us is not None:
            child.events = [{"name": "new_token", "time": _moment(call.first_token_us).isoformat()}]
        child.post()
        child.end(
            outputs={"messages": [_assistant(call)], "usage_metadata": _usage_metadata(item)},
            end_time=_moment(call.end_us),
        )
        child.patch()
        calls[call.call_id] = str(child.id)
    for tool in run.tool_calls:
        child = root.create_child(
            name=tool.name,
            run_type="tool",
            inputs=tool.arguments,
            start_time=_moment(tool.start_us),
            extra={"metadata": {"tool_call_id": tool.call_id}},
        )
        child.post()
        child.end(
            outputs={"output": tool.output},
            end_time=_moment(tool.end_us),
            error=tool.output if tool.is_error else None,
        )
        child.patch()
        tools[tool.call_id] = str(child.id)
    root.end(
        outputs={"final_text": run.final_text},
        end_time=_moment(run.ended_us),
        error=run.error,
    )
    root.patch()
    client.flush()
    client.cleanup()
    return Emitted("langsmith", str(root.trace_id), str(root.id), calls, tools)


def _ns(microseconds: int) -> int:
    return microseconds * 1000


def _run_id(span: Span) -> str:
    context = span.get_span_context()
    _, run_id, _ = otel_ids(
        context.trace_id.to_bytes(16, "big"), context.span_id.to_bytes(8, "big"), b""
    )
    return str(run_id)


def _model_attributes(run: RunRecord, item: PlannedCall, project_id: str) -> dict[str, Any]:
    call = item.call
    usage = call.usage
    attributes: dict[str, Any] = {
        "langsmith.trace.session_id": project_id,
        "gen_ai.operation.name": "chat",
        "gen_ai.provider.name": PROVIDER[run.provider],
        "gen_ai.request.model": run.model,
        "gen_ai.response.model": call.model,
        "gen_ai.response.id": call.call_id,
        "gen_ai.usage.input_tokens": usage.prompt_total,
        "gen_ai.usage.output_tokens": usage.output,
        "gen_ai.usage.cache_read.input_tokens": usage.cache_read,
        "gen_ai.usage.cache_creation.input_tokens": usage.cache_creation,
        "gen_ai.input.messages": json.dumps(item.messages, ensure_ascii=False),
        "gen_ai.output.messages": json.dumps([_assistant(call)], ensure_ascii=False),
    }
    if usage.reasoning is not None:
        attributes["gen_ai.usage.reasoning.output_tokens"] = usage.reasoning
    if call.stop_reason is not None:
        attributes["gen_ai.response.finish_reasons"] = (call.stop_reason,)
    if call.first_token_us is not None:
        attributes["gen_ai.response.time_to_first_chunk"] = (
            call.first_token_us - call.start_us
        ) / 1_000_000
    if item.cost is not None:
        attributes["llm.cost.total"] = float(item.cost)
    return attributes


def emit_otel(
    run: RunRecord, endpoint: str, project: str, project_id: str, workspace: str
) -> Emitted:
    """Export the run through the real OpenTelemetry SDK with GenAI attributes."""
    provider = TracerProvider(
        resource=Resource.create(
            {"service.name": f"orrery-reality-{run.provider}", "service.version": run.cli_version}
        )
    )
    exporter = OTLPSpanExporter(
        endpoint=endpoint + "/v1/traces",
        headers={"Langsmith-Project": project, "x-workspace-id": workspace},
    )
    provider.add_span_processor(BatchSpanProcessor(exporter))
    tracer = provider.get_tracer("orrery_reality")
    root_attributes: dict[str, Any] = {
        "langsmith.trace.session_id": project_id,
        "gen_ai.operation.name": "invoke_agent",
        "gen_ai.provider.name": PROVIDER[run.provider],
        "gen_ai.request.model": run.model,
        "gen_ai.agent.name": AGENT[run.provider],
        "gen_ai.conversation.id": run.session_id,
        "gen_ai.input.messages": json.dumps(
            [{"role": "user", "content": run.prompt}], ensure_ascii=False
        ),
        "gen_ai.output.messages": json.dumps(
            [{"role": "assistant", "content": run.final_text}], ensure_ascii=False
        ),
    }
    root = tracer.start_span(
        "invoke_agent " + AGENT[run.provider],
        start_time=_ns(run.started_us),
        attributes=root_attributes,
    )
    context = trace.set_span_in_context(root)
    calls: dict[str, str] = {}
    tools: dict[str, str] = {}
    for item in plan(run):
        span = tracer.start_span(
            "chat " + item.call.model,
            context=context,
            start_time=_ns(item.call.start_us),
            attributes=_model_attributes(run, item, project_id),
        )
        span.end(end_time=_ns(item.call.end_us))
        assert isinstance(span, Span)
        calls[item.call.call_id] = _run_id(span)
    for tool in run.tool_calls:
        span = tracer.start_span(
            "execute_tool " + tool.name,
            context=context,
            start_time=_ns(tool.start_us),
            attributes={
                "langsmith.trace.session_id": project_id,
                "gen_ai.operation.name": "execute_tool",
                "gen_ai.tool.name": tool.name,
                "gen_ai.tool.call.id": tool.call_id,
                "gen_ai.tool.call.arguments": json.dumps(tool.arguments, ensure_ascii=False),
                "gen_ai.tool.call.result": tool.output,
            },
        )
        if tool.is_error:
            span.set_status(Status(StatusCode.ERROR, tool.output))
        span.end(end_time=_ns(tool.end_us))
        assert isinstance(span, Span)
        tools[tool.call_id] = _run_id(span)
    if run.error is not None:
        root.set_status(Status(StatusCode.ERROR, run.error))
    root.end(end_time=_ns(run.ended_us))
    provider.force_flush()
    provider.shutdown()
    assert isinstance(root, Span)
    trace_id = UUID(int=root.get_span_context().trace_id)
    return Emitted("otel", str(trace_id), _run_id(root), calls, tools)
