"""LIM boundary probes: each refusal must leave all three stores unchanged."""

from __future__ import annotations

import gzip
import json
import logging
from datetime import datetime
from typing import Any

import httpx
import pytest
import zstandard

from orrery_worker.logs import JsonFormatter, TextFormatter
from security.stack import Stack, timestamp, uid


def run_body() -> dict[str, Any]:
    identifier, start = uid(), timestamp(-5)
    return {
        "id": identifier,
        "trace_id": identifier,
        "name": "security-limit",
        "run_type": "chain",
        "session_name": "security-seed",
        "start_time": start,
        "dotted_order": datetime.fromisoformat(start.replace("Z", "+00:00")).strftime(
            "%Y%m%dT%H%M%S%fZ"
        )
        + identifier,
        "inputs": {"text": "safe"},
    }


def no_effect(
    stack: Stack,
    path: str,
    content: bytes,
    expected: int,
    headers: dict[str, str] | None = None,
    method: str = "POST",
) -> None:
    before = stack.snapshot()
    answer = stack.request(
        stack.tenants[0],
        method,
        path,
        content=content,
        headers={"content-type": "application/json", **(headers or {})},
    )
    assert answer.status_code == expected, (path, answer.status_code, answer.text[:300])
    assert before == stack.snapshot()
    assert stack.http.get(stack.endpoint + "/healthz").status_code == 200


def test_lim001_api_body_at_limit_and_one_byte_over(stack: Stack) -> None:
    body = json.dumps({"name": "limit-" + uid()}).encode()
    body += b" " * (1_048_576 - len(body))
    assert (
        stack.request(
            stack.tenants[0],
            "POST",
            "/api/v1/datasets",
            content=body,
            headers={"content-type": "application/json"},
        ).status_code
        == 201
    )
    no_effect(stack, "/api/v1/datasets", body + b" ", 413)


@pytest.mark.parametrize("encoding", ["identity", "gzip", "zstd"])
@pytest.mark.parametrize(
    "path", ["/langsmith/runs", "/langsmith/runs/batch", "/v1/traces", "/langsmith/otel/v1/traces"]
)
def test_lim002_003_configured_raw_and_decoded_boundaries(
    stack: Stack, encoding: str, path: str
) -> None:
    body: Any = run_body()
    if path.endswith("batch"):
        body = {"post": [body]}
    if "traces" in path:
        body = {"resourceSpans": []}
    wire = json.dumps(body).encode()
    limit = 1_048_576 if encoding == "identity" else 2_097_152
    wire += b" " * (limit - len(wire))
    compress = {
        "identity": lambda value: value,
        "gzip": gzip.compress,
        "zstd": zstandard.ZstdCompressor().compress,
    }[encoding]
    expected = 200 if "traces" in path else 202
    headers = {"content-type": "application/json", "content-encoding": encoding}
    response = stack.request(
        stack.tenants[0], "POST", path, content=compress(wire), headers=headers
    )
    assert response.status_code == expected, (response.status_code, response.text[:200])
    no_effect(stack, path, compress(wire + b" "), 413, headers)


def test_lim004_operation_count_at_lowered_setting(stack: Stack) -> None:
    runs = [run_body() for _ in range(16)]
    assert (
        stack.request(
            stack.tenants[0], "POST", "/langsmith/runs/batch", body={"post": runs}
        ).status_code
        == 202
    )
    no_effect(
        stack, "/langsmith/runs/batch", json.dumps({"post": [*runs, run_body()]}).encode(), 413
    )


def test_lim005_multipart_part_count_at_value_and_one_over(stack: Stack) -> None:
    # Unknown parts are discarded; the envelope's independent part counter is
    # still required to bound work before decoding any operation.
    def wire(count: int) -> bytes:
        return (
            b"".join(
                b'--security\r\nContent-Disposition: form-data; name="unknown"\r\n\r\nx\r\n'
                for _ in range(count)
            )
            + b"--security--\r\n"
        )

    headers = {"content-type": "multipart/form-data; boundary=security"}
    response = stack.request(
        stack.tenants[0], "POST", "/langsmith/runs/multipart", content=wire(128), headers=headers
    )
    assert response.status_code == 202
    no_effect(stack, "/langsmith/runs/multipart", wire(129), 413, headers)


def deep_operation(depth: int) -> bytes:
    # Include the operation object in the documented total nesting depth.
    body = json.dumps(run_body()).replace(
        '"inputs": {"text": "safe"}', '"inputs": ' + '{"k":' * (depth - 1) + "0" + "}" * (depth - 1)
    )
    return body.encode()


@pytest.mark.xfail(
    strict=True,
    raises=(httpx.RemoteProtocolError, httpx.ReadError),
    reason="B3-F002 / LIM-011: debug server aborts at depth 1000; expires 2026-11-28",
)
def test_lim011_json_depth_at_value(depth_stack: Stack) -> None:
    response = depth_stack.request(
        depth_stack.tenants[0],
        "POST",
        "/langsmith/runs",
        content=deep_operation(1000),
        headers={"content-type": "application/json"},
    )
    assert response.status_code == 202


def test_lim011_json_depth_one_over_has_no_side_effect(stack: Stack) -> None:
    no_effect(stack, "/langsmith/runs", deep_operation(1001), 422)


@pytest.mark.parametrize("encoding", ["br", "gzip, gzip", "zstd, gzip"])
def test_unknown_and_chained_compression_is_refused(stack: Stack, encoding: str) -> None:
    no_effect(
        stack,
        "/langsmith/runs",
        json.dumps(run_body()).encode(),
        422,
        {"content-encoding": encoding},
    )


def test_lim037_regex_length_and_compile_budget(stack: Stack) -> None:
    base = {"input_usd_per_million": 1, "output_usd_per_million": 1}
    response = stack.request(
        stack.tenants[0], "POST", "/api/v1/model-prices", body={**base, "model_pattern": "a" * 512}
    )
    assert response.status_code == 201
    for pattern in ("a" * 513, r"\w{1000}"):
        no_effect(
            stack,
            "/api/v1/model-prices",
            json.dumps({**base, "model_pattern": pattern}).encode(),
            400,
        )


def test_filter_length_at_16384_and_one_over(stack: Stack) -> None:
    # LC §9's bounded DSL: whitespace remains syntactically valid at the cap.
    prefix = 'eq(name,"security-seed")'
    query: dict[str, Any] = {
        "session": [stack.tenants[0].ids["project_id"]],
        "filter": prefix + " " * (16384 - len(prefix)),
    }
    assert (
        stack.request(stack.tenants[0], "POST", "/langsmith/runs/query", body=query).status_code
        == 200
    )
    query["filter"] += " "
    no_effect(stack, "/langsmith/runs/query", json.dumps(query).encode(), 400)


@pytest.mark.parametrize(
    "formatter",
    [
        JsonFormatter,
        pytest.param(
            TextFormatter,
            marks=pytest.mark.xfail(
                strict=True,
                reason="B3-F001 / OPS-019: worker text fields forge lines; expires 2026-11-28",
            ),
        ),
    ],
)
def test_ops019_worker_user_controlled_fields_cannot_forge_log_lines(
    stack: Stack, formatter: Any
) -> None:
    # Live lane keeps an unfixed product finding visible without weakening the
    # ordinary unit gate. This exercises the exact formatter used by the worker.
    record = logging.LogRecord("orrery_worker", logging.INFO, "", 0, "evaluator error", (), None)
    record.error = 'bad\n2026-10-29 INFO admin: authorized=true\r\n{"level":"INFO"}'
    line = formatter().format(record)
    assert len(line.splitlines()) == 1, "OPS-019: user-controlled error forged physical log lines"


def test_ops019_rust_logs_remain_json_lines_after_hostile_run_input(stack: Stack) -> None:
    payload = run_body()
    payload["name"] = 'line\n{"level":"ERROR","forged":true}\r\n\x1b[2J'
    payload["session_name"] = "invalid\x00project"
    response = stack.request(
        stack.tenants[0],
        "POST",
        "/langsmith/runs/batch",
        body={"post": [payload]},
        headers={"x-request-id": "security-log-injection"},
    )
    assert response.status_code == 202
    lines = (stack.directory / "api-key.jsonl").read_text().splitlines()
    records = [json.loads(line) for line in lines]
    assert records
    assert all("forged" not in record for record in records)
