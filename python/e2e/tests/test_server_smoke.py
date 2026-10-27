import urllib.request

import pytest

pytestmark = pytest.mark.e2e


def test_healthz_reports_ok(orrery_endpoint: str) -> None:
    with urllib.request.urlopen(f"{orrery_endpoint}/healthz", timeout=5) as response:
        assert response.status == 200
        assert response.read() == b"ok"
