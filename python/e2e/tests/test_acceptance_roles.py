"""B-2 role admission through real binaries and dedicated workspace-range ports."""

from __future__ import annotations

import datetime as dt
import os
import subprocess
import time
import uuid
from pathlib import Path

import httpx
import pytest

from orrery_e2e.acceptance import free_ports

pytestmark = pytest.mark.e2e


@pytest.mark.parametrize("role", ["all", "api", "ingest", "worker"])
def test_acceptance_info_is_served_by_every_role(orrery_endpoint: str, role: str) -> None:
    """ING-004: launch each role independently and assert public SDK capabilities."""
    root = Path(__file__).resolve().parents[3]
    # This fixture's configured live stack supplies the databases. A separate
    # listener proves that the selected role, not the fixture's all process,
    # serves the request. Ports stay in this worktree's assigned range.
    assert httpx.get(f"{orrery_endpoint}/healthz", timeout=5).text == "ok"
    port, grpc_port = free_ports()
    process = subprocess.Popen(
        [
            str(root / "target/debug/orrery"),
            "--role",
            role,
            "--migrate",
            "false",
            "--listen",
            f"127.0.0.1:{port}",
            "--otlp-grpc-listen",
            f"127.0.0.1:{grpc_port}",
        ],
        env={**os.environ, "ORRERY_URL_SIGNING_KEY": os.environ["ORRERY_E2E_URL_SIGNING_KEY"]},
        cwd=root,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    try:
        with httpx.Client(base_url=f"http://127.0.0.1:{port}", timeout=1) as http:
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
            readiness = http.get("/readyz")
            assert readiness.status_code == 200
            assert readiness.json()["status"] == "ready"
            metrics = http.get("/metrics")
            assert metrics.status_code == 200
            assert metrics.headers["content-type"].startswith("application/openmetrics-text")
            assert metrics.text.endswith("# EOF\n")
            for path in ["/api/v1/projects", "/langsmith/sessions"]:
                managed = http.get(
                    path,
                    params={"name_contains" if path.startswith("/api/") else "name": "default"},
                )
                if role in {"all", "api"}:
                    assert managed.status_code == 200
                    items = managed.json()["items"] if path.startswith("/api/") else managed.json()
                    assert any(item["name"] == "default" for item in items)
                else:
                    assert managed.status_code == 501
                    if path.startswith("/api/"):
                        assert managed.json()["error"]["code"] == "not_implemented"
                    else:
                        assert isinstance(managed.json()["detail"], str)
            run_id = str(uuid.uuid4())
            start = dt.datetime.now(dt.UTC)
            batch = {
                "post": [
                    {
                        "id": run_id,
                        "trace_id": run_id,
                        "name": "role-surface",
                        "run_type": "chain",
                        "start_time": start.isoformat(),
                        "dotted_order": start.strftime("%Y%m%dT%H%M%S%fZ") + run_id,
                        "inputs": {"role": role},
                    }
                ]
            }
            for path, body in [("/v1/traces", {}), ("/langsmith/runs/batch", batch)]:
                ingested = http.post(path, json=body)
                if role in {"all", "ingest"}:
                    assert ingested.status_code == (200 if path == "/v1/traces" else 202)
                    assert ingested.json() == {}
                else:
                    assert ingested.status_code == 501
                    if path == "/v1/traces":
                        assert ingested.json()["code"] == 12
                    else:
                        assert isinstance(ingested.json()["detail"], str)
            stored = httpx.get(f"{orrery_endpoint}/api/v1/runs/{run_id}", timeout=5)
            if role in {"all", "ingest"}:
                assert stored.status_code == 200
                assert stored.json()["inputs"]["value"] == {"role": role}
                assert stored.json()["name"] == "role-surface"
            else:
                assert stored.status_code == 404
                assert stored.json()["error"]["code"] == "not_found"
            assert http.get("/no-role-serves-this").status_code == 404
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
