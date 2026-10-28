"""OpenTelemetry SDK exports into orrery over OTLP/HTTP (protobuf and JSON)
and OTLP/gRPC (docs/architecture.md sections 5.2 and 11.3), read back
through the LangSmith-compatible API with the langsmith SDK's ``read_run``.
"""

from __future__ import annotations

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

from orrery_e2e import langsmith as ls
from orrery_e2e import otlp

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


def assert_agent_trace(client: Client, spans: dict[str, Any]) -> None:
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


def test_http_protobuf_export_reads_back(orrery_endpoint: str) -> None:
    project = ls.unique_project("otlp-http")
    exporter = HttpSpanExporter(
        endpoint=f"{orrery_endpoint}/v1/traces",
        headers={"Langsmith-Project": project},
        compression=Compression.Gzip,
    )
    spans = trace_agent(exporter, "e2e-otlp-http")
    assert_agent_trace(ls.client(orrery_endpoint), spans)


def test_http_json_export_reads_back(orrery_endpoint: str) -> None:
    project = ls.unique_project("otlp-json")
    exporter = JsonSpanExporter(
        endpoint=f"{orrery_endpoint}/v1/traces",
        headers={"Langsmith-Project": project},
    )
    spans = trace_agent(exporter, "e2e-otlp-json")
    assert_agent_trace(ls.client(orrery_endpoint), spans)


def test_grpc_export_reads_back(orrery_endpoint: str, otlp_grpc_endpoint: str) -> None:
    project = ls.unique_project("otlp-grpc")
    exporter = GrpcSpanExporter(
        endpoint=f"http://{otlp_grpc_endpoint}",
        insecure=True,
        headers={"langsmith-project": project},
        compression=grpc.Compression.Gzip,
    )
    spans = trace_agent(exporter, "e2e-otlp-grpc")
    assert_agent_trace(ls.client(orrery_endpoint), spans)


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
