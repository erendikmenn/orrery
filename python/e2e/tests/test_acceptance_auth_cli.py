"""B-2 deployment credentials and live tenant isolation; no provider calls."""

from __future__ import annotations

import datetime as dt
import json
import os
import subprocess
import time
import uuid
from contextlib import closing
from pathlib import Path
from typing import Any

import httpx
import pytest
from langsmith import Client

from orrery_e2e import langsmith as ls
from orrery_e2e.acceptance import free_ports
from orrery_e2e.secrets import SecretText

pytestmark = pytest.mark.e2e
ROOT = Path(__file__).resolve().parents[3]
BINARY = ROOT / "target/debug/orrery"


def admin(*arguments: str) -> dict[str, Any]:
    """Metadata-only commands; create-api-key is handled without a raw-key local."""
    assert "create-api-key" not in arguments
    return json.loads(
        subprocess.check_output(
            [str(BINARY), "admin", *arguments], cwd=ROOT, stderr=subprocess.DEVNULL, timeout=20
        )
    )


def cli_key(workspace: str) -> SecretText:
    return SecretText(
        json.loads(
            subprocess.check_output(
                [
                    str(BINARY),
                    "admin",
                    "create-api-key",
                    "--workspace",
                    workspace,
                    "--name",
                    "acceptance",
                ],
                cwd=ROOT,
                stderr=subprocess.DEVNULL,
                timeout=20,
            )
        )["key"]
    )


def test_acceptance_cli_credentials_boot_a_remote_auth_deployment(orrery_endpoint: str) -> None:
    """TEN-020: CLI-only workspace/key, nonlocal listener and actual SDK ingest/read."""
    assert httpx.get(f"{orrery_endpoint}/healthz").text == "ok"
    workspace = admin("create-workspace", "--name", ls.unique_project("acceptance-cli"))
    port, grpc_port = free_ports()
    process = subprocess.Popen(
        [
            str(BINARY),
            "--role",
            "all",
            "--auth",
            "api-key",
            "--migrate",
            "false",
            "--listen",
            f"0.0.0.0:{port}",
            "--otlp-grpc-listen",
            f"127.0.0.1:{grpc_port}",
        ],
        env={**os.environ, "ORRERY_URL_SIGNING_KEY": os.environ["ORRERY_E2E_URL_SIGNING_KEY"]},
        cwd=ROOT,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    try:
        with httpx.Client(base_url=f"http://127.0.0.1:{port}", timeout=2) as http:
            for _ in range(100):
                assert process.poll() is None, "API-key deployment exited during startup"
                try:
                    if http.get("/healthz").text == "ok":
                        break
                except httpx.TransportError:
                    pass
                time.sleep(0.1)
            else:
                pytest.fail("API-key deployment startup deadline exceeded")
            # No local-mode bypass is available on this all-interface listener.
            for headers in [{}, {"x-api-key": "not-an-api-key"}]:
                refused = http.get("/api/v1/projects", headers=headers)
                assert refused.status_code == 401
                assert refused.json()["error"]["code"] == "unauthorized"
            http.headers["x-api-key"] = cli_key(workspace["id"])
            projects = http.get("/api/v1/projects")
            assert projects.status_code == 200
            assert [(p["id"], p["name"]) for p in projects.json()["items"]] == [
                (workspace["default_project_id"], "default")
            ]
            run_id = uuid.uuid4()
            with closing(
                Client(
                    api_url=str(http.base_url).rstrip("/") + "/langsmith",
                    api_key=SecretText(http.headers["x-api-key"]),
                    auto_batch_tracing=False,
                )
            ) as sdk:
                sdk.create_run(
                    "cli-provisioned",
                    run_type="chain",
                    id=run_id,
                    start_time=dt.datetime.now(dt.UTC),
                    inputs={"source": "cli"},
                )
                read = sdk.read_run(run_id)
                assert read.name == "cli-provisioned"
                assert read.inputs == {"source": "cli"}
                assert str(read.session_id) == workspace["default_project_id"]
            foreign = admin("create-workspace", "--name", ls.unique_project("acceptance-cli-other"))
            refused = http.get(f"/api/v1/projects/{foreign['default_project_id']}")
            assert refused.status_code == 404
            assert refused.json()["error"]["code"] == "not_found"
            assert http.get(f"/api/v1/runs/{run_id}").json()["inputs"]["value"] == {"source": "cli"}
    finally:
        process.terminate()
        try:
            process.wait(timeout=30)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait(timeout=5)
    assert process.returncode == 0


def test_acceptance_credential_owner_controls_and_foreign_refusals(
    orrery_endpoint: str, auth_orrery: tuple[str, str, str]
) -> None:
    """BYK-019: all credential routes are scoped and foreign writes have no effect."""
    with (
        httpx.Client(
            base_url=auth_orrery[0], headers={"x-api-key": auth_orrery[1]}, timeout=30
        ) as owner,
        httpx.Client(base_url=orrery_endpoint, timeout=30) as other,
    ):
        workspace = other.post(
            "/api/v1/workspaces", json={"name": ls.unique_project("acceptance-foreign")}
        )
        assert workspace.status_code == 201
        other.headers["x-workspace-id"] = workspace.json()["id"]
        created = owner.post(
            "/api/v1/provider-credentials",
            json={
                "name": ls.unique_project("acceptance-owner"),
                "base_url": "https://127.0.0.1:42499/v1",
                "default_model": "fake-model",
                "api_key": "fake-boundary-canary",
            },
        )
        assert created.status_code == 201
        path = f"/api/v1/provider-credentials/{created.json()['id']}"
        assert owner.get(path).json() == created.json()
        assert created.json()["id"] in {
            row["id"] for row in owner.get("/api/v1/provider-credentials").json()["items"]
        }
        checked = owner.post(path + "/test", json={"max_tokens": 1})
        assert checked.status_code == 200
        assert checked.json()["ok"] is False
        assert "not public" in checked.json()["error"]
        for method, route, body in [
            ("GET", path, None),
            ("PATCH", path, {"name": "must-not-change"}),
            ("DELETE", path, None),
            ("POST", path + "/test", {"max_tokens": 1}),
        ]:
            denied = other.request(method, route, json=body)
            assert denied.status_code == 404
            assert denied.json()["error"]["code"] == "not_found"
            assert owner.get(path).json() == created.json()
        assert other.get("/api/v1/provider-credentials").json()["items"] == []
        renamed = owner.patch(path, json={"name": ls.unique_project("acceptance-renamed")})
        assert renamed.status_code == 200
        assert renamed.json()["name"] != created.json()["name"]
        assert owner.get(path).json() == renamed.json()
        deleted = owner.delete(path)
        assert deleted.status_code == 204
        assert deleted.content == b""
        missing = owner.get(path)
        assert missing.status_code == 404
        assert missing.json()["error"]["code"] == "not_found"
        assert created.json()["id"] not in {
            row["id"] for row in owner.get("/api/v1/provider-credentials").json()["items"]
        }


def test_acceptance_info_ignores_credentials_in_api_key_mode(
    auth_orrery: tuple[str, str, str],
) -> None:
    """ING-001/002: capability negotiation remains exact with malformed credentials."""
    with httpx.Client(base_url=auth_orrery[0], timeout=10) as http:
        for headers in [{}, {"x-api-key": "not-a-key"}, {"authorization": "Bearer invalid"}]:
            response = http.get("/langsmith/info", headers=headers)
            assert response.status_code == 200
            actual = response.json()
            assert isinstance(actual["orrery"]["version"], str)
            assert actual["orrery"]["version"]
            assert actual == {
                "version": "0.15.0",
                "license_expiration_time": None,
                "batch_ingest_config": {
                    "use_multipart_endpoint": True,
                    "size_limit": 100,
                    "size_limit_bytes": 20971520,
                    "scale_up_nthreads_limit": 16,
                    "scale_up_qsize_trigger": 1000,
                    "scale_down_nempty_trigger": 4,
                },
                "instance_flags": {
                    "zstd_compression_enabled": True,
                    "gzip_body_enabled": True,
                    "dataset_examples_multipart_enabled": True,
                    "examples_multipart_enabled": False,
                    "ch_query_enabled": True,
                    "sdb_query_enabled": False,
                },
                "orrery": {"version": actual["orrery"]["version"]},
            }
