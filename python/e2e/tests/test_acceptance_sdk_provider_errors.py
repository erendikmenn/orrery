"""Real SDKs preserve error traces when application/provider calls fail."""

from __future__ import annotations

import json
import os
import subprocess
import sys
import uuid
from contextlib import closing

import pytest
from langsmith import tracing_context
from langsmith.wrappers import wrap_openai
from openai import APIStatusError, OpenAI

from orrery_e2e import api, otlp, providers
from orrery_e2e import langsmith as ls

pytestmark = pytest.mark.e2e
MODEL = "orrery/nonexistent-acceptance-model"


def test_acceptance_wrapped_provider_refusal_remains_a_failed_trace(
    orrery_endpoint: str, llm_provider: providers.Provider
) -> None:
    project = ls.unique_project("wrapped-error")
    run_id = uuid.uuid4()
    with (
        closing(ls.client(orrery_endpoint)) as client,
        closing(
            wrap_openai(
                OpenAI(
                    base_url=providers.base_url(),
                    api_key=os.environ[providers.key_env()],
                    max_retries=0,
                )
            )
        ) as llm,
    ):
        with (
            tracing_context(enabled=True, client=client, project_name=project),
            pytest.raises(APIStatusError),
        ):
            llm.chat.completions.create(
                model=MODEL,
                messages=[{"role": "user", "content": "OK"}],
                max_tokens=1,
                langsmith_extra={"run_id": run_id},
            )
        client.flush()
        run = client.read_run(run_id)
        assert run.status == "error"
        assert run.run_type == "llm"
        assert run.end_time is not None
        assert run.error
        assert run.inputs["messages"][0]["content"] == "OK"
        native = api.run(orrery_endpoint, run_id)
        assert native["status"] == "error"
        assert native["model"] == MODEL
        assert native["total_tokens"] in (None, 0)
        assert api.value(native, "error") == run.error
        assert [row.id for row in client.list_runs(project_name=project)] == [run_id]


OTEL_MODE_FAILURE = """
import json
from langsmith import Client, traceable, tracing_context
from opentelemetry import trace
from opentelemetry.sdk.trace.export import SimpleSpanProcessor
from opentelemetry.sdk.trace.export.in_memory_span_exporter import InMemorySpanExporter
client = Client()
provider = trace.get_tracer_provider()
memory = InMemorySpanExporter()
provider.add_span_processor(SimpleSpanProcessor(memory))
@traceable(name="surviving-child", run_type="tool")
def child():
    return {"ok": True}
@traceable(name="failing-parent")
def parent():
    child()
    raise ValueError("deliberate-otel-parent-failure")
with tracing_context(enabled=True, client=client):
    try:
        parent()
    except ValueError:
        pass
client.flush()
provider.force_flush()
provider.shutdown()
for span in memory.get_finished_spans():
    context = span.get_span_context()
    print(json.dumps({"name": span.name, "trace_id": context.trace_id, "span_id": context.span_id}))
"""


def test_acceptance_langsmith_otel_mode_preserves_failed_parent_and_child(
    orrery_endpoint: str,
) -> None:
    project = ls.unique_project("ls-otel-error")
    env = {
        k: v
        for k, v in ls.subprocess_env(orrery_endpoint, project).items()
        if not k.startswith("OTEL_")
    }
    env["LANGSMITH_TRACING_MODE"] = "otel"
    result = subprocess.run(
        [sys.executable, "-c", OTEL_MODE_FAILURE],
        env=env,
        capture_output=True,
        text=True,
        check=False,
        timeout=60,
    )
    assert result.returncode == 0
    spans = [json.loads(line) for line in result.stdout.splitlines()]
    ids = {span["name"]: otlp.run_id(span["trace_id"], span["span_id"]) for span in spans}
    assert set(ids) == {"surviving-child", "failing-parent"}
    with closing(ls.client(orrery_endpoint)) as client:
        parent = client.read_run(ids["failing-parent"])
        child = client.read_run(ids["surviving-child"])
        assert parent.status == "error"
        assert parent.error
        assert "deliberate-otel-parent-failure" in parent.error
        assert child.status == "success"
        assert child.outputs == {"ok": True}
        assert child.parent_run_id == parent.id
        assert child.trace_id == parent.trace_id
        assert {row.id for row in client.list_runs(project_name=project)} == set(ids.values())
        for run in (parent, child):
            native = api.run(orrery_endpoint, run.id)
            assert native["status"] == run.status
            assert native["name"] == run.name
            assert native["end_time"] is not None


GENAI_FAILURE = """
import json, os, sys
for name in list(os.environ):
    if name.startswith(("LANGSMITH_", "OTEL_")):
        del os.environ[name]
os.environ["OTEL_SEMCONV_STABILITY_OPT_IN"] = "gen_ai_latest_experimental"
os.environ["OTEL_INSTRUMENTATION_GENAI_CAPTURE_MESSAGE_CONTENT"] = "SPAN_ONLY"
from openai import OpenAI, APIStatusError
from opentelemetry.exporter.otlp.proto.http.trace_exporter import OTLPSpanExporter
from opentelemetry.instrumentation.openai_v2 import OpenAIInstrumentor
from orrery_e2e import otlp
endpoint, project, base_url, key_env, model = sys.argv[1:]
provider, memory = otlp.provider(
    OTLPSpanExporter(endpoint=f"{endpoint}/v1/traces", headers={"Langsmith-Project": project}),
    "acceptance-genai-error",
)
OpenAIInstrumentor().instrument(tracer_provider=provider)
with OpenAI(base_url=base_url, api_key=os.environ[key_env], max_retries=0) as client:
    try:
        with provider.get_tracer("acceptance").start_as_current_span("failed-request"):
            client.chat.completions.create(model=model,
                messages=[{"role":"user", "content":"OK"}], max_tokens=1)
    except APIStatusError:
        pass
provider.shutdown()
for span in memory.get_finished_spans():
    context = span.get_span_context()
    print(json.dumps({"name": span.name, "trace_id": context.trace_id, "span_id": context.span_id}))
"""


def test_acceptance_instrumented_provider_refusal_preserves_error_spans(
    orrery_endpoint: str, llm_provider: providers.Provider
) -> None:
    project = ls.unique_project("genai-error")
    result = subprocess.run(
        [
            sys.executable,
            "-c",
            GENAI_FAILURE,
            orrery_endpoint,
            project,
            providers.base_url(),
            providers.key_env(),
            MODEL,
        ],
        capture_output=True,
        text=True,
        check=False,
        timeout=60,
    )
    assert result.returncode == 0
    spans = [json.loads(line) for line in result.stdout.splitlines()]
    ids = {span["name"]: otlp.run_id(span["trace_id"], span["span_id"]) for span in spans}
    assert len(ids) == 2
    root_id = ids.pop("failed-request")
    child_id = next(iter(ids.values()))
    with closing(ls.client(orrery_endpoint)) as client:
        root = client.read_run(root_id)
        child = client.read_run(child_id)
        assert root.status == child.status == "error"
        assert child.run_type == "llm"
        assert child.parent_run_id == root.id
        assert child.trace_id == root.trace_id
        assert child.error
        native = api.run(orrery_endpoint, child_id)
        assert native["status"] == "error"
        assert native["model"] == MODEL
        assert native["total_tokens"] in (None, 0)
        assert native["end_time"] is not None
        assert {row.id for row in client.list_runs(project_name=project)} == {root_id, child_id}
