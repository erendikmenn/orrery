"""Real OTel exporters must refuse a foreign workspace without storing spans."""

from __future__ import annotations

import os
import uuid
from typing import Any

import grpc
import httpx
import pytest
from opentelemetry.exporter.otlp.json.http.trace_exporter import OTLPSpanExporter as JsonExporter
from opentelemetry.exporter.otlp.proto.grpc.trace_exporter import OTLPSpanExporter as GrpcExporter
from opentelemetry.exporter.otlp.proto.http.trace_exporter import OTLPSpanExporter as HttpExporter
from opentelemetry.sdk.resources import Resource
from opentelemetry.sdk.trace import TracerProvider
from opentelemetry.sdk.trace.export import SimpleSpanProcessor, SpanExportResult
from opentelemetry.sdk.trace.export.in_memory_span_exporter import InMemorySpanExporter

from orrery_e2e import langsmith as ls
from orrery_e2e import otlp

pytestmark = pytest.mark.e2e


@pytest.mark.parametrize("transport", ["protobuf", "json", "grpc"])
def test_acceptance_otlp_exporters_refuse_foreign_workspace_without_side_effect(
    auth_orrery: tuple[str, str, str], transport: str
) -> None:
    memory = InMemorySpanExporter()
    provider = TracerProvider(resource=Resource.create({"service.name": "acceptance-auth"}))
    provider.add_span_processor(SimpleSpanProcessor(memory))
    with provider.get_tracer("acceptance").start_as_current_span("owned-span") as span:
        span.set_attribute("gen_ai.operation.name", "chat")
        span.set_attribute("gen_ai.usage.input_tokens", 2)
        span.set_attribute("gen_ai.usage.output_tokens", 1)
    spans = memory.get_finished_spans()
    provider.shutdown()
    assert len(spans) == 1
    run_id = otlp.span_run_id(spans[0])
    project = ls.unique_project("otlp-auth")

    def exporter(workspace: str) -> Any:
        headers = {
            "x-api-key": auth_orrery[1],
            "x-workspace-id": workspace,
            "langsmith-project": project,
        }
        if transport == "grpc":
            port = int(os.environ.get("ORRERY_E2E_AUTH_GRPC_PORT", "14318"))
            return GrpcExporter(
                endpoint=f"http://127.0.0.1:{port}",
                insecure=True,
                headers=headers,
                compression=grpc.Compression.Gzip,
                timeout=5,
            )
        if transport == "protobuf":
            return HttpExporter(endpoint=f"{auth_orrery[0]}/v1/traces", headers=headers, timeout=5)
        return JsonExporter(endpoint=f"{auth_orrery[0]}/v1/traces", headers=headers, timeout=5)

    with httpx.Client(
        base_url=auth_orrery[0], headers={"x-api-key": auth_orrery[1]}, timeout=30
    ) as http:
        initial = http.get("/api/v1/projects")
        assert initial.status_code == 200
        workspace = initial.json()["items"][0]["workspace_id"]
        foreign = exporter(str(uuid.uuid4()))
        accepted = exporter(workspace)
        try:
            assert foreign.export(spans) == SpanExportResult.FAILURE
            absent = http.get(f"/api/v1/runs/{run_id}")
            assert absent.status_code == 404
            assert absent.json()["error"]["code"] == "not_found"
            projects = http.get("/api/v1/projects")
            assert all(row["name"] != project for row in projects.json()["items"])

            assert accepted.export(spans) == SpanExportResult.SUCCESS
            stored = http.get(f"/api/v1/runs/{run_id}")
            assert stored.status_code == 200
            original = stored.json()
            assert original["name"] == "owned-span"
            assert original["event_count"] == 1
            assert original["total_tokens"] == 3
            assert original["status"] == "success"

            # A failed delivery cannot add another event to the already stored run.
            assert foreign.export(spans) == SpanExportResult.FAILURE
            unchanged = http.get(f"/api/v1/runs/{run_id}")
            assert unchanged.status_code == 200
            assert unchanged.json() == original
        finally:
            accepted.shutdown()
            foreign.shutdown()
