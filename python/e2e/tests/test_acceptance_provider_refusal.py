"""A real provider model refusal must fail the supervised credential job once."""

from __future__ import annotations

import os
import time
import uuid

import pytest

from orrery_e2e import OPENROUTER_BASE_URL, api

pytestmark = pytest.mark.e2e


def test_acceptance_provider_refusal_cannot_become_a_successful_credential_job(
    auth_orrery: tuple[str, str, str], openrouter_api_key: None
) -> None:
    credential = api.post(
        auth_orrery[0],
        "/provider-credentials",
        {
            "name": f"refusal-{uuid.uuid4().hex}",
            "provider": "openai_compatible",
            "base_url": OPENROUTER_BASE_URL,
            "api_key": os.environ["OPENROUTER_API_KEY"],
            # A deliberately nonexistent model is the refusal boundary.
            "default_model": "orrery/nonexistent-acceptance-model",
        },
        key=auth_orrery[1],
    )
    try:
        queued = api.post(
            auth_orrery[0],
            f"/provider-credentials/{credential['id']}/test",
            {"through_worker": True, "max_tokens": 1, "prompt": "OK"},
            key=auth_orrery[1],
        )
        assert queued["kind"] == "credential_check"
        assert queued["status"] == "queued"
        deadline = time.monotonic() + 90
        while True:
            job = api.get(auth_orrery[0], f"/jobs/{queued['id']}", key=auth_orrery[1])
            if job["status"] in {"failed", "succeeded", "cancelled"}:
                break
            assert time.monotonic() < deadline, "credential refusal did not terminate"
            time.sleep(0.2)
        assert job["status"] == "failed"
        assert job["attempts"] == 1
        assert job["result"] is None
        assert job["finished_at"] is not None
        assert "the LLM proxy answered 422" in job["last_error"]
        assert "the provider answered 4" in job["last_error"]
        listed = api.get(auth_orrery[0], "/jobs", key=auth_orrery[1], kind="credential_check")
        matching = [row for row in listed["items"] if row["id"] == queued["id"]]
        assert len(matching) == 1
        assert matching[0]["status"] == "failed"
        assert matching[0]["attempts"] == 1
        assert matching[0]["result"] is None
    finally:
        api.delete(auth_orrery[0], f"/provider-credentials/{credential['id']}", key=auth_orrery[1])
