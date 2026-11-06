"""LIM-040 and LIM-053: worker requests and process configuration boundaries."""

from __future__ import annotations

import json
from typing import Any

import pytest

from orrery_worker.settings import Settings, SettingsError
from security.stack import Stack, protected, uid
from security.test_credentials import lease, new_job


@pytest.mark.parametrize(
    ("field", "low", "high"),
    [
        ("max_jobs", 1, 32),
        ("wait_seconds", 0, 20),
        ("lease_seconds", 10, 600),
        ("kinds", 1, 32),
        ("worker_id", 1, 128),
    ],
)
def test_lim040_lease_fields(stack: Stack, field: str, low: int, high: int) -> None:
    tenant = stack.tenants[0]
    tenant.keys["worker"] = stack.admin("create-worker-token", "--name", "lim040")["token"]
    for count, accepted in ((low, True), (high, True), (low - 1, False), (high + 1, False)):
        job_id = new_job(stack, tenant)
        body: dict[str, Any] = {
            "worker_id": "lim040",
            "kinds": [tenant.ids["job_kind"]],
            "wait_seconds": 0,
            "max_jobs": 1,
            "lease_seconds": 600,
        }
        if field == "kinds":
            body[field] = (
                [tenant.ids["job_kind"]]
                + ["unused_" + uid().replace("-", "") for _ in range(count - 1)]
                if count
                else []
            )
        elif field == "worker_id":
            body[field] = "a" * count
        else:
            body[field] = count
        before = stack.snapshot()
        response = stack.request(
            tenant, "POST", "/api/v1/worker/jobs/lease", key="worker", body=body
        )
        try:
            if accepted:
                assert response.status_code == 200
                result = protected(response.json())
                assert [entry["id"] for entry in result["jobs"]] == [job_id]
                assert stack.sql(f"SELECT status FROM jobs WHERE id='{job_id}'") == "leased"
            else:
                assert before == stack.snapshot()
                assert response.status_code == 400
        finally:
            stack.request(tenant, "POST", f"/api/v1/jobs/{job_id}/cancel")


@pytest.mark.parametrize(
    ("field", "low", "high", "action"),
    [
        ("extend_seconds", 10, 600, "heartbeat"),
        ("error", 1, 2048, "fail"),
        ("retry_after_seconds", 0, 3600, "fail"),
        ("result", 2, 65536, "complete"),
    ],
)
def test_lim040_reports_are_bounded_before_mutation(
    stack: Stack, field: str, low: int, high: int, action: str
) -> None:
    tenant = stack.tenants[0]
    tenant.keys["worker"] = stack.admin("create-worker-token", "--name", "lim040-report")["token"]
    cases = [(low, True), (high, True), (high + 1, False)]
    if field != "result":
        cases.append((low - 1, False))
    for count, accepted in cases:
        job_id = new_job(stack, tenant)
        leased = lease(stack, tenant)
        body: dict[str, Any] = {"worker_id": "security", "attempt": leased["attempts"]}
        if action == "fail":
            body.update(error="failed", retryable=False)
        if field == "error":
            body[field] = "a" * count
        elif field == "result":
            body[field] = {} if count == 2 else {"x": "a" * (count - 8)}
            assert len(json.dumps(body[field], separators=(",", ":")).encode()) == count
        else:
            body[field] = count
        before = stack.snapshot()
        response = stack.request(
            tenant, "POST", f"/api/v1/worker/jobs/{job_id}/{action}", key="worker", body=body
        )
        try:
            if accepted:
                assert response.status_code == 200, (field, count, response.status_code)
                status = stack.sql(f"SELECT status FROM jobs WHERE id='{job_id}'")
                assert (
                    status
                    == {"heartbeat": "leased", "fail": "failed", "complete": "succeeded"}[action]
                )
            else:
                assert before == stack.snapshot()
                assert response.status_code == 400
        finally:
            stack.request(tenant, "POST", f"/api/v1/jobs/{job_id}/cancel")


@pytest.mark.parametrize(
    ("variable", "attribute", "low", "high"),
    [
        ("CONCURRENCY", "concurrency", 1, 32),
        ("LEASE_SECONDS", "lease_seconds", 10, 600),
        ("WAIT_SECONDS", "wait_seconds", 0, 20),
        ("SHUTDOWN_GRACE_SECONDS", "shutdown_grace_seconds", 0, 300),
        ("HTTP_TIMEOUT_SECONDS", "http_timeout_seconds", 1, 300),
        ("LLM_TIMEOUT_SECONDS", "llm_timeout_seconds", 1, 900),
    ],
)
def test_lim053_worker_settings_range(variable: str, attribute: str, low: int, high: int) -> None:
    for value in (low, high):
        config = Settings.from_env(
            {"ORRERY_WORKER_TOKEN": "orrw_fake-limit", "ORRERY_WORKER_" + variable: str(value)}
        )
        assert getattr(config, attribute) == value
    for value in (low - 1, high + 1):
        with pytest.raises(SettingsError, match="ORRERY_WORKER_" + variable):
            Settings.from_env(
                {"ORRERY_WORKER_TOKEN": "orrw_fake-limit", "ORRERY_WORKER_" + variable: str(value)}
            )
