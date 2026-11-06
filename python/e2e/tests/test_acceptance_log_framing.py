"""OPS-019: accepted and refused client strings cannot forge log records."""

from __future__ import annotations

import datetime as dt
import json
import re
import uuid
from pathlib import Path

import httpx
import pytest

from orrery_e2e.acceptance import server

pytestmark = pytest.mark.e2e


@pytest.mark.parametrize("log_format", ["json", "text"])
def test_acceptance_client_control_characters_cannot_forge_log_records(
    orrery_endpoint: str,
    tmp_path: Path,
    log_format: str,
) -> None:
    assert httpx.get(f"{orrery_endpoint}/healthz").text == "ok"
    forged = uuid.uuid4().hex + 'client-name\n\r\x1b[31m{"level":"ERROR","message":"forged-record"}'
    with (
        server(tmp_path, log_format=log_format) as private,
        httpx.Client(base_url=private.endpoint, timeout=30) as http,
    ):
        run_id = str(uuid.uuid4())
        body = {
            "id": run_id,
            "name": forged,
            "start_time": (dt.datetime.now(dt.UTC) - dt.timedelta(seconds=1)).isoformat(),
            "tags": [forged],
            "extra": {"metadata": {forged: forged}},
            "inputs": {"safe_control": True},
        }
        accepted = http.post(
            "/langsmith/runs",
            json=body,
            headers={"x-request-id": '{"message":"forged-header"}'},
        )
        assert accepted.status_code == 202
        stored = http.get(f"/langsmith/runs/{run_id}")
        assert stored.status_code == 200
        assert stored.json()["name"] == forged
        assert stored.json()["tags"] == [forged]
        assert stored.json()["extra"]["metadata"][forged] == forged
        for family in ["projects", "datasets", "evaluators"]:
            baseline = http.get(f"/api/v1/{family}").json()
            definition = {"name": forged}
            if family == "evaluators":
                definition.update(
                    kind="code",
                    feedback_keys=["k"],
                    config={"source": "def evaluate(run, example):\n return {'score':1}\n"},
                )
            refused = http.post(f"/api/v1/{family}", json=definition)
            if family == "evaluators":
                assert refused.status_code == 400
                assert refused.json()["error"]["code"] == "invalid_request"
                assert http.get(f"/api/v1/{family}").json() == baseline
            else:
                assert refused.status_code == 201
                path = f"/api/v1/{family}/{refused.json()['id']}"
                try:
                    assert http.get(path).json()["name"] == forged
                finally:
                    deleted = http.delete(path)
                    assert deleted.status_code == 204
                    assert deleted.content == b""
        assert http.get("/healthz").text == "ok"
    # Read after graceful shutdown so buffered records are included.
    raw = private.log.read_bytes()
    assert raw
    assert b"\x1b" not in raw
    assert b"\r" not in raw
    lines = raw.decode().splitlines()
    assert len(lines) >= 2
    if log_format == "json":
        records = [json.loads(line) for line in lines]
        assert all(isinstance(record, dict) and "timestamp" in record for record in records)
        assert all(record.get("message") != "forged-record" for record in records)
        assert all(record.get("fields", {}).get("message") != "forged-record" for record in records)
    else:
        assert all(
            re.match(r"^\d{4}-\d\d-\d\dT\S+\s+(TRACE|DEBUG|INFO|WARN|ERROR)\s", line)
            for line in lines
        )
    assert not any(line.startswith("forged-record") for line in lines)
