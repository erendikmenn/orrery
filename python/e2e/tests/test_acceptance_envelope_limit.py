"""LIM-009: exact non-payload multipart envelope boundary on live HTTP."""

from __future__ import annotations

import datetime as dt
import json
import uuid

import httpx
import pytest

pytestmark = pytest.mark.e2e


@pytest.mark.parametrize(
    "envelope_bytes",
    [
        65_536,
        pytest.param(
            65_537,
            marks=pytest.mark.xfail(
                strict=True,
                raises=AssertionError,
                reason="B2-LIM-001: multipart envelope above 64 KiB is accepted (LIM-009)",
            ),
        ),
    ],
)
def test_acceptance_multipart_envelope_boundary(orrery_endpoint: str, envelope_bytes: int) -> None:
    run_id = str(uuid.uuid4())
    prefix = (
        f'--envelope-boundary\r\nContent-Disposition: form-data; name="post.{run_id}"\r\n'
        "Content-Type: application/json\r\nX-Padding: "
    ).encode()
    suffix = b"\r\n\r\n"
    envelope = prefix + b"x" * (envelope_bytes - len(prefix) - len(suffix)) + suffix
    assert len(envelope) == envelope_bytes
    payload = {
        "id": run_id,
        "name": "envelope-boundary",
        "start_time": (dt.datetime.now(dt.UTC) - dt.timedelta(seconds=1)).isoformat(),
        "inputs": {"accepted": envelope_bytes == 65_536},
    }
    body = envelope + json.dumps(payload).encode() + b"\r\n--envelope-boundary--\r\n"
    with httpx.Client(base_url=orrery_endpoint, timeout=30) as http:
        response = http.post(
            "/langsmith/runs/multipart",
            content=body,
            headers={"content-type": "multipart/form-data; boundary=envelope-boundary"},
        )
        stored = http.get(f"/langsmith/runs/{run_id}")
        if envelope_bytes == 65_536:
            assert response.status_code == 202
            assert response.json() == {}
            assert stored.status_code == 200
            assert stored.json()["inputs"] == payload["inputs"]
        else:
            if response.status_code == 202:
                # Record the observed side effect before the expected refusal fails.
                assert stored.status_code == 200
                assert stored.json()["inputs"] == payload["inputs"]
            assert response.status_code == 422
            assert isinstance(response.json()["detail"], str)
            assert stored.status_code == 404
            assert isinstance(stored.json()["detail"], str)
