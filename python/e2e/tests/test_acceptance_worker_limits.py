"""LIM-040: worker lease/report bounds are enforced before missing-job lookup."""

from __future__ import annotations

import json
import subprocess
import uuid
from pathlib import Path
from typing import Any

import pytest

from orrery_e2e import api
from orrery_e2e.secrets import SecretText

pytestmark = pytest.mark.e2e
ROOT = Path(__file__).resolve().parents[3]


def _token() -> tuple[str, SecretText]:
    __tracebackhide__ = True
    created = json.loads(
        subprocess.check_output(
            [
                str(ROOT / "target/debug/orrery"),
                "admin",
                "create-worker-token",
                "--name",
                "acceptance-limits",
            ],
            cwd=ROOT,
            stderr=subprocess.DEVNULL,
            timeout=30,
        )
    )
    return created["id"], SecretText(created["token"])


def _revoke(token_id: str) -> None:
    result = subprocess.run(
        [str(ROOT / "target/debug/orrery"), "admin", "revoke-worker-token", "--id", token_id],
        cwd=ROOT,
        capture_output=True,
        text=True,
        timeout=30,
    )
    assert result.returncode == 0
    assert json.loads(result.stdout)["revoked_at"] is not None


def _refused(endpoint: str, path: str, body: dict[str, Any], token: SecretText, code: str) -> None:
    __tracebackhide__ = True
    with pytest.raises(api.ApiError) as error:
        api.post(endpoint, path, body, key=token)
    assert error.value.status == (400 if code == "invalid_request" else 404)
    assert error.value.body["error"]["code"] == code
    assert error.value.body["error"]["message"]


def test_acceptance_worker_lease_boundaries_do_not_create_jobs(orrery_endpoint: str) -> None:
    token = _token()
    kind = "acceptance_missing_" + uuid.uuid4().hex
    try:
        for field, accepted, refused in [
            ("max_jobs", 1, 0),
            ("max_jobs", 32, 33),
            ("wait_seconds", 0, -1),
            ("wait_seconds", 20, 21),
            ("lease_seconds", 10, 9),
            ("lease_seconds", 600, 601),
            ("worker_id", "w", ""),
            ("worker_id", "w" * 128, "w" * 129),
            ("worker_id", "Aa09._:@/-", "contains space"),
            ("kinds", [kind], []),
            ("kinds", [kind] * 32, [kind] * 33),
            ("max_jobs", 1, "1"),
        ]:
            body = {
                "worker_id": "limits",
                "kinds": [kind],
                "max_jobs": 1,
                "wait_seconds": 0,
                "lease_seconds": 60,
                field: accepted,
            }
            assert api.post(orrery_endpoint, "/worker/jobs/lease", body, key=token[1]) == {
                "jobs": []
            }
            body[field] = refused
            _refused(orrery_endpoint, "/worker/jobs/lease", body, token[1], "invalid_request")
        assert api.get(orrery_endpoint, "/jobs", kind=kind)["items"] == []
    finally:
        _revoke(token[0])


def test_acceptance_worker_report_boundaries_precede_job_lookup(orrery_endpoint: str) -> None:
    token = _token()
    missing = str(uuid.uuid4())
    try:
        for operation, field, accepted, refused in [
            ("heartbeat", "extend_seconds", 10, 9),
            ("heartbeat", "extend_seconds", 600, 601),
            ("fail", "error", "e", ""),
            ("fail", "error", "e" * 2048, "e" * 2049),
            ("fail", "retry_after_seconds", 0, -1),
            ("fail", "retry_after_seconds", 3600, 3601),
        ]:
            body = {
                "worker_id": "limits",
                "attempt": 1,
                "error": "e",
                "retryable": True,
                "extend_seconds": 10,
                "result": {},
                field: accepted,
            }
            path = f"/worker/jobs/{missing}/{operation}"
            _refused(orrery_endpoint, path, body, token[1], "not_found")
            body[field] = refused
            _refused(orrery_endpoint, path, body, token[1], "invalid_request")
        with pytest.raises(api.ApiError) as absent:
            api.get(orrery_endpoint, f"/jobs/{missing}")
        assert absent.value.status == 404
        assert absent.value.body["error"]["code"] == "not_found"
    finally:
        _revoke(token[0])
