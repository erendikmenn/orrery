"""Traffic with the shape of a recorded agent run, read back through both APIs.

The small fixtures of the other tests reach little of what a real run reaches: cached
and reasoning tokens, first-token times, a session cost, a thread, seconds of duration,
non-ASCII text, empty tool turns. These tests go through the same SDKs with the figures
of a real run (docs/testing/real-llm.md).
"""

from __future__ import annotations

import time
import uuid
from decimal import Decimal
from typing import Any

import pytest
from opentelemetry.exporter.otlp.proto.http.trace_exporter import OTLPSpanExporter

from orrery_e2e import api, otlp, realistic
from orrery_e2e import langsmith as ls

pytestmark = [pytest.mark.e2e, pytest.mark.filterwarnings("ignore::DeprecationWarning")]

PROMPT = "Fix the bug in calc.py — ığüşöç stays as it is."
TOOLS = (
    realistic.Tool("Read", {"file_path": "calc.py"}, "1\tdef add(a, b):\n2\t    return a - b\n3\t"),
    realistic.Tool("Read", {"file_path": "no.txt"}, realistic.FAILED_READ, failed=True),
)
PLAN = realistic.calls_for(TOOLS)
PROMPT_TOKENS = sum(call.prompt_tokens for call in PLAN)
OUTPUT_TOKENS = sum(call.output for call in PLAN)


def settled_tree(endpoint: str, trace_id: uuid.UUID | str) -> dict[str, Any]:
    """The tree once every run of a recorded shape has landed."""
    for _ in range(100):
        try:
            tree: dict[str, Any] = api.trace(endpoint, trace_id)
        except api.ApiError:
            tree = {}
        if tree.get("run_count") == 1 + len(PLAN) + len(TOOLS):
            return tree
        time.sleep(0.1)
    raise AssertionError(f"trace {trace_id} did not settle")


def check_tree(tree: dict[str, Any]) -> None:
    kinds = sorted(node["run_type"] for node in tree["runs"])
    assert kinds == ["chain", "llm", "llm", "llm", "tool", "tool"]
    assert tree["total_tokens"] == PROMPT_TOKENS + OUTPUT_TOKENS


def check_call(run: dict[str, Any]) -> None:
    assert run["model"] == realistic.MODEL
    assert run["provider"] == realistic.PROVIDER
    assert run["first_token_time"] is not None
    assert run["first_token_time"] > run["start_time"]


def test_a_recorded_shape_through_the_langsmith_sdk(orrery_endpoint: str) -> None:
    project = "realistic-" + uuid.uuid4().hex[:8]
    client = ls.client(orrery_endpoint)
    thread = str(uuid.uuid4())
    sent = realistic.send_langsmith(client, project, PROMPT, TOOLS, thread=thread)
    client.flush()
    client.cleanup()
    tree = settled_tree(orrery_endpoint, sent.trace_id)
    check_tree(tree)
    # A rollup is Decimal(18, 9); the payload keeps the number that came over the wire.
    exact = Decimal(repr(realistic.SESSION_COST))
    assert Decimal(str(tree["total_cost"])) == exact.quantize(Decimal("1e-9"))
    root = api.run(orrery_endpoint, sent.root_id)
    assert root["thread_id"] == thread
    assert root["prompt_tokens"] == PROMPT_TOKENS
    assert root["outputs"]["value"]["final_text"] == realistic.ANSWER
    assert root["inputs"]["value"]["prompt"] == PROMPT
    last = api.run(orrery_endpoint, sent.calls[-1])
    check_call(last)
    assert last["outputs"]["value"]["usage_metadata"]["total_cost"] == realistic.SESSION_COST
    details = last["usage_details"]["input_token_details"]
    assert details == {
        "cache_read": realistic.LAST.cache_read,
        "cache_creation": realistic.LAST.cache_creation,
    }
    failed = api.run(orrery_endpoint, sent.tools[-1])
    assert failed["status"] == "error"
    assert root["status"] == "success"


def test_a_recorded_shape_through_the_otel_sdk(orrery_endpoint: str) -> None:
    name = "realistic-" + uuid.uuid4().hex[:8]
    project = api.post(orrery_endpoint, "/projects", {"name": name})["id"]
    exporter = OTLPSpanExporter(endpoint=f"{orrery_endpoint}/v1/traces")
    trace_id = realistic.send_otel(exporter, project, PROMPT, TOOLS)
    tree = settled_tree(orrery_endpoint, otlp.trace_uuid(trace_id))
    check_tree(tree)
    calls = [node for node in tree["runs"] if node["run_type"] == "llm"]
    for call in calls:
        check_call(api.run(orrery_endpoint, call["id"]))


def test_a_run_that_states_no_cost_is_priced_on_both_channels(orrery_endpoint: str) -> None:
    project = "realistic-" + uuid.uuid4().hex[:8]
    client = ls.client(orrery_endpoint)
    sent = realistic.send_langsmith(client, project, PROMPT, TOOLS, shape=realistic.CODEX)
    client.flush()
    client.cleanup()
    settled_tree(orrery_endpoint, sent.trace_id)
    call = api.run(orrery_endpoint, sent.calls[-1])
    assert call["model"] == realistic.CODEX.model
    assert "total_cost" not in call["outputs"]["value"]["usage_metadata"]
    assert call["prompt_cost"] > 0
    assert call["completion_cost"] > 0
    name = "realistic-" + uuid.uuid4().hex[:8]
    otel_project = api.post(orrery_endpoint, "/projects", {"name": name})["id"]
    exporter = OTLPSpanExporter(endpoint=f"{orrery_endpoint}/v1/traces")
    trace_id = realistic.send_otel(exporter, otel_project, PROMPT, TOOLS, shape=realistic.CODEX)
    tree = settled_tree(orrery_endpoint, otlp.trace_uuid(trace_id))
    calls = [node for node in tree["runs"] if node["run_type"] == "llm"]
    assert all(api.run(orrery_endpoint, node["id"])["prompt_cost"] > 0 for node in calls)
