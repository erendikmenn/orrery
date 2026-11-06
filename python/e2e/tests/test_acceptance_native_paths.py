"""Native path identifiers name resources only when they parse as UUIDs."""

from __future__ import annotations

import httpx
import pytest

from orrery_e2e import langsmith as ls

pytestmark = pytest.mark.e2e


@pytest.mark.parametrize("invalid", ["not-a-uuid", "00000000-0000-0000-0000-00000000000g", "17"])
def test_acceptance_malformed_path_ids_cannot_read_or_mutate_resources(
    orrery_endpoint: str, invalid: str
) -> None:
    with httpx.Client(base_url=orrery_endpoint, timeout=30) as http:
        created = http.post("/api/v1/datasets", json={"name": ls.unique_project("path-id")})
        assert created.status_code == 201
        original = created.json()
        path = f"/api/v1/datasets/{original['id']}"
        valid = http.get(path)
        assert valid.status_code == 200
        assert valid.json() == original
        for method in ["GET", "PATCH", "DELETE"]:
            refused = http.request(
                method,
                f"/api/v1/datasets/{invalid}",
                json={"name": "must-not-change"} if method == "PATCH" else None,
            )
            assert refused.status_code == 404
            assert refused.json()["error"]["code"] == "not_found"
            assert isinstance(refused.json()["error"]["message"], str)
            unchanged = http.get(path)
            assert unchanged.status_code == 200
            assert unchanged.json() == original
