"""Producer-side trace capture and public-API reconciliation."""

from __future__ import annotations

import json
import os
import socket
import uuid
from typing import Any, Literal

import langsmith
from langsmith._internal._serde import dumps_json
from opentelemetry.exporter.otlp.proto.http.trace_exporter import OTLPSpanExporter

from orrery_e2e import api, otlp


class RecordingClient(langsmith.Client):
    def __init__(self, endpoint: str) -> None:
        super().__init__(api_url=endpoint + "/langsmith", api_key=None)
        self.ledger: dict[str, dict[str, Any]] = {}

    def create_run(
        self,
        name: str,
        inputs: dict[str, Any],
        run_type: Literal["tool", "chain", "llm", "retriever", "embedding", "prompt", "parser"],
        **kwargs: Any,
    ) -> None:
        row = {"name": name, "inputs": inputs, "run_type": run_type, **kwargs}
        self.ledger[str(kwargs["id"])] = json.loads(dumps_json(row))
        super().create_run(name, inputs, run_type, **kwargs)

    def update_run(self, run_id: Any, **kwargs: Any) -> None:
        self.ledger.setdefault(str(run_id), {}).update(json.loads(dumps_json(kwargs)))
        super().update_run(run_id, **kwargs)


def protect_egress() -> list[str]:
    """App processes have no provider keys and may connect only to loopback."""
    attempts: list[str] = []
    original = socket.socket.connect

    def connect(sock: Any, address: Any) -> Any:
        if isinstance(address, tuple) and address[0] not in ("127.0.0.1", "::1", "localhost"):
            attempts.append(str(address[0]))
            raise RuntimeError("lab denied non-loopback application egress")
        return original(sock, address)

    socket.socket.connect = connect  # type: ignore[method-assign]
    return attempts


def telemetry(endpoint: str, project: str) -> tuple[Any, Any]:
    return otlp.provider(
        OTLPSpanExporter(endpoint=endpoint + "/v1/traces", headers={"Langsmith-Project": project}),
        "orrery-lab",
    )


def reconcile_ls(endpoint: str, client: RecordingClient) -> list[dict[str, Any]]:
    client.flush()
    result = []
    assert client.ledger, "framework emitted no LangSmith runs"
    for run_id, expected in client.ledger.items():
        actual = api.run(endpoint, run_id)
        assert actual["name"] == expected["name"]
        assert actual["run_type"] == expected["run_type"]
        assert actual["parent_run_id"] == expected.get("parent_run_id")
        assert bool(actual.get("error")) == bool(expected.get("error"))
        for field in ("inputs", "outputs"):
            if expected.get(field) is not None:
                assert api.value(actual, field) == expected[field], (actual["name"], field)
        result.append(
            {
                "id": run_id,
                "parent_run_id": actual["parent_run_id"],
                "run_type": actual["run_type"],
                "error": bool(actual.get("error")),
            }
        )
    return result


def reconcile_otlp(endpoint: str, memory: Any) -> list[dict[str, Any]]:
    spans = memory.get_finished_spans()
    assert spans, "framework emitted no OTel spans"
    result = []
    for span in spans:
        context = span.get_span_context()
        run_id = otlp.span_run_id(span)
        actual = api.run(endpoint, run_id)
        assert actual["name"] == span.name
        parent = str(otlp.run_id(context.trace_id, span.parent.span_id)) if span.parent else None
        assert actual["parent_run_id"] == parent
        attrs = dict(span.attributes or {})
        assert actual["attributes"].get("span", {}) == json.loads(json.dumps(attrs))
        if span.status.status_code.name == "ERROR":
            assert actual.get("error")
        for field, token_keys in (
            ("prompt_tokens", ("gen_ai.usage.input_tokens", "llm.token_count.prompt")),
            ("completion_tokens", ("gen_ai.usage.output_tokens", "llm.token_count.completion")),
        ):
            for key in token_keys:
                if key in attrs:
                    assert actual[field] == attrs[key], (span.name, field)
        for field in ("input", "output"):
            # An empty value is absent (data-model 4.1): a later source fills the field.
            if attrs.get(field + ".value"):
                value = attrs[field + ".value"]
                if attrs.get(field + ".mime_type") == "application/json":
                    value = json.loads(value)
                if isinstance(value, list) and all(
                    isinstance(v, dict) and "role" in v for v in value
                ):
                    value = {"messages": value}
                elif not isinstance(value, dict):
                    value = {field: value}
                stored = api.value(actual, field + "s")
                assert stored == value, (span.name, field, str(value)[:300], str(stored)[:300])
        for field, key in (
            ("inputs", "gen_ai.input.messages"),
            ("outputs", "gen_ai.output.messages"),
        ):
            if (
                key in attrs
                and ("input.value" if field == "inputs" else "output.value") not in attrs
            ):
                assert api.value(actual, field)["messages"] == json.loads(attrs[key])
        result.append(
            {
                "id": str(run_id),
                "parent_run_id": parent,
                "run_type": actual["run_type"],
                "error": bool(actual.get("error")),
            }
        )
    # Trace skeletons contain exactly the emitted runs, independent of backend ordering.
    for trace_id in {s.context.trace_id for s in spans}:
        expected = {str(otlp.span_run_id(s)) for s in spans if s.context.trace_id == trace_id}
        stored = {r["id"]: r for r in api.trace(endpoint, uuid.UUID(int=trace_id))["runs"]}
        extra = [
            (r.get("name"), r.get("status")) for key, r in stored.items() if key not in expected
        ]
        assert stored.keys() == expected, {"unexported": expected - stored.keys(), "extra": extra}
    return result


def environment() -> tuple[str, str, str]:
    return (
        os.environ["ORRERY_E2E_ENDPOINT"],
        os.environ["ORRERY_LAB_GATEWAY"],
        os.environ["ORRERY_LAB_MODEL"],
    )
