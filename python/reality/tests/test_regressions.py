"""Product divergences real traffic found, kept red until the product changes.

These need a running orrery (`just e2e`, or ORRERY_E2E_ENDPOINT). Strict xfail
means a fix turns the test into a failure until its marker is removed.
"""

import json
import os
from datetime import UTC, datetime
from uuid import uuid4

import httpx
import pytest


@pytest.fixture
def endpoint() -> str:
    value = os.environ.get("ORRERY_E2E_ENDPOINT")
    if not value:
        pytest.skip("ORRERY_E2E_ENDPOINT is not set; run the suite with `just e2e`")
    return value.rstrip("/")


@pytest.mark.e2e
@pytest.mark.xfail(strict=True, reason="RL-001: payload numbers are not kept exactly")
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
