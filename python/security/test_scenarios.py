"""Named input/output scenarios that needed no process control of their own.

Each test names the scenario it closes (LS, OT, QY, TN, OB) and asserts what a
client reads back. Scenarios with their own subject live in the files about
that subject: test_topology.py, test_costs.py, test_merge.py.
"""

from __future__ import annotations

import base64
import gzip
import json
import struct
import time
from collections.abc import Callable
from typing import Any

import pytest
import zstandard
from opentelemetry.proto.collector.trace.v1.trace_service_pb2 import ExportTraceServiceRequest

from orrery_e2e.acceptance import Server
from security.stack import Stack, Tenant, timestamp, uid
from security.test_limit_payloads import otlp
from security.test_limits import run_body
from security.test_wire_grammar import GRPC_PATH
from security.wire import http2


def query(stack: Stack, tenant: Tenant, project: str, **fields: Any) -> list[dict[str, Any]]:
    response = stack.request(
        tenant,
        "POST",
        "/api/v1/runs/query",
        body={
            "project_ids": [project],
            "time_range": {"from": timestamp(-3600), "to": timestamp(3600)},
            **fields,
        },
    )
    assert response.status_code == 200, response.text[:200]
    return list(response.json()["items"])


def test_qy07_search_sees_the_stored_preview_of_an_offloaded_payload_only(stack: Stack) -> None:
    tenant = stack.tenants[0]
    near, far = "nearword" + uid().replace("-", ""), "farword" + uid().replace("-", "")
    body = run_body()
    body["inputs"] = {"text": f"{near} " + "a" * 9000 + f" {far} " + "b" * 60000}
    assert stack.request(tenant, "POST", "/langsmith/runs", body=body).status_code == 202
    run = stack.request(tenant, "GET", f"/api/v1/runs/{body['id']}").json()
    assert run["inputs"]["offloaded"] is True
    project = run["project_id"]
    assert [item["id"] for item in query(stack, tenant, project, search=near)] == [body["id"]]
    assert query(stack, tenant, project, search=far) == []
    full = stack.request(tenant, "GET", f"/api/v1/runs/{body['id']}/payloads/inputs")
    assert far in full.json()["text"]


def test_tn05_a_payload_of_workspace_a_cannot_be_read_from_workspace_b(stack: Stack) -> None:
    owner, other = stack.tenants[0], stack.tenants[2]
    body = run_body()
    body["outputs"] = {"text": "x" * 70000}
    assert stack.request(owner, "POST", "/langsmith/runs", body=body).status_code == 202
    path = f"/api/v1/runs/{body['id']}/payloads/outputs"
    assert stack.request(owner, "GET", path).status_code == 200
    foreign = stack.request(other, "GET", path)
    absent = stack.request(other, "GET", f"/api/v1/runs/{uid()}/payloads/outputs")
    assert foreign.status_code == absent.status_code == 404
    assert foreign.json()["error"]["code"] == absent.json()["error"]["code"] == "not_found"
    [row] = stack.ch(
        f"SELECT outputs_ref FROM run_events WHERE run_id='{body['id']}' FORMAT JSONEachRow"
    )
    assert owner.ids["workspace_id"] in row["outputs_ref"]
    # A row of B that points at A's blob, as a store-level forgery would.
    stack.ch(
        "INSERT INTO run_events SELECT * REPLACE ("
        f"toUUID('{other.ids['workspace_id']}') AS workspace_id, "
        f"toUUID('{other.ids['project_id']}') AS project_id) "
        f"FROM run_events WHERE run_id='{body['id']}'"
    )
    assert stack.request(other, "GET", f"/api/v1/runs/{body['id']}").status_code == 200
    forged = stack.request(other, "GET", path)
    assert forged.status_code != 200, "a pointer into another workspace was followed"
    assert b"x" * 1000 not in forged.content


def test_ob04_a_request_id_correlates_response_and_log_and_an_invalid_one_is_replaced(
    stack: Stack,
) -> None:
    tenant = stack.tenants[0]
    kept = "correlation-" + uid()
    invalid = {**run_body(), "start_time": "not-a-time"}
    response = stack.request(
        tenant,
        "POST",
        "/langsmith/runs/batch",
        body={"post": [invalid]},
        headers={"x-request-id": kept},
    )
    assert response.status_code == 202
    assert response.headers["x-request-id"] == kept
    log = stack.directory / "api-key.jsonl"
    deadline = time.monotonic() + 5
    while kept not in log.read_text():
        assert time.monotonic() < deadline, "the request id never reached the log"
        time.sleep(0.05)
    lines = [json.loads(line) for line in log.read_text().splitlines() if kept in line]
    assert lines
    assert all(json.dumps(line).count(kept) == 1 for line in lines)
    # M3: the log's ingest id is the request id of the request's archive record.
    spans = [span for line in lines for span in (line.get("span", {}), *line.get("spans", []))]
    [ingest_id] = {span["ingest_request_id"] for span in spans if "ingest_request_id" in span}
    records = Server("", stack.blobs, stack.blobs).archive()
    [body] = [body for envelope, body in records if envelope["request_id"] == ingest_id]
    assert invalid["id"].encode() in body
    too_long = "a" * 129
    fresh = stack.request(tenant, "GET", "/api/v1/projects", headers={"x-request-id": too_long})
    assert fresh.status_code == 200
    assert fresh.headers["x-request-id"] != too_long
    assert 0 < len(fresh.headers["x-request-id"]) <= 128


def stored(stack: Stack, marker: str) -> dict[str, Any]:
    [row] = stack.ch(f"SELECT run_id FROM run_events WHERE name='{marker}' FORMAT JSONEachRow")
    read = stack.request(stack.tenants[0], "GET", f"/api/v1/runs/{row['run_id']}")
    assert read.status_code == 200
    return dict(read.json())


OT16_CASES = {
    # attributes in the order they are set: the first listed source wins.
    "session_id_first": ({"session.id": "a", "gen_ai.conversation.id": "b"}, "a"),
    "conversation_over_langfuse": (
        {"gen_ai.conversation.id": "b", "langfuse.session.id": "c"},
        "b",
    ),
    "langfuse_over_metadata": (
        {"langfuse.session.id": "c", "langsmith.metadata.thread_id": "d"},
        "c",
    ),
    "long_value_skipped": ({"session.id": "x" * 1025, "gen_ai.conversation.id": "b"}, "b"),
}


@pytest.mark.parametrize("case", list(OT16_CASES))
def test_ot16_thread_sources_take_precedence_and_long_values_are_skipped(
    stack: Stack, case: str
) -> None:
    attributes, expected = OT16_CASES[case]
    body = otlp(attributes)
    span = body["resourceSpans"][0]["scopeSpans"][0]["spans"][0]
    span["name"] = marker = uid()
    assert stack.request(stack.tenants[0], "POST", "/v1/traces", body=body).status_code == 200
    assert stored(stack, marker)["thread_id"] == expected


def test_ot02_snake_case_json_stores_the_state_of_camel_case_json(stack: Stack) -> None:
    tenant = stack.tenants[0]
    camel = otlp({"gen_ai.request.model": "shape"})
    span = camel["resourceSpans"][0]["scopeSpans"][0]["spans"][0]
    trace, span_id = bytes.fromhex(span["traceId"]), bytes.fromhex(span["spanId"])
    span.update({"name": (marker := uid()), "status": {"code": 2, "message": "boom"}, "kind": 3})
    snake_marker = uid()
    second_trace, second_span = bytes(reversed(trace)), bytes(reversed(span_id))
    snake = {
        "resource_spans": [
            {
                "scope_spans": [
                    {
                        "spans": [
                            {
                                "trace_id": base64.b64encode(second_trace).decode(),
                                "span_id": base64.b64encode(second_span).decode(),
                                "name": snake_marker,
                                "kind": "SPAN_KIND_CLIENT",
                                "start_time_unix_nano": span["startTimeUnixNano"],
                                "end_time_unix_nano": str(int(span["endTimeUnixNano"])),
                                "status": {"code": "STATUS_CODE_ERROR", "message": "boom"},
                                "attributes": span["attributes"],
                            }
                        ]
                    }
                ]
            }
        ]
    }
    assert stack.request(tenant, "POST", "/v1/traces", body=camel).status_code == 200
    answer = stack.request(tenant, "POST", "/v1/traces", body=snake)
    assert answer.status_code == 200, answer.text[:200]
    assert not answer.json().get("partialSuccess", {}).get("rejectedSpans", 0)
    first, second = stored(stack, marker), stored(stack, snake_marker)
    for field in ("status", "run_type", "start_time", "end_time", "model"):
        assert first.get(field) == second.get(field), field
    assert first["error"] == second["error"]


@pytest.mark.parametrize(
    ("encoding", "pack"),
    [("gzip", gzip.compress), ("zstd", zstandard.ZstdCompressor().compress)],
)
def test_ot03_a_compressed_grpc_export_is_archived_without_its_frame(
    stack: Stack, encoding: str, pack: Callable[[bytes], bytes]
) -> None:
    marker = uid()
    message = ExportTraceServiceRequest()
    span = message.resource_spans.add().scope_spans.add().spans.add()
    span.trace_id = bytes.fromhex(uid().replace("-", ""))
    span.span_id = bytes.fromhex(uid().replace("-", "")[:16])
    span.name = marker
    span.start_time_unix_nano = time.time_ns() - 1_000_000_000
    span.end_time_unix_nano = span.start_time_unix_nano + 1000
    wire = pack(message.SerializeToString())
    answer = http2(
        int(stack.env["ORRERY_E2E_AUTH_GRPC_PORT"]),
        "POST",
        GRPC_PATH,
        [
            ("x-api-key", stack.tenants[0].keys["valid"]),
            ("content-type", "application/grpc"),
            ("te", "trailers"),
            ("grpc-encoding", encoding),
        ],
        [struct.pack(">BI", 1, len(wire)) + wire],
    )
    assert answer.grpc_status == "0"
    assert stored(stack, marker)["name"] == marker
    deadline = time.monotonic() + 3
    while True:
        records = Server("", stack.blobs, stack.blobs).archive()
        found = [envelope for envelope, body in records if body == wire]
        if found:
            break
        assert time.monotonic() < deadline, "the compressed message is not in the archive"
        time.sleep(0.05)
    [envelope] = found
    assert envelope["protocol"] == "otlp-grpc"
    assert envelope["content_encoding"] == encoding
