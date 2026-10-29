"""API-010: null clears nullable fields but must not clear required names."""

from __future__ import annotations

import httpx
import pytest

from orrery_e2e import langsmith as ls

pytestmark = pytest.mark.e2e


@pytest.mark.parametrize("family", ["projects", "datasets"])
@pytest.mark.parametrize(
    "invalid",
    [
        False,
        pytest.param(
            True,
            marks=pytest.mark.xfail(
                strict=True,
                reason="B2-API-001 / API-010: null name is accepted and sibling patch applies",
            ),
        ),
    ],
)
def test_acceptance_merge_patch_nullability_boundary(
    orrery_endpoint: str, family: str, invalid: bool
) -> None:
    with httpx.Client(base_url=orrery_endpoint, timeout=30) as http:
        created = http.post(
            f"/api/v1/{family}",
            json={
                "name": ls.unique_project("null-patch"),
                "description": "original",
            },
        )
        assert created.status_code == 201
        original = created.json()
        path = f"/api/v1/{family}/{original['id']}"
        body = {"name": None, "description": "must-not-apply"} if invalid else {"description": None}
        patched = http.patch(path, json=body)
        stored = http.get(path)
        assert stored.status_code == 200
        if invalid:
            assert patched.status_code == 400, {
                "status": patched.status_code,
                "stored_description": stored.json()["description"],
            }
            assert patched.json()["error"]["code"] == "invalid_request"
            assert stored.json() == original
        else:
            assert patched.status_code == 200
            assert stored.json()["description"] is None
            assert stored.json()["name"] == original["name"]
            assert stored.json()["id"] == original["id"]
