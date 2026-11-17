"""The lab's metric observer accepts the real Rust exporter, without a model call."""

from __future__ import annotations

import sys
import urllib.request
import uuid
from datetime import UTC, datetime
from pathlib import Path

import httpx
import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "lab"))
from orrery_lab.observers import Drift, checked_metrics, counters

pytestmark = pytest.mark.e2e


def test_lab_observer_reads_real_exported_metric_families(orrery_endpoint: str) -> None:
    with urllib.request.urlopen(orrery_endpoint + "/readyz", timeout=5) as response:
        assert response.status == 200
    timestamp = datetime.now(UTC).isoformat()
    with httpx.Client(timeout=15) as client:
        response = client.post(
            orrery_endpoint + "/langsmith/runs/batch",
            json={
                "post": [
                    {
                        "id": str(uuid.uuid4()),
                        "name": "lab-metrics-contract",
                        "session_name": "lab-metrics-" + uuid.uuid4().hex,
                        "run_type": "chain",
                        "start_time": timestamp,
                        "end_time": timestamp,
                        "outputs": {"checked": True},
                    }
                ]
            },
        )
        assert response.status_code == 202
        response = client.get(orrery_endpoint + "/metrics")
        assert response.status_code == 200
        samples = checked_metrics(response.text)
        before = counters(samples)["ingest_failed"]
        # An unreadable JSON body is 422 under the compatibility contract,
        # section 2.4. It is a bounded positive control for an alarm counter.
        refused = client.post(
            orrery_endpoint + "/langsmith/runs/batch",
            content=b"{",
            headers={"Content-Type": "application/json"},
        )
        assert refused.status_code == 422
        response = client.get(orrery_endpoint + "/metrics")
        assert response.status_code == 200
        assert counters(checked_metrics(response.text))["ingest_failed"] >= before + 1
    assert samples['orrery_http_requests_total{method="GET",route="/readyz",status="200"}'] > 0
    assert samples['orrery_ingest_requests_total{protocol="langsmith-batch",result="ok"}'] > 0
    for budget in ("ingest", "read"):
        assert samples[f'orrery_memory_budget_reserved_bytes{{budget="{budget}"}}'] >= 0
    observer = Drift(orrery_endpoint, None)
    # Other E2E cases deliberately create errors: this checks the real metric
    # contract, without assuming this shared server has a zero error history.
    alarms = observer.sample()
    assert any(alarm.startswith("ingest_failed rose to ") for alarm in alarms)
    assert observer.samples[-1]["budget_reserved"] >= 0
