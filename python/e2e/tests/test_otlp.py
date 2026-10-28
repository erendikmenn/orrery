"""OpenTelemetry SDK exports into orrery over OTLP/HTTP (protobuf and JSON)
and OTLP/gRPC (docs/architecture.md sections 5.2 and 11.3), read back
through the LangSmith-compatible API with the langsmith SDK's ``read_run``
and ``list_runs`` (docs/contracts/langsmith-compat.md section 12, test 9),
and through orrery's own API (``/api/v1``).
"""

from __future__ import annotations

import datetime
from typing import Any

import grpc
import pytest
from langsmith import Client
from opentelemetry.exporter.otlp.json.http.trace_exporter import (
    OTLPSpanExporter as JsonSpanExporter,
)
from opentelemetry.exporter.otlp.proto.grpc.trace_exporter import (
    OTLPSpanExporter as GrpcSpanExporter,
)
from opentelemetry.exporter.otlp.proto.http import Compression
from opentelemetry.exporter.otlp.proto.http.trace_exporter import (
    OTLPSpanExporter as HttpSpanExporter,
)
from opentelemetry.sdk.trace.export import SpanExporter
from opentelemetry.trace import Status, StatusCode

from orrery_e2e import api, otlp
from orrery_e2e import langsmith as ls

pytestmark = [
    pytest.mark.e2e,
    # read_run is deprecated in favour of the v2 resources orrery does not
    # emulate (langsmith-compat section 3).
    pytest.mark.filterwarnings("ignore::DeprecationWarning"),
]

MESSAGES = '[{"role":"user","parts":[{"type":"text","content":"Say ok"}]}]'
ANSWER = '[{"role":"assistant","parts":[{"type":"text","content":"ok"}],"finish_reason":"stop"}]'


def trace_agent(exporter: SpanExporter, service: str) -> dict[str, Any]:
    """Exports an agent span with a chat child and a failing tool child;
    returns the finished spans by name."""
    tracer_provider, memory = otlp.provider(exporter, service)
    tracer = tracer_provider.get_tracer("orrery-e2e")
    with tracer.start_as_current_span("invoke_agent helper") as agent:
        agent.set_attribute("gen_ai.operation.name", "invoke_agent")
        agent.set_attribute("gen_ai.conversation.id", f"conv-{service}")
        with tracer.start_as_current_span("chat fake-model") as chat:
            chat.set_attribute("gen_ai.operation.name", "chat")
            chat.set_attribute("gen_ai.request.model", "fake-model")
            chat.set_attribute("gen_ai.provider.name", "fake")
            chat.set_attribute("gen_ai.usage.input_tokens", 7)
            chat.set_attribute("gen_ai.usage.output_tokens", 2)
            chat.set_attribute("gen_ai.input.messages", MESSAGES)
            chat.set_attribute("gen_ai.output.messages", ANSWER)
        with tracer.start_as_current_span("execute_tool lookup") as tool:
            tool.set_attribute("gen_ai.operation.name", "execute_tool")
            tool.set_attribute("gen_ai.tool.call.arguments", '{"term": "ok"}')
            tool.record_exception(ValueError("not found"))
            tool.set_status(Status(StatusCode.ERROR))
    tracer_provider.shutdown()
    return otlp.by_name(memory.get_finished_spans())


def assert_agent_trace(client: Client, endpoint: str, spans: dict[str, Any]) -> None:
    agent_id = otlp.span_run_id(spans["invoke_agent helper"])
    chat_id = otlp.span_run_id(spans["chat fake-model"])
    tool_id = otlp.span_run_id(spans["execute_tool lookup"])
    agent = client.read_run(agent_id)
    chat = client.read_run(chat_id)
    tool = client.read_run(tool_id)

    trace = otlp.trace_uuid(spans["invoke_agent helper"].get_span_context().trace_id)
    assert agent.trace_id == chat.trace_id == tool.trace_id == trace
    assert agent.name == "invoke_agent helper"
    assert agent.run_type == "chain"
    assert agent.status == "success"
    assert agent.parent_run_id is None
    assert agent.extra is not None
    assert agent.extra["metadata"]["ls_agent"] == "true"
    # OTLP runs store no dotted_order; it is derived from the parent chain.
    assert chat.parent_run_id == agent_id
    assert chat.parent_run_ids == [agent_id]
    assert chat.dotted_order.startswith(agent.dotted_order + ".")
    assert chat.dotted_order.endswith(str(chat_id))

    assert chat.run_type == "llm"
    assert chat.extra is not None
    assert chat.extra["metadata"]["ls_model_name"] == "fake-model"
    assert chat.extra["metadata"]["ls_provider"] == "fake"
    assert (chat.prompt_tokens, chat.completion_tokens, chat.total_tokens) == (7, 2, 9)
    assert chat.inputs["messages"][0]["parts"][0]["content"] == "Say ok"
    assert chat.outputs is not None
    assert chat.outputs["messages"][0]["finish_reason"] == "stop"

    assert tool.run_type == "tool"
    assert tool.status == "error"
    assert tool.error == "ValueError: not found"
    assert tool.inputs == {"term": "ok"}
    assert tool.events is not None
    assert tool.events[0]["name"] == "exception"
    assert agent.session_id == chat.session_id == tool.session_id
    assert_agent_trace_in_api(endpoint, spans, str(agent.session_id))


def assert_agent_trace_in_api(endpoint: str, spans: dict[str, Any], project_id: str) -> None:
    """The same trace through the orrery API: OTel ids and raw attributes,
    the tree with derived dotted orders, and the agent's thread."""
    agent_span, chat_span = spans["invoke_agent helper"], spans["chat fake-model"]
    agent_id, chat_id = otlp.span_run_id(agent_span), otlp.span_run_id(chat_span)
    tool_id = otlp.span_run_id(spans["execute_tool lookup"])
    chat = api.run(endpoint, chat_id)
    context = chat_span.get_span_context()
    assert chat["otel_trace_id"] == f"{context.trace_id:032x}"
    assert chat["otel_span_id"] == f"{context.span_id:016x}"
    assert chat["attributes"]["span"]["gen_ai.request.model"] == "fake-model"
    assert chat["model"] == "fake-model"
    assert (chat["prompt_tokens"], chat["completion_tokens"], chat["total_tokens"]) == (7, 2, 9)
    tool = api.run(endpoint, tool_id)
    assert tool["status"] == "error"
    assert api.value(tool, "error") == "ValueError: not found"
    tree = api.trace(endpoint, otlp.trace_uuid(context.trace_id))
    assert tree["run_count"] == 3
    runs = {r["id"]: r for r in tree["runs"]}
    assert runs[str(agent_id)]["depth"] == 0
    for child in (chat_id, tool_id):
        assert runs[str(child)]["depth"] == 1
        assert runs[str(child)]["dotted_order"].startswith(runs[str(agent_id)]["dotted_order"])
    service = agent_span.resource.attributes["service.name"]
    now = datetime.datetime.now(datetime.UTC)
    threads = api.post(
        endpoint,
        f"/projects/{project_id}/threads/query",
        {
            "time_range": {
                "from": (now - datetime.timedelta(hours=1)).isoformat(),
                "to": (now + datetime.timedelta(minutes=10)).isoformat(),
            }
        },
    )
    thread = next(t for t in threads["items"] if t["thread_id"] == f"conv-{service}")
    assert thread["turn_count"] == 1


def test_http_protobuf_export_reads_back(orrery_endpoint: str) -> None:
    project = ls.unique_project("otlp-http")
    exporter = HttpSpanExporter(
        endpoint=f"{orrery_endpoint}/v1/traces",
        headers={"Langsmith-Project": project},
        compression=Compression.Gzip,
    )
    spans = trace_agent(exporter, "e2e-otlp-http")
    assert_agent_trace(ls.client(orrery_endpoint), orrery_endpoint, spans)


def test_http_json_export_reads_back(orrery_endpoint: str) -> None:
    project = ls.unique_project("otlp-json")
    exporter = JsonSpanExporter(
        endpoint=f"{orrery_endpoint}/v1/traces",
        headers={"Langsmith-Project": project},
    )
    spans = trace_agent(exporter, "e2e-otlp-json")
    assert_agent_trace(ls.client(orrery_endpoint), orrery_endpoint, spans)


def test_grpc_export_reads_back(orrery_endpoint: str, otlp_grpc_endpoint: str) -> None:
    project = ls.unique_project("otlp-grpc")
    exporter = GrpcSpanExporter(
        endpoint=f"http://{otlp_grpc_endpoint}",
        insecure=True,
        headers={"langsmith-project": project},
        compression=grpc.Compression.Gzip,
    )
    spans = trace_agent(exporter, "e2e-otlp-grpc")
    assert_agent_trace(ls.client(orrery_endpoint), orrery_endpoint, spans)


def test_projects_follow_the_header(orrery_endpoint: str) -> None:
    """Spans of two exports naming two projects land in different
    projects; spans of one export share one."""
    first = trace_agent(
        HttpSpanExporter(
            endpoint=f"{orrery_endpoint}/v1/traces",
            headers={"Langsmith-Project": ls.unique_project("otlp-a")},
        ),
        "e2e-otlp-a",
    )
    second = trace_agent(
        HttpSpanExporter(
            endpoint=f"{orrery_endpoint}/v1/traces",
            headers={"Langsmith-Project": ls.unique_project("otlp-b")},
        ),
        "e2e-otlp-b",
    )
    client = ls.client(orrery_endpoint)
    a = client.read_run(otlp.span_run_id(first["invoke_agent helper"]))
    b = client.read_run(otlp.span_run_id(second["invoke_agent helper"]))
    assert a.session_id != b.session_id


def test_list_runs_reads_an_otlp_project(orrery_endpoint: str) -> None:
    """Contract test 9: ``list_runs`` over runs ingested through OTLP; every
    row validates and ``dotted_order`` follows the parent chain."""
    project = ls.unique_project("otlp-list")
    exporter = HttpSpanExporter(
        endpoint=f"{orrery_endpoint}/v1/traces",
        headers={"Langsmith-Project": project},
    )
    spans = trace_agent(exporter, "e2e-otlp-list")
    client = ls.client(orrery_endpoint)
    runs = {run.id: run for run in client.list_runs(project_name=project)}
    agent_id = otlp.span_run_id(spans["invoke_agent helper"])
    chat_id = otlp.span_run_id(spans["chat fake-model"])
    tool_id = otlp.span_run_id(spans["execute_tool lookup"])
    assert set(runs) == {agent_id, chat_id, tool_id}
    agent = runs[agent_id]
    assert agent.dotted_order
    for child_id in (chat_id, tool_id):
        child = runs[child_id]
        assert child.dotted_order.startswith(agent.dotted_order + ".")
        assert child.parent_run_ids == [agent_id]
    assert runs[chat_id].inputs["messages"][0]["parts"][0]["content"] == "Say ok"
    assert runs[tool_id].error == "ValueError: not found"
    roots = list(client.list_runs(project_name=project, is_root=True))
    assert [run.id for run in roots] == [agent_id]
    llms = list(client.list_runs(project_name=project, filter='eq(run_type, "llm")'))
    assert [run.id for run in llms] == [chat_id]
    trace = otlp.trace_uuid(spans["invoke_agent helper"].get_span_context().trace_id)
    assert {run.id for run in client.list_runs(trace_id=trace)} == set(runs)
    failed = list(client.list_runs(project_name=project, error=True, select=["status"]))
    assert [(run.id, run.status) for run in failed] == [(tool_id, "error")]
