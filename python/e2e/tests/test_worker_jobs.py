"""The eval worker end to end (ADR 0013, 0014, 0015).

A provider credential for the selected LLM provider is stored through the API (the key
read from the environment), a connection test runs through the worker:
the ``credential_check`` job is leased by the ``orrery-worker`` that
``orrery --role all`` supervises, which makes one tiny chat completion
through orrery's LLM proxy with its job key. The job then holds the
provider's usage, and the credential's token bucket was corrected from
the job's estimate to that usage: a second check with the same estimate
is leased at once instead of waiting for the bucket to refill.

The credential lives in the authenticated process's workspace, created
for this run (``scripts/e2e.sh`` gives both processes the same master
key, generated per run, and shreds that workspace's data keys at the
end).
"""

from __future__ import annotations

import datetime
import json
import os
import pathlib
import time
import uuid
from typing import Any

import pytest

from orrery_e2e import api, llm_model, providers

pytestmark = pytest.mark.e2e

#: The credential's token budget per minute, and the completion limit of
#: each check: a lease reserves the limit plus 32 prompt tokens, so a
#: second check fits only once the first one's reservation was corrected
#: down to the tokens it used (without the correction, the bucket would
#: need about 55 s to refill).
TOKENS_PER_MINUTE = 1_000
MAX_TOKENS = 900


def _wait_for_job(endpoint: str, key: str, job_id: str, timeout: float = 120.0) -> Any:
    """The job once it has ended (succeeded, failed or cancelled)."""
    deadline = time.monotonic() + timeout
    while True:
        job = api.get(endpoint, f"/jobs/{job_id}", key=key)
        if job["status"] in ("succeeded", "failed", "cancelled"):
            return job
        assert time.monotonic() < deadline, f"job {job_id} still {job['status']}"
        time.sleep(0.25)


def _seconds(job: Any) -> float:
    """From the job's creation to its end."""
    created = datetime.datetime.fromisoformat(job["created_at"])
    finished = datetime.datetime.fromisoformat(job["finished_at"])
    return (finished - created).total_seconds()


def _check(endpoint: str, key: str, credential_id: str) -> Any:
    """A connection test through the worker, once it has ended."""
    queued = api.post(
        endpoint,
        f"/provider-credentials/{credential_id}/test",
        {"through_worker": True, "max_tokens": MAX_TOKENS},
        key=key,
    )
    assert queued["kind"] == "credential_check"
    assert queued["status"] == "queued"
    assert queued["priority"] == "interactive"
    return _wait_for_job(endpoint, key, queued["id"])


def _leaks(value: Any) -> bool:
    """Whether the provider key appears in ``value`` (computed apart from an
    assertion, so a failure never prints the secret)."""
    return os.environ[providers.key_env()] in json.dumps(value)


def _logs_leak() -> bool:
    """Whether the provider key appears in the logs of the processes under test
    (``ORRERY_E2E_LOGS``, set by ``scripts/e2e.sh``: orrery's and the
    supervised worker's)."""
    paths = [p for p in os.environ.get("ORRERY_E2E_LOGS", "").split(os.pathsep) if p]
    return any(
        os.environ[providers.key_env()] in pathlib.Path(p).read_text(errors="replace")
        for p in paths
    )


def test_a_supervised_worker_checks_a_credential_through_the_proxy(
    auth_orrery: tuple[str, str, str], llm_provider: providers.Provider
) -> None:
    endpoint, key, _ = auth_orrery
    model = llm_model()
    credential = api.post(
        endpoint,
        "/provider-credentials",
        {
            "name": f"e2e-openrouter-{uuid.uuid4().hex[:8]}",
            "provider": "openai_compatible",
            "base_url": providers.base_url(),
            "api_key": os.environ[providers.key_env()],
            "default_model": model,
            "requests_per_minute": 30,
            "tokens_per_minute": TOKENS_PER_MINUTE,
        },
        key=key,
    )
    try:
        leaked = _leaks(credential)
        assert not leaked, "the created credential's answer holds its API key"

        first = _check(endpoint, key, credential["id"])
        assert first["status"] == "succeeded", first["last_error"]
        assert first["attempts"] == 1
        assert first["result"]["ok"] is True
        assert first["result"]["model"] == model
        usage = first["usage"]
        assert usage["llm_calls"] == 1
        assert usage["prompt_tokens"] > 0
        assert usage["completion_tokens"] > 0
        # Far below the reservation of MAX_TOKENS + 32.
        assert usage["prompt_tokens"] + usage["completion_tokens"] < 200

        # The bucket was corrected to the usage: the same reservation is
        # leased at once.
        second = _check(endpoint, key, credential["id"])
        assert second["status"] == "succeeded", second["last_error"]
        assert second["usage"]["llm_calls"] == 1
        assert _seconds(second) < 30, second

        listed = api.get(endpoint, "/jobs", key=key, kind="credential_check", status="succeeded")
        ids = {job["id"] for job in listed["items"]}
        assert {first["id"], second["id"]} <= ids
        stored = api.get(endpoint, f"/provider-credentials/{credential['id']}", key=key)
        assert stored["last_used_at"] is not None
        leaked = any(_leaks(value) for value in (first, second, listed, stored))
        assert not leaked, "a job or credential read holds the API key"
        leaked = _logs_leak()
        assert not leaked, "the API key appears in orrery's or the worker's logs"
    finally:
        api.delete(endpoint, f"/provider-credentials/{credential['id']}", key=key)
