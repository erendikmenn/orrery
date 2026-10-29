"""B-2 live wire controls with real SDK reads and explicit stored-state checks."""

from __future__ import annotations

import datetime as dt
import gzip
import json
import time
import uuid
from collections.abc import Iterator
from contextlib import closing
from typing import Any

import httpx
import pytest
import zstandard

from orrery_e2e import langsmith as ls

pytestmark = pytest.mark.e2e


def run(project: str, **fields: Any) -> dict[str, Any]:
    start = dt.datetime.now(dt.UTC) - dt.timedelta(seconds=1)
    run_id = uuid.uuid4()
    return {
        "id": str(run_id),
        "trace_id": str(run_id),
        "dotted_order": ls.dotted_order_segment(start, run_id),
        "start_time": start.isoformat(),
        "session_name": project,
        "name": "acceptance-wire",
        "run_type": "chain",
        "inputs": {"question": "wire"},
        **fields,
    }


def document() -> tuple[dict[str, Any], str]:
    trace = uuid.uuid4().bytes
    span = uuid.uuid4().bytes[:8]
    return (
        {
            "resourceSpans": [
                {
                    "scopeSpans": [
                        {
                            "spans": [
                                {
                                    "traceId": trace.hex(),
                                    "spanId": span.hex(),
                                    "name": "bounded-ingest",
                                    "startTimeUnixNano": str(time.time_ns() - 1_000_000_000),
                                }
                            ]
                        }
                    ]
                }
            ]
        },
        str(uuid.UUID(bytes=span + trace[8:])),
    )


def chunks(body: bytes) -> Iterator[bytes]:
    for index in range(0, len(body), 7):
        yield body[index : index + 7]


def encode(body: bytes, encoding: str) -> bytes:
    if encoding == "gzip":
        return gzip.compress(body)
    if encoding == "zstd":
        return zstandard.ZstdCompressor(write_checksum=True).compress(body)
    return body


@pytest.mark.parametrize("encoding", ["identity", "gzip", "zstd"])
def test_acceptance_compressed_multipart_refuses_truncation_without_losing_valid_data(
    orrery_endpoint: str, encoding: str
) -> None:
    project = ls.unique_project("wire")
    with (
        httpx.Client(base_url=orrery_endpoint, timeout=30) as http,
        closing(ls.client(orrery_endpoint)) as client,
    ):
        for valid in [True, False]:
            payload = run(project)
            raw_json = json.dumps(payload).encode()
            boundary = "acceptance-boundary"
            body = (
                (
                    f"--{boundary}\r\n"
                    f'Content-Disposition: form-data; name="post.{payload["id"]}"\r\n'
                    f"Content-Type: application/json; length={len(raw_json)}\r\n"
                    f"Content-Length: {len(raw_json)}\r\n\r\n"
                ).encode()
                + raw_json
                + f"\r\n--{boundary}--\r\n".encode()
            )
            compressed = encode(body, encoding)
            if not valid:
                compressed = compressed[:-10]
            response = http.post(
                "/langsmith/runs/multipart",
                content=chunks(compressed),
                headers={
                    "content-type": f"multipart/form-data; boundary={boundary}",
                    "content-encoding": encoding,
                },
            )
            assert response.request.headers["transfer-encoding"] == "chunked"
            if valid:
                assert response.status_code == 202
                assert response.json() == {}
                assert client.read_run(payload["id"]).inputs == payload["inputs"]
                accepted_id = payload["id"]
            else:
                assert response.status_code == 422
                assert isinstance(response.json()["detail"], str)
                absent = http.get(f"/langsmith/runs/{payload['id']}")
                assert absent.status_code == 404
                assert isinstance(absent.json()["detail"], str)
                assert str(client.read_run(accepted_id).id) == accepted_id
        assert [str(item.id) for item in client.list_runs(project_name=project)] == [accepted_id]
        assert http.get("/langsmith/info").json()["batch_ingest_config"]["size_limit"] == 100


@pytest.mark.parametrize("surface", ["single", "batch", "multipart"])
def test_acceptance_valid_ingest_controls_keep_current_and_near_future_runs(
    orrery_endpoint: str, surface: str
) -> None:
    project = ls.unique_project("valid-control")
    with (
        httpx.Client(base_url=orrery_endpoint, timeout=30) as http,
        closing(ls.client(orrery_endpoint)) as client,
    ):
        seen = set()
        for offset in [-60, 60]:
            start = dt.datetime.now(dt.UTC) + dt.timedelta(seconds=offset)
            payload = run(project, start_time=start.isoformat())
            payload["dotted_order"] = ls.dotted_order_segment(start, uuid.UUID(payload["id"]))
            raw = json.dumps(payload).encode()
            if surface == "single":
                response = http.post(
                    "/langsmith/runs",
                    content=chunks(raw),
                    headers={"content-type": "application/json"},
                )
            elif surface == "batch":
                response = http.post(
                    "/langsmith/runs/batch",
                    content=chunks(json.dumps({"post": [payload]}).encode()),
                    headers={"content-type": "application/json"},
                )
            else:
                response = http.post(
                    "/langsmith/runs/multipart",
                    files=[(f"post.{payload['id']}", (None, raw, "application/json"))],
                )
            assert response.status_code == 202
            assert response.json() == {}
            stored = client.read_run(payload["id"])
            assert stored.start_time == start
            assert stored.inputs == payload["inputs"]
            seen.add(str(stored.id))
        assert {str(item.id) for item in client.list_runs(project_name=project)} == seen


def test_acceptance_sdk_large_limit_does_not_bypass_server_page_cap(
    orrery_endpoint: str,
) -> None:
    project = ls.unique_project("sdk-page-cap")
    posts = [run(project, name=f"row-{index}") for index in range(102)]
    with (
        httpx.Client(base_url=orrery_endpoint, timeout=30) as http,
        closing(ls.client(orrery_endpoint)) as client,
    ):
        accepted = http.post("/langsmith/runs/batch", json={"post": posts})
        assert accepted.status_code == 202
        assert accepted.json() == {}
        project_id = str(client.read_project(project_name=project).id)
        expected = {post["id"] for post in posts}
        for limit in [0, 101, 500]:
            response = http.post(
                "/langsmith/runs/query", json={"session": [project_id], "limit": limit}
            )
            assert response.status_code == 200
            assert len(response.json()["runs"]) == 100
            assert response.json()["cursors"]["next"]
            assert {row["id"] for row in response.json()["runs"]} <= expected
        rows = list(client.list_runs(project_name=project, limit=500))
        assert len(rows) == 102
        assert {str(row.id) for row in rows} == expected


@pytest.mark.parametrize("encoding", ["gzip", "zstd"])
@pytest.mark.parametrize("path", ["/v1/traces", "/langsmith/otel/v1/traces"])
def test_acceptance_otlp_compressed_valid_project_and_workspace_controls(
    orrery_endpoint: str, auth_orrery: tuple[str, str, str], encoding: str, path: str
) -> None:
    with httpx.Client(
        base_url=auth_orrery[0], headers={"x-api-key": auth_orrery[1]}, timeout=30
    ) as http:
        initial = http.get("/api/v1/projects")
        assert initial.status_code == 200
        workspace_id = initial.json()["items"][0]["workspace_id"]
        project = ls.unique_project("otlp-wire")
        body, run_id = document()
        response = http.post(
            path,
            content=chunks(encode(json.dumps(body).encode(), encoding)),
            headers={
                "content-type": "application/json",
                "content-encoding": encoding,
                "langsmith-project": project,
                "x-tenant-id" if path.startswith("/langsmith") else "x-workspace-id": workspace_id,
            },
        )
        assert response.status_code == 200
        assert response.json() == {}
        stored = http.get(f"/api/v1/runs/{run_id}", headers={"x-workspace-id": workspace_id})
        assert stored.status_code == 200
        assert stored.json()["id"] == run_id
        assert stored.json()["name"] == "bounded-ingest"
        projects = http.get("/api/v1/projects", headers={"x-workspace-id": workspace_id})
        assert projects.status_code == 200
        selected = next(row for row in projects.json()["items"] if row["name"] == project)
        assert stored.json()["project_id"] == selected["id"]
        outside = httpx.get(f"{orrery_endpoint}/api/v1/runs/{run_id}", timeout=30)
        assert outside.status_code == 404
        assert outside.json()["error"]["code"] == "not_found"
