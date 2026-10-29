"""B-2 role admission through real binaries and dedicated workspace-range ports."""

from __future__ import annotations

import os
import subprocess
import time
from pathlib import Path

import httpx
import pytest

pytestmark = pytest.mark.e2e


@pytest.mark.parametrize("role", ["all", "api", "ingest", "worker"])
def test_acceptance_info_is_served_by_every_role(orrery_endpoint: str, role: str) -> None:
    """ING-004: launch each role independently and assert public SDK capabilities."""
    root = Path(__file__).resolve().parents[3]
    # This fixture's configured live stack supplies the databases. A separate
    # listener proves that the selected role, not the fixture's all process,
    # serves the request. Ports stay in this worktree's assigned range.
    assert httpx.get(f"{orrery_endpoint}/healthz", timeout=5).text == "ok"
    process = subprocess.Popen(
        [
            str(root / "target/debug/orrery"),
            "--role",
            role,
            "--migrate",
            "false",
            "--listen",
            "127.0.0.1:42080",
            "--otlp-grpc-listen",
            "127.0.0.1:42081",
        ],
        env={**os.environ, "ORRERY_URL_SIGNING_KEY": os.environ["ORRERY_E2E_URL_SIGNING_KEY"]},
        cwd=root,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    try:
        with httpx.Client(base_url="http://127.0.0.1:42080", timeout=1) as http:
            for _ in range(100):
                assert process.poll() is None, f"{role} exited before opening its listener"
                try:
                    ready = http.get("/healthz")
                    if ready.status_code == 200:
                        break
                except httpx.TransportError:
                    pass
                time.sleep(0.1)
            else:
                pytest.fail(f"{role} did not become healthy within the startup deadline")
            response = http.get("/langsmith/info")
            assert response.status_code == 200
            assert response.json()["batch_ingest_config"]["size_limit"] == 100
            assert response.json()["batch_ingest_config"]["use_multipart_endpoint"] is True
            assert response.json()["instance_flags"]["zstd_compression_enabled"] is True
            for rejected_auth in [
                {"x-api-key": "invalid-key"},
                {"authorization": "Bearer invalid-key"},
                {"x-api-key": "orrw_invalid-worker-token"},
            ]:
                public = http.get("/langsmith/info", headers=rejected_auth)
                assert public.status_code == 200
                assert public.json() == response.json()
            # Unsupported role routes must still use the LangSmith error shape.
            missing = http.get("/langsmith/runs/00000000-0000-4000-8000-000000000001")
            assert missing.status_code == (404 if role in {"all", "ingest"} else 501)
            assert isinstance(missing.json()["detail"], str)
    finally:
        process.terminate()
        try:
            process.wait(timeout=30)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait(timeout=5)
    assert process.returncode == 0
