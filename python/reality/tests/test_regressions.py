"""Product divergences real traffic found, kept red until the product changes.

These need a running orrery (`just e2e`, or ORRERY_E2E_ENDPOINT). Strict xfail
means a fix turns the test into a failure until its marker is removed, and the
test then stays here as an ordinary regression.
"""

import json
import os
import time
from datetime import UTC, datetime, timedelta
from uuid import UUID, uuid4

import httpx
import pytest


@pytest.fixture
def endpoint() -> str:
    value = os.environ.get("ORRERY_E2E_ENDPOINT")
    if not value:
        pytest.skip("ORRERY_E2E_ENDPOINT is not set; run the suite with `just e2e`")
    return value.rstrip("/")


@pytest.mark.e2e
def test_a_json_number_in_a_payload_keeps_its_value(endpoint: str) -> None:
    """data-model 4.1 and oracle G1: decoded numbers keep their exact wire spelling."""
    number = "0.018424799999999998"
    with httpx.Client(base_url=endpoint, trust_env=False, timeout=30) as client:
        name = "rl-001-" + uuid4().hex[:8]
        workspace = client.post("/api/v1/workspaces", json={"name": name}).json()["id"]
        scoped = {"x-workspace-id": workspace}
        project = client.post("/api/v1/projects", json={"name": "p"}, headers=scoped).json()["id"]
        run = str(uuid4())
        now = datetime.now(UTC)
        body = (
            f'{{"id":"{run}","trace_id":"{run}","session_id":"{project}","name":"x",'
            f'"run_type":"chain","dotted_order":"{now:%Y%m%dT%H%M%S%f}Z{run}",'
            f'"start_time":"{now.isoformat()}","inputs":{{"cost":{number}}}}}'
        )
        answer = client.post(
            "/langsmith/runs",
            content=body,
            headers={"content-type": "application/json", "x-tenant-id": workspace},
        )
        assert answer.status_code == 202
        stored = client.get(f"/api/v1/runs/{run}", headers=scoped).text
    assert json.loads(stored, parse_float=str)["inputs"]["value"]["cost"] == number


@pytest.mark.e2e
def test_an_error_that_is_json_text_keeps_its_bytes(endpoint: str) -> None:
    """RL-016: a real failed `file_change` sends this. The difference is the oracle's read."""
    text = '{"changes": [{"kind": "add", "path": "NOTES.txt"}]}'
    boundary = "rl016"
    with httpx.Client(base_url=endpoint, trust_env=False, timeout=30) as client:
        name = "rl-016-" + uuid4().hex[:8]
        workspace = client.post("/api/v1/workspaces", json={"name": name}).json()["id"]
        scoped = {"x-workspace-id": workspace}
        project = client.post("/api/v1/projects", json={"name": "p"}, headers=scoped).json()["id"]
        run = str(uuid4())
        now = datetime.now(UTC)
        fields = {
            "id": run,
            "trace_id": run,
            "session_id": project,
            "name": "x",
            "run_type": "tool",
            "dotted_order": f"{now:%Y%m%dT%H%M%S%f}Z{run}",
            "start_time": now.isoformat(),
            "end_time": now.isoformat(),
        }
        parts = ((f"post.{run}", fields), (f"post.{run}.error", text))
        body = "".join(
            f'--{boundary}\r\nContent-Disposition: form-data; name="{part}"\r\n'
            f"Content-Type: application/json\r\n\r\n{json.dumps(value)}\r\n"
            for part, value in parts
        )
        answer = client.post(
            "/langsmith/runs/multipart",
            content=body + f"--{boundary}--\r\n",
            headers={
                "content-type": f"multipart/form-data; boundary={boundary}",
                "x-tenant-id": workspace,
            },
        )
        assert answer.status_code == 202
        for _ in range(100):
            read = client.get(f"/langsmith/runs/{run}", headers={"x-tenant-id": workspace})
            if read.status_code == 200:
                break
            time.sleep(0.1)
    assert read.json()["error"] == text


@pytest.mark.e2e
@pytest.mark.xfail(strict=True, reason="RL-002: seconds are truncated; the contract names no rule")
def test_time_to_first_chunk_keeps_the_stated_microsecond(endpoint: str) -> None:
    """data-model 4.1 says start plus the attribute's seconds, and names no rounding."""
    with httpx.Client(base_url=endpoint, trust_env=False, timeout=30) as client:
        name = "rl-002-" + uuid4().hex[:8]
        workspace = client.post("/api/v1/workspaces", json={"name": name}).json()["id"]
        scoped = {"x-workspace-id": workspace}
        project = client.post("/api/v1/projects", json={"name": "p"}, headers=scoped).json()["id"]
        trace, span = uuid4().hex, uuid4().hex[:16]
        start_us = 1_793_956_000_000_000
        attributes = [
            {"key": "langsmith.trace.session_id", "value": {"stringValue": project}},
            {"key": "gen_ai.operation.name", "value": {"stringValue": "chat"}},
            {"key": "gen_ai.response.time_to_first_chunk", "value": {"doubleValue": 1.001}},
        ]
        span_body = {
            "traceId": trace,
            "spanId": span,
            "name": "chat",
            "startTimeUnixNano": str(start_us * 1000),
            "endTimeUnixNano": str((start_us + 2_000_000) * 1000),
            "attributes": attributes,
        }
        body = {"resourceSpans": [{"scopeSpans": [{"spans": [span_body]}]}]}
        assert client.post("/v1/traces", json=body, headers=scoped).status_code == 200
        run_id = UUID(span + trace[16:])
        stored = client.get(f"/api/v1/runs/{run_id}", headers=scoped).json()
    moment = datetime.fromisoformat(stored["first_token_time"].replace("Z", "+00:00"))
    expected = datetime.fromtimestamp(0, UTC) + timedelta(microseconds=start_us + 1_001_000)
    assert moment == expected


@pytest.mark.e2e
@pytest.mark.xfail(strict=True, reason="RL-013: run ties sort in ClickHouse's UUID order")
def test_runs_of_one_microsecond_sort_by_their_id(endpoint: str) -> None:
    """data-model 6: order is `(start_time, run_id)`; 5.2 warns of ClickHouse's UUID order."""
    low = "01a1b100-3399-765a-b47c-1eb4a98c0768"
    high = "01a1b100-3399-7af7-8ac6-48501d23cb88"
    with httpx.Client(base_url=endpoint, trust_env=False, timeout=30) as client:
        name = "rl-013-" + uuid4().hex[:8]
        workspace = client.post("/api/v1/workspaces", json={"name": name}).json()["id"]
        scoped = {"x-workspace-id": workspace}
        project = client.post("/api/v1/projects", json={"name": "p"}, headers=scoped).json()["id"]
        now = datetime.now(UTC)
        for run in (low, high):
            answer = client.post(
                "/langsmith/runs",
                json={
                    "id": run,
                    "trace_id": run,
                    "session_id": project,
                    "name": "tie",
                    "run_type": "chain",
                    "dotted_order": f"{now:%Y%m%dT%H%M%S%f}Z{run}",
                    "start_time": now.isoformat(),
                },
                headers={"x-tenant-id": workspace},
            )
            assert answer.status_code == 202
        query = {
            "project_ids": [project],
            "time_range": {
                "from": (now - timedelta(minutes=1)).isoformat(),
                "to": (now + timedelta(minutes=1)).isoformat(),
            },
            "sort": {"field": "start_time", "direction": "desc"},
            "limit": 10,
        }
        found: list[str] = []
        for _ in range(100):
            page = client.post("/api/v1/runs/query", json=query, headers=scoped).json()
            found = [row["id"] for row in page["items"]]
            if len(found) == 2:
                break
            time.sleep(0.1)
    assert found == [high, low]
