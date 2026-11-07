"""A real OpenTelemetry SDK delivering traces without a root
(docs/contracts/data-model.md section 5.7): spans leave a process when they
end, so a live agent's children arrive before its root, and a parent in
another process never arrives. No model is called.
"""

from __future__ import annotations

import datetime
import uuid
from typing import Any

import pytest
from opentelemetry import trace
from opentelemetry.exporter.otlp.proto.http.trace_exporter import OTLPSpanExporter
from opentelemetry.sdk.trace import TracerProvider
from opentelemetry.trace import NonRecordingSpan, SpanContext, Status, StatusCode, TraceFlags
from opentelemetry.trace.propagation.tracecontext import TraceContextTextMapPropagator

from orrery_e2e import api, otlp
from orrery_e2e import langsmith as ls

pytestmark = pytest.mark.e2e


def export_to(endpoint: str, name: str) -> tuple[TracerProvider, Any]:
    exporter = OTLPSpanExporter(
        endpoint=f"{endpoint}/v1/traces",
        headers={"Langsmith-Project": ls.unique_project(name)},
    )
    return otlp.provider(exporter, f"e2e-{name}")


def time_range() -> dict[str, str]:
    now = datetime.datetime.now(datetime.UTC)
    return {
        "from": (now - datetime.timedelta(hours=1)).isoformat(),
        "to": (now + datetime.timedelta(minutes=10)).isoformat(),
    }


def summaries(endpoint: str, project_id: str) -> list[dict[str, Any]]:
    body = {"project_ids": [project_id], "time_range": time_range()}
    items: list[dict[str, Any]] = api.post(endpoint, "/traces/query", body)["items"]
    return items


def test_children_of_an_open_root_read_as_a_trace_of_unknown_outcome(
    orrery_endpoint: str,
) -> None:
    provider, memory = export_to(orrery_endpoint, "rootless-open")
    tracer = provider.get_tracer("orrery-e2e")
    root = tracer.start_span("invoke_agent helper")
    inside = trace.set_span_in_context(root)
    with tracer.start_as_current_span("chat fake-model", context=inside) as chat:
        chat.set_attribute("gen_ai.operation.name", "chat")
        chat.set_attribute("gen_ai.request.model", "fake-model")
        chat.set_attribute("gen_ai.usage.input_tokens", 7)
        chat.set_attribute("gen_ai.usage.output_tokens", 2)
        chat.set_attribute("gen_ai.conversation.id", "conv-open")
    with tracer.start_as_current_span("execute_tool lookup", context=inside) as tool:
        tool.set_attribute("gen_ai.operation.name", "execute_tool")
        tool.set_status(Status(StatusCode.ERROR))

    spans = otlp.by_name(memory.get_finished_spans())
    assert set(spans) == {"chat fake-model", "execute_tool lookup"}
    trace_id = str(otlp.trace_uuid(root.get_span_context().trace_id))
    chat_id = str(otlp.span_run_id(spans["chat fake-model"]))
    project = api.run(orrery_endpoint, chat_id)["project_id"]

    [summary] = summaries(orrery_endpoint, project)
    assert summary["trace_id"] == trace_id
    assert summary["head_run_id"] == chat_id
    assert summary["root_state"] == "awaiting"
    assert summary["remote_parent"] is False
    # The chat run succeeded; the agent has not told us how it went.
    assert summary["status"] is None
    assert summary["end_time"] is None
    assert summary["run_count"] == 2
    assert summary["error_run_count"] == 1
    assert summary["total_tokens"] == 9
    assert api.query_runs(orrery_endpoint, project, root_only=True) == []
    stats = api.get(
        orrery_endpoint,
        f"/projects/{project}/stats",
        **{"from": time_range()["from"], "to": time_range()["to"]},
    )
    assert stats["totals"]["run_count"] == 0
    assert stats["totals"]["error_rate"] is None
    assert stats["totals"]["rootless_trace_count"] == 1
    assert stats["totals"]["rootless_error_trace_count"] == 1
    thread = api.get(orrery_endpoint, f"/projects/{project}/threads/conv-open")
    assert thread["thread"]["rootless_turn_count"] == 1
    assert thread["turns"][0]["is_root"] is False
    assert thread["rootless_traces"][0]["trace_id"] == trace_id

    # The root ends: the same trace, with an observed outcome.
    root.end()
    provider.shutdown()
    [summary] = summaries(orrery_endpoint, project)
    root_id = str(otlp.span_run_id(otlp.by_name(memory.get_finished_spans())[root.name]))
    assert summary["head_run_id"] == root_id
    assert summary["root_state"] == "present"
    assert summary["status"] == "success"
    assert summary["run_count"] == 3


def test_a_span_started_from_a_remote_traceparent_says_its_parent_is_remote(
    orrery_endpoint: str,
) -> None:
    provider, memory = export_to(orrery_endpoint, "rootless-remote")
    tracer = provider.get_tracer("orrery-e2e")
    # Fresh ids: a trace spans projects, so a rerun on the same stores would
    # find its head in the project of the run before.
    trace_id, parent = uuid.uuid4().int, uuid.uuid4().int >> 64
    carrier = {"traceparent": f"00-{trace_id:032x}-{parent:016x}-01"}
    remote = TraceContextTextMapPropagator().extract(carrier)
    with tracer.start_as_current_span("invoke_agent remote", context=remote):
        pass
    provider.shutdown()

    span = otlp.by_name(memory.get_finished_spans())["invoke_agent remote"]
    run = api.run(orrery_endpoint, otlp.span_run_id(span), otlp.trace_uuid(trace_id))
    project = run["project_id"]
    [summary] = summaries(orrery_endpoint, project)
    assert summary["remote_parent"] is True
    assert summary["root_state"] == "awaiting"
    assert summary["status"] is None
    tree = api.trace(orrery_endpoint, otlp.trace_uuid(trace_id))
    assert tree["remote_parent"] is True
    assert tree["head_run_id"] == str(otlp.span_run_id(span))


def test_a_missing_local_parent_is_not_called_remote(orrery_endpoint: str) -> None:
    provider, memory = export_to(orrery_endpoint, "rootless-local")
    tracer = provider.get_tracer("orrery-e2e")
    local = SpanContext(
        trace_id=uuid.uuid4().int,
        span_id=uuid.uuid4().int >> 64,
        is_remote=False,
        trace_flags=TraceFlags(TraceFlags.SAMPLED),
    )
    parent = trace.set_span_in_context(NonRecordingSpan(local))
    with tracer.start_as_current_span("execute_tool lookup", context=parent):
        pass
    provider.shutdown()

    span = otlp.by_name(memory.get_finished_spans())["execute_tool lookup"]
    project = api.run(orrery_endpoint, otlp.span_run_id(span))["project_id"]
    [summary] = summaries(orrery_endpoint, project)
    assert summary["remote_parent"] is False
    assert summary["root_state"] == "awaiting"
