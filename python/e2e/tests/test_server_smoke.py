import json
import urllib.request

import pytest

pytestmark = pytest.mark.e2e


def test_healthz_reports_ok(orrery_endpoint: str) -> None:
    with urllib.request.urlopen(f"{orrery_endpoint}/healthz", timeout=5) as response:
        assert response.status == 200
        assert response.read() == b"ok"


def test_readyz_reports_every_dependency_ready(orrery_endpoint: str) -> None:
    with urllib.request.urlopen(f"{orrery_endpoint}/readyz", timeout=5) as response:
        assert response.status == 200
        # The `all` role acknowledges writes, so it probes the blob root too (K2).
        assert json.load(response) == {
            "status": "ready",
            "checks": {
                "trace_store": "ok",
                "postgres": "ok",
                "blob_store": "ok",
                "blob_store_writable": "ok",
            },
        }
