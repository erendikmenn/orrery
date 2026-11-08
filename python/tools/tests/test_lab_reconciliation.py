"""An observer must alarm when a stored run differs from its SDK producer."""

from __future__ import annotations

import importlib.util
import socket
import sys
from pathlib import Path
from types import SimpleNamespace
from typing import Any

import pytest
from opentelemetry.sdk.trace import TracerProvider
from opentelemetry.sdk.trace.export import SimpleSpanProcessor
from opentelemetry.sdk.trace.export.in_memory_span_exporter import InMemorySpanExporter
from opentelemetry.trace import Status, StatusCode

spec = importlib.util.spec_from_file_location(
    "lab_common", Path(__file__).resolve().parents[2] / "lab/orrery_lab/common.py"
)
assert spec
assert spec.loader
module = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = module
spec.loader.exec_module(module)


@pytest.mark.parametrize(
    "field", ["name", "run_type", "parent_run_id", "inputs", "outputs", "error"]
)
def test_langsmith_observer_rejects_changed_fields(
    field: str, monkeypatch: pytest.MonkeyPatch
) -> None:
    client = SimpleNamespace(
        ledger={
            "run": {
                "name": "lookup",
                "run_type": "tool",
                "inputs": {"id": 42},
                "outputs": {"status": "shipped"},
                "parent_run_id": "parent",
            }
        },
        flush=lambda: None,
    )
    actual: dict[str, Any] = {
        "name": "lookup",
        "run_type": "tool",
        "parent_run_id": "parent",
        "inputs": {"offloaded": False, "value": {"id": 42}},
        "outputs": {"offloaded": False, "value": {"status": "shipped"}},
    }
    monkeypatch.setattr(module.api, "run", lambda *args: actual)
    assert len(module.reconcile_ls("http://unused", client)) == 1
    if field in ("inputs", "outputs"):
        actual[field]["value"] = {"corrupted": True}
    else:
        actual[field] = "corrupted"
    with pytest.raises(AssertionError):
        module.reconcile_ls("http://unused", client)


@pytest.mark.parametrize("fault", ["tokens", "content", "error", "extra_run"])
def test_otlp_observer_rejects_loss_and_extra_runs(
    fault: str, monkeypatch: pytest.MonkeyPatch
) -> None:
    memory = InMemorySpanExporter()
    provider = TracerProvider()
    provider.add_span_processor(SimpleSpanProcessor(memory))
    with provider.get_tracer("observer-test").start_as_current_span("chat") as span:
        span.set_attribute("gen_ai.usage.input_tokens", 3)
        span.set_attribute("gen_ai.usage.output_tokens", 2)
        span.set_attribute("gen_ai.output.messages", "[]")
        span.set_status(Status(StatusCode.ERROR, "expected failure"))
    emitted = memory.get_finished_spans()[0]
    actual: dict[str, Any] = {
        "name": "chat",
        "run_type": "llm",
        "parent_run_id": None,
        "attributes": {"span": dict(emitted.attributes or {})},
        "error": "expected failure",
        "prompt_tokens": 3,
        "completion_tokens": 2,
        "outputs": {"offloaded": False, "value": {"messages": []}},
    }
    tree = {"runs": [{"id": str(module.otlp.span_run_id(emitted))}]}
    monkeypatch.setattr(module.api, "run", lambda *args: actual)
    monkeypatch.setattr(module.api, "trace", lambda *args: tree)
    assert len(module.reconcile_otlp("http://unused", memory)) == 1
    if fault == "tokens":
        actual["prompt_tokens"] = 0
    elif fault == "content":
        actual["outputs"] = {"offloaded": False, "value": {"messages": ["wrong"]}}
    elif fault == "error":
        actual["error"] = None
    else:
        tree["runs"].append({"id": "extra"})
    with pytest.raises(AssertionError):
        module.reconcile_otlp("http://unused", memory)
    provider.shutdown()


def test_otlp_observer_treats_an_empty_output_value_as_absent(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    memory = InMemorySpanExporter()
    provider = TracerProvider()
    provider.add_span_processor(SimpleSpanProcessor(memory))
    with provider.get_tracer("observer-test").start_as_current_span("chat") as span:
        span.set_attribute("output.value", "")
        span.set_attribute("llm.output_messages.0.message.role", "assistant")
    emitted = memory.get_finished_spans()[0]
    actual: dict[str, Any] = {
        "name": "chat",
        "run_type": "llm",
        "parent_run_id": None,
        "attributes": {"span": dict(emitted.attributes or {})},
        "error": None,
        "outputs": {"offloaded": False, "value": {"messages": [{"role": "assistant"}]}},
    }
    tree = {"runs": [{"id": str(module.otlp.span_run_id(emitted))}]}
    monkeypatch.setattr(module.api, "run", lambda endpoint, run_id: actual)
    monkeypatch.setattr(module.api, "trace", lambda endpoint, trace_id: tree)
    assert len(module.reconcile_otlp("http://unused", memory)) == 1
    provider.shutdown()


def test_app_egress_guard_rejects_external_connections(monkeypatch: pytest.MonkeyPatch) -> None:
    connected: list[Any] = []
    monkeypatch.setattr(socket.socket, "connect", lambda sock, address: connected.append(address))
    attempts = module.protect_egress()
    with socket.socket() as sock:
        sock.connect(("127.0.0.1", 24600))
        with pytest.raises(RuntimeError, match="non-loopback"):
            sock.connect(("203.0.113.1", 443))
    assert connected == [("127.0.0.1", 24600)]
    assert attempts == ["203.0.113.1"]
