"""The langsmith SDK's own OTel mode against orrery: the ingest side of
docs/contracts/langsmith-compat.md section 12, test 9 (and section 4.9).

With ``LANGSMITH_TRACING_MODE=otel`` the SDK builds its own tracer
provider and exports to ``{LANGSMITH_ENDPOINT}/otel/v1/traces`` with
``x-api-key`` and ``Langsmith-Project``. It sets a process-wide tracer
provider, so the traced program runs in a child process, which adds an
in-memory copy of the exported spans to that provider and prints their
ids: in OTel mode (langsmith 0.14.13) run ids are not the SDK's own run
UUIDs but follow from the OTel ids.

Every run reads back with the SDK's ``read_run`` and ``list_runs``
(pydantic validates them), with the parent chain in ``dotted_order``, and
through orrery's own API (``/api/v1``).
"""

from __future__ import annotations

import json
import subprocess
import sys
import textwrap

import pytest

from orrery_e2e import api, otlp
from orrery_e2e import langsmith as ls

pytestmark = [
    pytest.mark.e2e,
    pytest.mark.filterwarnings("ignore::DeprecationWarning"),
]

OTEL_MODE = textwrap.dedent(
    """
    import json

    from langsmith import Client, traceable, tracing_context
    from opentelemetry import trace
    from opentelemetry.sdk.trace.export import SimpleSpanProcessor
    from opentelemetry.sdk.trace.export.in_memory_span_exporter import InMemorySpanExporter

    client = Client()  # builds the SDK's OTLP tracer provider
    memory = InMemorySpanExporter()
    provider = trace.get_tracer_provider()
    provider.add_span_processor(SimpleSpanProcessor(memory))

    @traceable(run_type="llm", name="fake-llm")
    def fake_llm(prompt):
        usage = {"input_tokens": 7, "output_tokens": 3, "total_tokens": 10}
        return {"text": f"echo {prompt}", "usage_metadata": usage}

    @traceable(run_type="tool", name="lookup")
    def lookup(term):
        return {"found": term}

    @traceable(name="pipeline", tags=["otel-mode"], metadata={"thread_id": "otel-thread"})
    def pipeline(question):
        lookup(question)
        return fake_llm(question)["text"]

    with tracing_context(enabled=True, client=client):
        pipeline("hi")
    client.flush()
    provider.force_flush()
    for span in memory.get_finished_spans():
        context = span.get_span_context()
        print(json.dumps({
            "name": span.name, "trace_id": context.trace_id, "span_id": context.span_id,
        }))
    provider.shutdown()
    """
)


def test_the_sdk_otel_mode_reads_back(orrery_endpoint: str) -> None:
    project = ls.unique_project("ls-otel")
    env = {
        k: v
        for k, v in ls.subprocess_env(orrery_endpoint, project).items()
        if not k.startswith("OTEL_")
    }
    env["LANGSMITH_TRACING_MODE"] = "otel"
    result = subprocess.run(
        [sys.executable, "-c", OTEL_MODE],
        env=env,
        capture_output=True,
        text=True,
        timeout=120,
        check=False,
    )
    assert result.returncode == 0, result.stderr[-2000:]
    ids = {}
    for line in result.stdout.splitlines():
        span = json.loads(line)
        ids[span["name"]] = otlp.run_id(span["trace_id"], span["span_id"])
    assert set(ids) == {"pipeline", "lookup", "fake-llm"}

    client = ls.client(orrery_endpoint)
    pipeline = client.read_run(ids["pipeline"])
    lookup = client.read_run(ids["lookup"])
    llm = client.read_run(ids["fake-llm"])

    assert pipeline.name == "pipeline"
    assert pipeline.run_type == "chain"
    assert pipeline.parent_run_id is None
    assert pipeline.status == "success"
    assert pipeline.inputs == {"question": "hi"}
    assert pipeline.outputs == {"output": "echo hi"}
    assert pipeline.tags == ["otel-mode"]
    assert pipeline.extra is not None
    assert pipeline.extra["metadata"]["thread_id"] == "otel-thread"

    for child, run_type in [(lookup, "tool"), (llm, "llm")]:
        assert child.run_type == run_type
        assert child.trace_id == pipeline.trace_id
        assert child.parent_run_id == ids["pipeline"]
        assert child.parent_run_ids == [ids["pipeline"]]
        assert child.dotted_order.startswith(pipeline.dotted_order + ".")
        assert child.session_id == pipeline.session_id
    assert lookup.inputs == {"term": "hi"}
    assert (llm.prompt_tokens, llm.completion_tokens, llm.total_tokens) == (7, 3, 10)
    assert llm.outputs is not None
    assert llm.outputs["text"] == "echo hi"

    # list_runs: every row validates, the same runs and dotted orders.
    listed = {run.id: run for run in client.list_runs(project_name=project)}
    assert set(listed) == set(ids.values())
    for read in (pipeline, lookup, llm):
        assert listed[read.id].dotted_order == read.dotted_order
        assert listed[read.id].parent_run_ids == read.parent_run_ids
    assert [run.id for run in client.list_runs(project_name=project, is_root=True)] == [
        ids["pipeline"]
    ]
    # Children inherit the parent's tags in the SDK.
    tagged = client.list_runs(project_name=project, filter='has(tags, "otel-mode")')
    assert {run.id for run in tagged} == set(ids.values())
    tagged_roots = client.list_runs(
        project_name=project, is_root=True, filter='has(tags, "otel-mode")'
    )
    assert [run.id for run in tagged_roots] == [ids["pipeline"]]

    # The orrery API: the thread and the tree.
    root = api.run(orrery_endpoint, ids["pipeline"])
    assert root["thread_id"] == "otel-thread"
    assert root["tags"] == ["otel-mode"]
    tree = api.trace(orrery_endpoint, pipeline.trace_id)
    assert tree["run_count"] == 3
    assert {r["id"]: r["depth"] for r in tree["runs"]} == {
        str(ids["pipeline"]): 0,
        str(ids["lookup"]): 1,
        str(ids["fake-llm"]): 1,
    }
