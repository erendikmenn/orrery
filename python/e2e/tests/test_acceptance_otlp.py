"""B-2: one SDK span set exported unchanged through all three OTLP transports."""

from __future__ import annotations

from typing import Any

import httpx
import pytest
from opentelemetry.exporter.otlp.json.http.trace_exporter import OTLPSpanExporter as JsonExporter
from opentelemetry.exporter.otlp.proto.grpc.trace_exporter import OTLPSpanExporter as GrpcExporter
from opentelemetry.exporter.otlp.proto.http.trace_exporter import OTLPSpanExporter as HttpExporter
from opentelemetry.sdk.resources import Resource
from opentelemetry.sdk.trace import TracerProvider
from opentelemetry.sdk.trace.export import SimpleSpanProcessor, SpanExportResult
from opentelemetry.sdk.trace.export.in_memory_span_exporter import InMemorySpanExporter

from orrery_e2e import api, otlp
from orrery_e2e import langsmith as ls

pytestmark = pytest.mark.e2e


def customer_fields(run: dict[str, Any]) -> dict[str, Any]:
    """Project routing and server receive diagnostics differ between deliveries."""
    return {
        key: value
        for key, value in run.items()
        if key not in {"project_id", "first_received_at", "last_received_at", "event_count"}
    }


def test_acceptance_three_otlp_transports_and_retries_agree(
    orrery_endpoint: str, otlp_grpc_endpoint: str
) -> None:
    memory = InMemorySpanExporter()
    provider = TracerProvider(resource=Resource.create({"service.name": "acceptance-transport"}))
    provider.add_span_processor(SimpleSpanProcessor(memory))
    tracer = provider.get_tracer("acceptance")
    with tracer.start_as_current_span("parent"), tracer.start_as_current_span("chat") as span:
        span.set_attribute("gen_ai.operation.name", "chat")
        span.set_attribute("gen_ai.request.model", "acceptance-model")
        span.set_attribute("gen_ai.provider.name", "acceptance")
        span.set_attribute("gen_ai.usage.input_tokens", 7)
        span.set_attribute("gen_ai.usage.output_tokens", 2)
        span.set_attribute("gen_ai.input.messages", '[{"role":"user","content":"tiny"}]')
        span.set_attribute("gen_ai.output.messages", '[{"role":"assistant","content":"OK"}]')
    spans = memory.get_finished_spans()
    provider.shutdown()
    assert len(spans) == 2
    reference: dict[str, dict[str, Any]] | None = None
    project_ids: set[str] = set()
    for transport in ["protobuf", "json", "grpc"]:
        workspace = api.post(orrery_endpoint, "/workspaces", {"name": ls.unique_project(transport)})
        headers = {"x-workspace-id": workspace["id"], "langsmith-project": "acceptance-transport"}
        if transport == "grpc":
            exporter = GrpcExporter(
                endpoint=f"http://{otlp_grpc_endpoint}", insecure=True, headers=headers
            )
        elif transport == "protobuf":
            exporter = HttpExporter(endpoint=f"{orrery_endpoint}/v1/traces", headers=headers)
        else:
            exporter = JsonExporter(endpoint=f"{orrery_endpoint}/v1/traces", headers=headers)
        try:
            assert exporter.export(spans) == SpanExportResult.SUCCESS
            with httpx.Client(base_url=orrery_endpoint, headers=headers, timeout=30) as http:
                snapshot = {}
                for finished in spans:
                    response = http.get(f"/api/v1/runs/{otlp.span_run_id(finished)}")
                    assert response.status_code == 200
                    stored = response.json()
                    assert stored["name"] == finished.name
                    assert stored["event_count"] == 1
                    project_ids.add(stored["project_id"])
                    snapshot[finished.name] = customer_fields(stored)
                chat = snapshot["chat"]
                assert (chat["prompt_tokens"], chat["completion_tokens"]) == (7, 2)
                assert chat["model"] == "acceptance-model"
                assert api.value(chat, "inputs")["messages"][0]["content"] == "tiny"
                assert api.value(chat, "outputs")["messages"][0]["content"] == "OK"
                assert chat["parent_run_id"] == snapshot["parent"]["id"]
                if reference is None:
                    reference = snapshot
                else:
                    assert snapshot == reference
                # OTLP retries append physical events without changing customer fields.
                assert exporter.export(spans) == SpanExportResult.SUCCESS
                for finished in spans:
                    response = http.get(f"/api/v1/runs/{otlp.span_run_id(finished)}")
                    assert response.status_code == 200
                    assert response.json()["event_count"] == 2
                    assert customer_fields(response.json()) == snapshot[finished.name]
        finally:
            exporter.shutdown()
    assert len(project_ids) == 3
