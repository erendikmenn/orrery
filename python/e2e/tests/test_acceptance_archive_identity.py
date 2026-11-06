"""ING-010/053: wire ordering and server request identities agree with the archive."""

from __future__ import annotations

import datetime as dt
import hashlib
import json
import os
import struct
import uuid
from pathlib import Path
from typing import Any

import httpx
import pytest

from orrery_e2e.acceptance import server

pytestmark = pytest.mark.e2e


def _events(request_id: str) -> list[dict[str, Any]]:
    __tracebackhide__ = True
    response = httpx.post(
        os.environ["ORRERY_CLICKHOUSE_URL"],
        params={
            "database": os.environ.get("ORRERY_CLICKHOUSE_DATABASE", "orrery"),
            "param_request": request_id,
        },
        content=(
            "SELECT toString(event_id) AS event_id, seq, kind, toString(run_id) AS run_id "
            "FROM run_events WHERE request_id = {request:UUID} ORDER BY seq FORMAT JSON"
        ),
        auth=(os.environ["ORRERY_CLICKHOUSE_USER"], os.environ["ORRERY_CLICKHOUSE_PASSWORD"]),
        timeout=30,
    )
    response.raise_for_status()
    return list(response.json()["data"])


def _event_id(request_id: str, index: int) -> str:
    namespace = uuid.UUID("6b1d3c6e-6f72-7265-7279-2d6576656e74")
    digest = hashlib.sha1(
        namespace.bytes + uuid.UUID(request_id).bytes + struct.pack(">I", index),
        usedforsecurity=False,
    ).digest()
    return str(uuid.UUID(bytes=digest[:16], version=5))


@pytest.mark.parametrize("protocol", ["batch", "multipart"])
def test_acceptance_client_request_id_cannot_control_archived_event_identity(
    orrery_endpoint: str, tmp_path: Path, protocol: str
) -> None:
    assert httpx.get(f"{orrery_endpoint}/healthz").text == "ok"
    client_id = str(uuid.uuid4())
    start = (dt.datetime.now(dt.UTC) - dt.timedelta(seconds=5)).isoformat()
    end = (dt.datetime.now(dt.UTC) - dt.timedelta(seconds=1)).isoformat()
    with server(tmp_path) as private, httpx.Client(base_url=private.endpoint, timeout=30) as http:
        archived_ids = []
        for repetition in range(2):
            ids = [str(uuid.uuid4()), str(uuid.uuid4())]
            posts = [
                {
                    "id": run,
                    "name": f"archive-{repetition}-{index}",
                    "start_time": start,
                    "event_id": client_id,
                    "request_id": client_id,
                    "seq": 0,
                    "inputs": {"index": index},
                }
                for index, run in enumerate(ids)
            ]
            patches = [{"id": run, "end_time": end, "outputs": {"done": True}} for run in ids]
            operations = [
                ("post", posts[0]),
                ("post", posts[1]),
                ("patch", patches[0]),
                ("patch", patches[1]),
            ]
            if protocol == "batch":
                body = json.dumps({"post": posts, "patch": patches}).encode()
                response = http.post(
                    "/langsmith/runs/batch",
                    content=body,
                    headers={"content-type": "application/json", "x-request-id": client_id},
                )
            else:
                operations = [operations[3], operations[0], operations[1], operations[2]]
                body = (
                    b"".join(
                        (
                            "--identity\r\nContent-Disposition: form-data; "
                            f'name="{kind}.{op["id"]}"\r\n'
                            "Content-Type: application/json\r\n\r\n"
                        ).encode()
                        + json.dumps(op).encode()
                        + b"\r\n"
                        for kind, op in operations
                    )
                    + b"--identity--\r\n"
                )
                response = http.post(
                    "/langsmith/runs/multipart",
                    content=body,
                    headers={
                        "content-type": "multipart/form-data; boundary=identity",
                        "x-request-id": client_id,
                    },
                )
            assert response.status_code == 202
            assert response.json() == {}
            assert response.headers["x-request-id"] == client_id
            matches = [(envelope, raw) for envelope, raw in private.archive() if raw == body]
            assert len(matches) == 1
            envelope, raw = matches[0]
            assert raw == body
            request_id = envelope["request_id"]
            archived_ids.append(request_id)
            assert uuid.UUID(request_id).version == 7
            assert request_id != client_id
            events = _events(request_id)
            assert len(events) == 4
            for index, (event, (kind, operation)) in enumerate(
                zip(events, operations, strict=True)
            ):
                assert event["event_id"] == _event_id(request_id, index)
                assert event["event_id"] != client_id
                assert int(event["seq"]) == envelope["seq_base"] + index
                assert event["run_id"] == operation["id"]
                assert event["kind"] == ("start" if kind == "post" else "end")
            for run in ids:
                detail = http.get(f"/api/v1/runs/{run}")
                assert detail.status_code == 200
                assert detail.json()["outputs"]["value"] == {"done": True}
        assert archived_ids[0] != archived_ids[1]
