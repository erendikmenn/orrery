"""B-2 native API black-box limits: every refusal checks response or stored state."""

from __future__ import annotations

import json

import httpx
import pytest

from orrery_e2e import langsmith as ls

pytestmark = pytest.mark.e2e


def test_acceptance_native_json_byte_boundary(orrery_endpoint: str) -> None:
    """LIM-001: exact JSON body size, with an ignored padding field."""
    with httpx.Client(base_url=orrery_endpoint, timeout=30) as http:
        for size in [1_048_576, 1_048_577]:
            name = ls.unique_project("acceptance-body")
            body = {"name": name, "padding": ""}
            encoded = json.dumps(body, separators=(",", ":")).encode()
            body["padding"] = "x" * (size - len(encoded))
            encoded = json.dumps(body, separators=(",", ":")).encode()
            assert len(encoded) == size
            response = http.post(
                "/api/v1/datasets", content=encoded, headers={"content-type": "application/json"}
            )
            if size == 1_048_576:
                assert response.status_code == 201
                assert response.json()["name"] == name
                read = http.get(f"/api/v1/datasets/{response.json()['id']}")
                assert read.status_code == 200
                assert read.json()["name"] == name
            else:
                assert response.status_code == 413
                assert isinstance(response.json()["error"]["message"], str)
                listed = http.get("/langsmith/datasets", params={"name": name})
                assert listed.status_code == 200
                assert listed.json() == []


@pytest.mark.parametrize("limit", ["1", "200", "0", "201", "-1", "abc"])
def test_acceptance_native_list_limit(orrery_endpoint: str, limit: str) -> None:
    """LIM-026: inclusive limits and adjacent invalid/wrong-type values."""
    with httpx.Client(base_url=orrery_endpoint, timeout=30) as http:
        created = http.post(
            "/api/v1/datasets", json={"name": ls.unique_project("acceptance-limit")}
        )
        assert created.status_code == 201
        response = http.get("/api/v1/datasets", params={"limit": limit})
        if limit in {"1", "200"}:
            assert response.status_code == 200
            assert 1 <= len(response.json()["items"]) <= int(limit)
            assert all("id" in item and "name" in item for item in response.json()["items"])
        else:
            assert response.status_code == 400
            assert isinstance(response.json()["error"]["message"], str)
            read = http.get(f"/api/v1/datasets/{created.json()['id']}")
            assert read.status_code == 200
            assert read.json() == created.json()


@pytest.mark.parametrize("length", [128, 129, 0])
def test_acceptance_request_id_boundary(orrery_endpoint: str, length: int) -> None:
    """LIM-045: accepted IDs are retained; empty/oversized IDs are replaced."""
    chosen = "a" * length
    with httpx.Client(base_url=orrery_endpoint, timeout=30) as http:
        response = http.get("/healthz", headers={"x-request-id": chosen})
        assert response.status_code == 200
        assert response.text == "ok"
        returned = response.headers["x-request-id"]
        if length == 128:
            assert returned == chosen
        else:
            assert returned != chosen
            assert returned
            assert len(returned) <= 128


def test_acceptance_credential_test_bounds_never_enqueue_invalid_work(
    orrery_endpoint: str,
) -> None:
    """LIM-038/BYK-013: connection-test bounds through the real job admission API."""
    with httpx.Client(base_url=orrery_endpoint, timeout=30) as http:
        workspace = http.post(
            "/api/v1/workspaces", json={"name": ls.unique_project("acceptance-byok")}
        )
        assert workspace.status_code == 201
        http.headers["x-workspace-id"] = workspace.json()["id"]
        credential = http.post(
            "/api/v1/provider-credentials",
            json={
                "name": ls.unique_project("acceptance-check"),
                "base_url": "https://invalid.test/v1",
                "default_model": "not-a-real-model",
                "api_key": "fake-acceptance-secret",
            },
        )
        assert credential.status_code == 201
        path = f"/api/v1/provider-credentials/{credential.json()['id']}/test"
        jobs_before = http.get("/api/v1/jobs", params={"limit": 200})
        assert jobs_before.status_code == 200
        ids_before = {job["id"] for job in jobs_before.json()["items"]}
        for value in [0, 4097, "1"]:
            response = http.post(path, json={"max_tokens": value, "through_worker": True})
            assert response.status_code == 400
            assert isinstance(response.json()["error"]["message"], str)
        jobs_after = http.get("/api/v1/jobs", params={"limit": 200})
        assert jobs_after.status_code == 200
        assert {job["id"] for job in jobs_after.json()["items"]} == ids_before
        # Direct tests validate the accepted bound before any network connection.
        # A private address is stored, then its egress refusal proves validation
        # admitted exactly 1 and 4096 without contacting an upstream provider.
        # Another origin takes the secret again (CWE-522, red-team RT-01).
        update = http.patch(
            f"/api/v1/provider-credentials/{credential.json()['id']}",
            json={"base_url": "https://127.0.0.1:42499/v1", "api_key": "fake-acceptance-secret"},
        )
        assert update.status_code == 200
        for value in [1, 4096]:
            response = http.post(path, json={"max_tokens": value})
            assert response.status_code == 200
            assert response.json()["ok"] is False
            assert response.json()["provider_status"] is None
            assert "not public" in response.json()["error"]
